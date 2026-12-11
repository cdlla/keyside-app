//! GStreamer video output: one sink for the pipeline's whole life, with swappable front-end branches
//! (Direct H.264: appsrc -> h264parse -> queue -> decoder; Legacy MJPEG: appsrc -> queue -> jpegdec ->
//! videoconvert; WebRTC H.264: webrtcbin -> rtph264depay -> h264parse -> queue -> decoder, see `crate::webrtc`).
//! The queues skip old frames, see `crate::backlog`.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use gst::prelude::*;
use gtk::gdk;
use kvmd_client::session::{FrameReporter, LegId};
use kvmd_client::stream::{LocalSupport, StreamKind};
use tracing::{debug, error, info, warn};

use crate::audio::{self, AudioIo, MIC_BIN, PipelineFault, fault_of};
use crate::backlog;
use crate::webrtc::{self, BranchAudio, WebRtcOut};

/// Decoders in order of preference (hardware first).
pub const DECODER_PREFERENCE: [&str; 5] = ["vah264dec", "vtdec_hw", "vtdec", "avdec_h264", "openh264dec"];

/// Initialises GStreamer and registers the statically linked `gtk4paintablesink` plugin.
pub fn init() -> Result<()> {
    gst::init()?;
    gstgtk4::plugin_register_static().context("registering gtk4paintablesink")?;
    Ok(())
}

/// Picks the decoder: the override if available, otherwise the first available preferred one.
pub fn pick_decoder(override_name: Option<&str>, is_available: impl Fn(&str) -> bool) -> Option<String> {
    if let Some(name) = override_name {
        if is_available(name) {
            return Some(name.to_owned());
        }
        warn!("requested decoder {name} is not available, falling back");
    }
    DECODER_PREFERENCE.iter().find(|d| is_available(d)).map(|d| (*d).to_owned())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SinkMode {
    Gl,
    Cpu,
}

impl SinkMode {
    /// Reads `KEYSIDE_SINK=gl|cpu` (or one of its old names, see [`crate::env`]).
    pub fn from_env() -> Option<SinkMode> {
        match crate::env::var("SINK")?.to_ascii_lowercase().as_str() {
            "gl" => Some(SinkMode::Gl),
            "cpu" => Some(SinkMode::Cpu),
            other => {
                warn!("ignoring unknown KEYSIDE_SINK={other}");
                None
            }
        }
    }
}

/// What this GStreamer install can play beyond Direct H.264.
pub fn local_support() -> LocalSupport {
    let has = |n: &str| gst::ElementFactory::find(n).is_some();
    LocalSupport { webrtc: has("webrtcbin") && has("nicesrc") && has("rtph264depay"), mjpeg: has("jpegdec") }
}

/// A callback of the pipeline's owner that is told a leg, if it has been set.
type LegProbe = Arc<RwLock<Option<Arc<dyn Fn(LegId) + Send + Sync>>>>;
/// The callback set with `VideoPipeline::on_error`, if any.
type FaultSlot = Arc<RwLock<Option<webrtc::Faults>>>;

/// One front end in front of the sink: a source (an appsrc, or `webrtcbin` for WebRTC) and the elements that
/// turn its output into raw video, source first.
struct Branch {
    kind: StreamKind,
    leg: Option<LegId>,
    appsrc: Option<gst_app::AppSrc>,
    elements: Vec<gst::Element>,
    /// WebRTC: the branch's `webrtcbin` and its signalling.
    peer: Option<Arc<webrtc::Peer>>,
}

/// The pipeline's parts, shared by the `VideoPipeline` and its `FramePusher`s.
struct Shared {
    pipeline: gst::Pipeline,
    /// The one sink, kept for the pipeline's whole life; branches come and go in front of it.
    sink: gst::Element,
    decoder: String,
    probe: LegProbe,
    /// Told when a branch waits for a keyframe.
    behind: LegProbe,
    current: Mutex<Option<Branch>>,
    /// The kind whose branch last failed to build. Its frames are dropped instead of rebuilding the branch for
    /// every frame, until the next leg's `set_branch`.
    failed: Mutex<Option<StreamKind>>,
    /// The WebRTC leg whose branch failed to build, with the reason, until the next leg's `set_branch`. Its
    /// offer is answered with a failure instead of being dropped.
    failed_webrtc: Mutex<Option<(LegId, String)>>,
    /// The sound output and microphone of WebRTC branches.
    audio_io: AudioIo,
    /// Whether the sound is muted; kept across branches.
    muted: Arc<AtomicBool>,
    /// Where bus errors and the branches' own sound and microphone faults go.
    faults: FaultSlot,
}

fn tell(probe: &LegProbe, leg: LegId) {
    if let Some(f) = probe.read().unwrap_or_else(PoisonError::into_inner).as_ref() {
        f(leg);
    }
}

/// The reason to report for an offer of `leg` when the latest WebRTC branch failed to build for exactly that
/// leg; `None` for any other leg (stale legs stay ignored).
fn offer_failure(failed: Option<&(LegId, String)>, leg: LegId) -> Option<String> {
    failed.filter(|(l, _)| *l == leg).map(|(_, reason)| reason.clone())
}

impl Shared {
    /// Makes the branch for `kind` the current one, replacing a previous branch. Buffers leaving the new branch
    /// are reported with `leg` (none: not reported), fixed here, so frames of an old branch can't carry a newer
    /// leg's id.
    fn set_branch(&self, kind: StreamKind, leg: Option<LegId>) -> Result<Option<gst_app::AppSrc>> {
        let mut current = self.current.lock().unwrap_or_else(PoisonError::into_inner);
        let mut failed = self.failed.lock().unwrap_or_else(PoisonError::into_inner);
        *failed = None;
        let mut failed_webrtc = self.failed_webrtc.lock().unwrap_or_else(PoisonError::into_inner);
        *failed_webrtc = None;
        let note = |slot: &mut Option<(LegId, String)>, e: &anyhow::Error| {
            if let (StreamKind::WebRtc, Some(leg)) = (kind, leg) {
                *slot = Some((leg, format!("WebRTC couldn't start: {e}")));
            }
        };
        let branch = self.build(kind, leg).inspect_err(|e| {
            *failed = Some(kind);
            note(&mut failed_webrtc, e);
        })?;
        if let Some(old) = current.take() {
            self.remove(old);
        }
        if let Err(e) = self.start(&branch) {
            *failed = Some(kind);
            note(&mut failed_webrtc, &e);
            self.remove(branch);
            return Err(e);
        }
        let appsrc = branch.appsrc.clone();
        *current = Some(branch);
        Ok(appsrc)
    }

    /// Links a built branch to the sink and brings it to the pipeline's state.
    fn start(&self, branch: &Branch) -> Result<()> {
        let last = branch.elements.last().expect("a branch has elements");
        last.link(&self.sink).context("linking the branch to the sink")?;
        let unprerolled = matches!(self.pipeline.current_state(), gst::State::Null | gst::State::Ready)
            && self.pipeline.pending_state() == gst::State::Playing;
        if branch.appsrc.is_none() && unprerolled {
            // The sink alone couldn't preroll, so the pipeline is still on its way to PLAYING, without a clock,
            // and `webrtcbin`'s jitter buffer outputs nothing without one. Starting over from READY with the live
            // branch in place lets it take the pipeline straight to PLAYING.
            self.pipeline.set_state(gst::State::Ready).context("restarting the pipeline")?;
            self.pipeline.set_state(gst::State::Playing).context("restarting the pipeline")?;
        } else {
            for e in branch.elements.iter().rev() {
                e.sync_state_with_parent().context("starting the branch")?;
            }
        }
        Ok(())
    }

    fn build(&self, kind: StreamKind, leg: Option<LegId>) -> Result<Branch> {
        let mut peer = None;
        let behind = self.behind.clone();
        let ask = move || {
            if let Some(leg) = leg {
                tell(&behind, leg);
            }
        };
        let (caps, middle): (Option<gst::Caps>, Vec<gst::Element>) = match kind {
            StreamKind::Direct => (
                Some(
                    gst::Caps::builder("video/x-h264")
                        .field("stream-format", "byte-stream")
                        .field("alignment", "au")
                        .build(),
                ),
                vec![
                    gst::ElementFactory::make("h264parse").build()?,
                    backlog::recent_h264(ask)?,
                    gst::ElementFactory::make(&self.decoder).build()?,
                ],
            ),
            StreamKind::Mjpeg => (
                Some(gst::Caps::builder("image/jpeg").build()),
                vec![
                    backlog::newest_jpeg()?,
                    gst::ElementFactory::make("jpegdec")
                        .build()
                        .map_err(|_| anyhow!("needs GStreamer JPEG plugins"))?,
                    gst::ElementFactory::make("videoconvert").build()?,
                ],
            ),
            StreamKind::WebRtc => {
                let (p, elements) = webrtc::build(&self.decoder, self.branch_audio(), ask)?;
                peer = Some(p);
                (None, elements)
            }
        };
        let appsrc = caps.map(|caps| {
            gst_app::AppSrc::builder().is_live(true).do_timestamp(true).format(gst::Format::Time).caps(&caps).build()
        });
        let mut elements: Vec<gst::Element> = appsrc.iter().map(|a| a.clone().upcast()).collect();
        elements.extend(middle);
        self.pipeline.add_many(&elements)?;
        // `webrtcbin` is linked when its video pad appears; the rest is linked now.
        let skip = usize::from(appsrc.is_none());
        let linked = gst::Element::link_many(&elements[skip..]);
        let branch = Branch { kind, leg, appsrc, elements, peer };
        if let Err(e) = linked {
            self.remove(branch);
            return Err(e.into());
        }
        if let Some(leg) = leg {
            let last = branch.elements.last().expect("a branch has elements");
            let Some(pad) = last.static_pad("src") else {
                let e = anyhow!("{} has no src pad", last.name());
                self.remove(branch);
                return Err(e);
            };
            let probe = self.probe.clone();
            pad.add_probe(gst::PadProbeType::BUFFER, move |_, _| {
                tell(&probe, leg);
                gst::PadProbeReturn::Ok
            });
        }
        Ok(branch)
    }

    /// Sound for a new WebRTC branch; its faults go to whatever callback `on_error` set by then.
    fn branch_audio(&self) -> BranchAudio {
        let slot = self.faults.clone();
        let faults: webrtc::Faults = Arc::new(move |fault| {
            if let Some(f) = slot.read().unwrap_or_else(PoisonError::into_inner).as_ref() {
                f(fault);
            }
        });
        BranchAudio { io: self.audio_io.clone(), muted: self.muted.clone(), faults }
    }

    fn remove(&self, branch: Branch) {
        // WebRTC: what was added for `webrtcbin`'s pads (sound, fakesinks); nothing more is added once stopped.
        let extra = branch.peer.as_ref().map(|peer| {
            peer.stop();
            peer.take_extra()
        });
        let extra = extra.unwrap_or_default();
        // A pipeline that is still on its way to PLAYING goes on from a thread of its own. The lock keeps that from
        // restarting what stops here, before it is out of the pipeline.
        for e in branch.elements.iter().chain(&extra) {
            e.set_locked_state(true);
        }
        // `webrtcbin` stops last, once nothing can be waiting inside it: while it stops, it holds locks that its
        // neighbours may need to finish what they are doing, and it waits for them to finish. So first the
        // microphone, which pushes into it, then what it pushes into, from the far end.
        for mic in extra.iter().filter(|e| e.name() == MIC_BIN) {
            audio::stop_mic(mic);
        }
        // All of it is stopped before any of it is unlinked, so no element pushes into an unlinked pad.
        for e in extra.iter().chain(branch.elements.iter().rev()) {
            let _ = e.set_state(gst::State::Null);
        }
        if let Some(last) = branch.elements.last() {
            last.unlink(&self.sink);
        }
        let _ = self.pipeline.remove_many(&branch.elements);
        let _ = self.pipeline.remove_many(&extra);
    }

    /// Stops the whole pipeline. The microphone goes first, as in `remove`: the pipeline would stop `webrtcbin`
    /// before it.
    fn stop(&self) -> std::result::Result<gst::StateChangeSuccess, gst::StateChangeError> {
        if let Some(mic) = self.pipeline.by_name(MIC_BIN) {
            audio::stop_mic(&mic);
        }
        self.pipeline.set_state(gst::State::Null)
    }

    /// Leg `leg` ended: when the current branch is that leg's WebRTC branch, it is removed, and with it the sound
    /// output and the microphone, which would otherwise stay open until the next leg (there may be none for a
    /// while: a reconnect, a retry wait, a refused login). The sink keeps its last frame. Direct and MJPEG
    /// branches stay, as before; so does a newer leg's branch when the call comes late.
    fn end_leg(&self, leg: LegId) {
        let mut current = self.current.lock().unwrap_or_else(PoisonError::into_inner);
        if current.as_ref().is_some_and(|b| b.kind == StreamKind::WebRtc && b.leg == Some(leg))
            && let Some(branch) = current.take()
        {
            self.remove(branch);
        }
    }

    /// The peer of the current branch, if it is a WebRTC branch.
    fn current_peer(&self) -> Option<Arc<webrtc::Peer>> {
        self.current.lock().unwrap_or_else(PoisonError::into_inner).as_ref().and_then(|b| b.peer.clone())
    }

    /// The WebRTC peer of the current branch if it is the WebRTC branch of `leg`.
    fn peer(&self, leg: LegId) -> Option<Arc<webrtc::Peer>> {
        let current = self.current.lock().unwrap_or_else(PoisonError::into_inner);
        current.as_ref().filter(|b| b.leg == Some(leg)).and_then(|b| b.peer.clone())
    }

    /// The appsrc feeding `kind`, switching to that branch first when it isn't the current one. Never retries a
    /// branch that failed to build: its frames are dropped until the next leg, which then fails for lack of
    /// video.
    fn appsrc_for(&self, kind: StreamKind) -> Option<gst_app::AppSrc> {
        let current = self.current.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(b) = current.as_ref().filter(|b| b.kind == kind) {
            return b.appsrc.clone();
        }
        if *self.failed.lock().unwrap_or_else(PoisonError::into_inner) == Some(kind) {
            debug!("dropping a {kind:?} frame: its branch failed to build");
            return None;
        }
        drop(current);
        match self.set_branch(kind, None) {
            Ok(appsrc) => appsrc,
            Err(e) => {
                debug!("dropping {kind:?} frame: {e}");
                None
            }
        }
    }

    fn current_appsrc(&self) -> Option<gst_app::AppSrc> {
        self.current.lock().unwrap_or_else(PoisonError::into_inner).as_ref().and_then(|b| b.appsrc.clone())
    }
}

pub struct VideoPipeline {
    shared: Arc<Shared>,
    sink_mode: Option<SinkMode>,
}

/// Cheap, cloneable handle used to feed frames into the pipeline. A frame whose branch isn't the current one
/// switches the branch on the calling thread before it is pushed.
#[derive(Clone)]
pub struct FramePusher {
    shared: Arc<Shared>,
}

impl FramePusher {
    /// Pushes an H.264 access unit.
    pub fn push(&self, key: bool, data: bytes::Bytes) {
        self.push_buffer(StreamKind::Direct, key, data, None);
    }

    /// Like `push`, with an explicit presentation time (the appsrc only stamps buffers that have none).
    pub fn push_at(&self, key: bool, data: bytes::Bytes, pts: Duration) {
        self.push_buffer(StreamKind::Direct, key, data, Some(gst::ClockTime::from_nseconds(pts.as_nanos() as u64)));
    }

    /// Pushes one JPEG image.
    pub fn push_jpeg(&self, data: bytes::Bytes) {
        self.push_buffer(StreamKind::Mjpeg, true, data, None);
    }

    /// Makes the branch for `kind` the current one; its buffers are reported with `leg`.
    pub fn set_branch(&self, kind: StreamKind, leg: LegId) -> Result<()> {
        self.shared.set_branch(kind, Some(leg)).map(drop)
    }

    /// Leg `leg` ended; see `Shared::end_leg`.
    pub fn end_leg(&self, leg: LegId) {
        self.shared.end_leg(leg);
    }

    fn push_buffer(&self, kind: StreamKind, key: bool, data: bytes::Bytes, pts: Option<gst::ClockTime>) {
        let Some(appsrc) = self.shared.appsrc_for(kind) else { return };
        let mut buffer = gst::Buffer::from_slice(data);
        if let Some(pts) = pts {
            buffer.get_mut().expect("fresh buffer is writable").set_pts(pts);
        }
        if !key {
            buffer.get_mut().expect("fresh buffer is writable").set_flags(gst::BufferFlags::DELTA_UNIT);
        }
        match appsrc.push_buffer(buffer) {
            Ok(_) | Err(gst::FlowError::Flushing) => {}
            Err(e) => warn!("push_buffer failed: {e:?}"),
        }
    }
}

impl VideoPipeline {
    /// Builds a pipeline ending in `gtk4paintablesink`. Call on the main thread after GTK init.
    pub fn new_gtk(decoder_override: Option<&str>, sink_mode: Option<SinkMode>) -> Result<(Self, gdk::Paintable)> {
        let gtk_sink = gst::ElementFactory::make("gtk4paintablesink").build().context("gtk4paintablesink missing")?;
        let paintable = gtk_sink.property::<gdk::Paintable>("paintable");
        let has_gl = paintable.property::<Option<gdk::GLContext>>("gl-context").is_some();
        let mode = match (sink_mode, has_gl) {
            (Some(SinkMode::Cpu), _) => SinkMode::Cpu,
            (Some(SinkMode::Gl), false) => {
                warn!("GL sink requested but no GL context is available, using the CPU sink");
                SinkMode::Cpu
            }
            (_, true) => SinkMode::Gl,
            (_, false) => SinkMode::Cpu,
        };
        let sink: gst::Element = match mode {
            SinkMode::Gl => {
                let bin = gst::ElementFactory::make("glsinkbin").property("sink", &gtk_sink).build()?;
                bin.set_property("sync", false);
                bin
            }
            SinkMode::Cpu => {
                let bin = gst::Bin::new();
                let convert = gst::ElementFactory::make("videoconvert").build()?;
                gtk_sink.set_property("sync", false);
                bin.add_many([&convert, &gtk_sink])?;
                convert.link(&gtk_sink)?;
                let pad = convert.static_pad("sink").ok_or_else(|| anyhow!("videoconvert has no sink pad"))?;
                bin.add_pad(&gst::GhostPad::with_target(&pad)?)?;
                bin.upcast()
            }
        };
        let mut p = Self::build(decoder_override, sink, AudioIo::default())?;
        p.sink_mode = Some(mode);
        Ok((p, paintable))
    }

    /// Builds a pipeline ending in an arbitrary sink (used headless in tests). WebRTC sound goes to a
    /// `fakesink` and the microphone is a test tone ([`AudioIo::for_tests`]): never a real device.
    pub fn new_with_sink(decoder_override: Option<&str>, sink: gst::Element) -> Result<Self> {
        Self::build(decoder_override, sink, AudioIo::for_tests())
    }

    fn build(decoder_override: Option<&str>, sink: gst::Element, audio_io: AudioIo) -> Result<Self> {
        let decoder = pick_decoder(decoder_override, |n| gst::ElementFactory::find(n).is_some())
            .ok_or_else(|| anyhow!("no H.264 decoder available"))?;
        info!("using decoder {decoder}");
        let pipeline = gst::Pipeline::new();
        pipeline.add(&sink)?;
        let shared = Shared {
            pipeline,
            sink,
            decoder,
            probe: Arc::default(),
            behind: Arc::default(),
            current: Mutex::new(None),
            failed: Mutex::new(None),
            failed_webrtc: Mutex::new(None),
            audio_io,
            muted: Arc::default(),
            faults: Arc::default(),
        };
        Ok(Self { shared: Arc::new(shared), sink_mode: None })
    }

    pub fn decoder_name(&self) -> &str {
        &self.shared.decoder
    }

    pub fn sink_mode(&self) -> Option<SinkMode> {
        self.sink_mode
    }

    /// Makes the branch for `kind` the current one, replacing the previous branch; the sink and its paintable
    /// stay. Buffers leaving the branch are reported to the probe with `leg`. A `WebRtc` branch shows video once
    /// `webrtc_offer` is answered.
    pub fn set_branch(&self, kind: StreamKind, leg: LegId) -> Result<()> {
        self.shared.set_branch(kind, Some(leg)).map(drop)
    }

    /// Answers leg `leg`'s WebRTC offer on its branch: sets the remote offer (STUN server `stun`), creates and sets
    /// the answer, and reports the answer, local candidates and failures through `out`. `mic` is whether the leg
    /// asked for the microphone (the session's `sent.mic`); it is sent when the offer takes it too. Ignored unless
    /// the current branch is the WebRTC branch of `leg` and hasn't answered yet.
    pub fn webrtc_offer(&self, leg: LegId, sdp: &str, stun: Option<&str>, mic: bool, out: WebRtcOut) {
        match self.shared.peer(leg) {
            Some(peer) => peer.offer(sdp, stun, mic, out),
            None => {
                let failed = self.shared.failed_webrtc.lock().unwrap_or_else(PoisonError::into_inner).clone();
                if let Some(reason) = offer_failure(failed.as_ref(), leg) {
                    // The branch for this very leg couldn't be built: fail the leg now, not after its timeout.
                    warn!("can't answer the WebRTC offer for {leg:?}: {reason}");
                    (out.failed)(reason);
                } else {
                    debug!("ignoring a WebRTC offer for {leg:?}: not the current WebRTC branch");
                }
            }
        }
    }

    /// Adds a remote ICE candidate of leg `leg`; ignored unless the current branch is that leg's WebRTC branch.
    pub fn webrtc_remote_candidate(&self, leg: LegId, mline: u32, candidate: &str) {
        match self.shared.peer(leg) {
            Some(peer) => peer.add_remote_candidate(mline, candidate),
            None => debug!("ignoring a WebRTC candidate for {leg:?}: not the current WebRTC branch"),
        }
    }

    /// Calls `f(leg)` for every buffer leaving a branch, with the leg that branch was set for (from a streaming
    /// thread). Replaces the previous probe.
    pub fn set_buffer_probe(&self, f: impl Fn(LegId) + Send + Sync + 'static) {
        *self.shared.probe.write().unwrap_or_else(PoisonError::into_inner) = Some(Arc::new(f));
    }

    /// Calls `f(leg)` when the branch set for `leg` fell behind and needs a keyframe to go on (from a streaming
    /// thread), and again every second or so until it gets one. Replaces the previous probe.
    pub fn set_behind_probe(&self, f: impl Fn(LegId) + Send + Sync + 'static) {
        *self.shared.behind.write().unwrap_or_else(PoisonError::into_inner) = Some(Arc::new(f));
    }

    /// Reports every decoded frame to the session, tagged with the leg of the branch it came from, and when a
    /// branch needs a keyframe.
    pub fn set_frame_reporter(&self, reporter: FrameReporter) {
        let r = reporter.clone();
        self.set_buffer_probe(move |leg| r.seen(leg));
        self.set_behind_probe(move |leg| reporter.behind(leg));
    }

    pub fn play(&self) -> Result<()> {
        self.shared.pipeline.set_state(gst::State::Playing).context("set Playing")?;
        Ok(())
    }

    pub fn stop(&self) {
        if let Err(e) = self.shared.stop() {
            error!("failed to stop pipeline: {e}");
        }
    }

    pub fn end_of_stream(&self) {
        if let Some(Err(e)) = self.shared.current_appsrc().map(|a| a.end_of_stream()) {
            debug!("end_of_stream failed: {e:?}");
        }
    }

    pub fn bus(&self) -> gst::Bus {
        self.shared.pipeline.bus().expect("pipeline has a bus")
    }

    /// Calls `f` with every `ERROR` bus message, classified by the part of the pipeline it came from, and with
    /// the sound and microphone faults the WebRTC branch finds itself (from GStreamer threads).
    pub fn on_error(&self, f: impl Fn(PipelineFault) + Send + Sync + 'static) {
        let f: webrtc::Faults = Arc::new(f);
        *self.shared.faults.write().unwrap_or_else(PoisonError::into_inner) = Some(f.clone());
        self.bus().set_sync_handler(move |_, msg| {
            if let gst::MessageView::Error(e) = msg.view() {
                let src = msg.src().map(|s| s.path_string()).unwrap_or_default();
                error!("pipeline error from {src}: {} ({:?})", e.error(), e.debug());
                f(fault_of(src.as_str(), e.error().to_string()));
            }
            gst::BusSyncReply::Pass
        });
    }

    /// Mutes or unmutes the WebRTC sound, now and for later branches. The stream keeps flowing.
    pub fn set_muted(&self, on: bool) {
        self.shared.muted.store(on, Ordering::SeqCst);
        if let Some(peer) = self.shared.current_peer() {
            peer.set_muted(on);
        }
    }

    /// The sink element of the current WebRTC branch's sound bin (a `fakesink` in tests), once the sound pad
    /// has appeared.
    #[doc(hidden)]
    pub fn audio_sink_for_tests(&self) -> Option<gst::Element> {
        self.shared.current_peer()?.audio_sink()
    }

    pub fn frame_pusher(&self) -> FramePusher {
        FramePusher { shared: self.shared.clone() }
    }
}

impl Drop for VideoPipeline {
    fn drop(&mut self) {
        let _ = self.shared.stop();
    }
}

#[cfg(test)]
mod offer_failure_tests {
    use super::*;

    #[test]
    fn failed_branch_fails_its_own_leg_only() {
        let failed = (LegId::for_test(3), "WebRTC couldn't start: boom".to_owned());
        assert_eq!(offer_failure(Some(&failed), LegId::for_test(3)).as_deref(), Some("WebRTC couldn't start: boom"));
        // A stale leg's offer stays ignored.
        assert_eq!(offer_failure(Some(&failed), LegId::for_test(2)), None);
        assert_eq!(offer_failure(None, LegId::for_test(3)), None);
    }
}

/// The WebRTC branch's sound, driven without a peer: an Opus RTP source in the pipeline stands in for
/// `webrtcbin`'s audio pad, so no UDP and no device are needed.
#[cfg(test)]
mod branch_audio_tests {
    use std::collections::HashSet;
    use std::sync::atomic::AtomicUsize;
    use std::time::Instant;

    use fake_kvmd::skip::{Need, skip};

    use super::*;
    use crate::audio::{AUDIO_SINK, OUT_BIN, VOLUME, audio_support};

    /// GStreamer with the WebRTC and Opus plugins (and an H.264 decoder); otherwise skips.
    fn ready(test: &str) -> bool {
        gst::init().unwrap();
        let has = |n: &str| gst::ElementFactory::find(n).is_some();
        if !(audio_support() && has("webrtcbin") && pick_decoder(None, has).is_some()) {
            skip(test, Need::GstElements, "GStreamer WebRTC/Opus plugins or an H.264 decoder are missing");
            return false;
        }
        true
    }

    fn pipeline_with(io: AudioIo) -> VideoPipeline {
        let sink = gst::ElementFactory::make("fakesink").property("sync", false).property("async", false).build();
        VideoPipeline::build(None, sink.unwrap(), io).unwrap()
    }

    /// `audiotestsrc ! opusenc ! rtpopuspay` added to the pipeline, not started; returns its elements, source
    /// first. The payloader's src pad looks like `webrtcbin`'s Opus pad.
    fn opus_source(p: &VideoPipeline) -> Vec<gst::Element> {
        let src = gst::ElementFactory::make("audiotestsrc").property("is-live", true).build().unwrap();
        let enc = gst::ElementFactory::make("opusenc").build().unwrap();
        let pay = gst::ElementFactory::make("rtpopuspay").build().unwrap();
        let elements = vec![src, enc, pay];
        p.shared.pipeline.add_many(&elements).unwrap();
        gst::Element::link_many(&elements).unwrap();
        elements
    }

    fn webrtc_peer(p: &VideoPipeline, leg: LegId) -> Arc<webrtc::Peer> {
        p.set_branch(StreamKind::WebRtc, leg).unwrap();
        p.shared.peer(leg).expect("the WebRTC branch's peer")
    }

    fn pad_of(e: &gst::Element) -> gst::Pad {
        e.static_pad("src").unwrap()
    }

    fn children(p: &VideoPipeline) -> HashSet<String> {
        p.shared.pipeline.children().iter().map(|c| c.name().to_string()).collect()
    }

    fn bin(p: &VideoPipeline) -> gst::Pipeline {
        p.shared.pipeline.clone()
    }

    #[test]
    fn opus_pad_plays_through_the_sound_bin_and_mute_follows() {
        if !ready("opus_pad_plays_through_the_sound_bin_and_mute_follows") {
            return;
        }
        let p = pipeline_with(AudioIo::for_tests());
        p.set_muted(true);
        let peer = webrtc_peer(&p, LegId::for_test(1));
        p.play().unwrap();
        // As `webrtcbin` does: the pad appears while playing, then data flows.
        let source = opus_source(&p);
        peer.on_pad(bin(&p).upcast_ref(), &pad_of(source.last().unwrap()));
        // `webrtcbin`'s own sources are playing already; the new sound sink's preroll only puts the pipeline
        // into lost state, in which `sync_state_with_parent` would leave this live source paused.
        for e in source.iter().rev() {
            e.set_state(gst::State::Playing).unwrap();
        }

        let sink = p.audio_sink_for_tests().expect("the sound bin's sink");
        assert_eq!(sink.name(), AUDIO_SINK);
        assert_eq!(sink.factory().unwrap().name(), "fakesink");
        let out = bin(&p).by_name(OUT_BIN).expect("the sound bin is in the pipeline");
        let vol = out.downcast_ref::<gst::Bin>().unwrap().by_name(VOLUME).unwrap();
        assert!(vol.property::<bool>("mute"), "starts with the pipeline's mute flag");

        let buffers = Arc::new(AtomicUsize::new(0));
        let count = buffers.clone();
        sink.static_pad("sink").unwrap().add_probe(gst::PadProbeType::BUFFER, move |_, _| {
            count.fetch_add(1, Ordering::SeqCst);
            gst::PadProbeReturn::Ok
        });
        let wait_for = |n: usize| {
            let deadline = Instant::now() + Duration::from_secs(10);
            while buffers.load(Ordering::SeqCst) < n {
                assert!(Instant::now() < deadline, "{} sound buffers", buffers.load(Ordering::SeqCst));
                std::thread::sleep(Duration::from_millis(20));
            }
        };
        wait_for(10);
        p.set_muted(false);
        assert!(!vol.property::<bool>("mute"));
        p.set_muted(true);
        assert!(vol.property::<bool>("mute"));
        let seen = buffers.load(Ordering::SeqCst);
        wait_for(seen + 10);
        p.stop();
    }

    #[test]
    fn replacing_the_branch_removes_sound_and_fallback_sinks() {
        if !ready("replacing_the_branch_removes_sound_and_fallback_sinks") {
            return;
        }
        let p = pipeline_with(AudioIo::for_tests());
        let peer = webrtc_peer(&p, LegId::for_test(1));
        let opus = opus_source(&p);
        // A second Opus pad gets a fakesink, not a second sound bin.
        let opus2 = opus_source(&p);
        // Raw audio is no stream the branch knows: it gets a fakesink.
        let other = gst::ElementFactory::make("audiotestsrc").build().unwrap();
        bin(&p).add(&other).unwrap();
        let before = children(&p);
        peer.on_pad(bin(&p).upcast_ref(), &pad_of(opus.last().unwrap()));
        peer.on_pad(bin(&p).upcast_ref(), &pad_of(opus2.last().unwrap()));
        peer.on_pad(bin(&p).upcast_ref(), &pad_of(&other));
        let added: HashSet<String> = children(&p).difference(&before).cloned().collect();
        assert_eq!(added.len(), 3, "a sound bin and two fakesinks: {added:?}");
        assert!(added.contains(OUT_BIN));
        assert!(pad_of(&other).is_linked() && pad_of(opus2.last().unwrap()).is_linked());

        p.set_branch(StreamKind::WebRtc, LegId::for_test(2)).unwrap();
        let left: Vec<_> = children(&p).intersection(&added).cloned().collect();
        assert!(left.is_empty(), "left in the pipeline: {left:?}");
        assert!(p.audio_sink_for_tests().is_none());
    }

    #[test]
    fn late_pad_of_a_removed_branch_adds_nothing() {
        if !ready("late_pad_of_a_removed_branch_adds_nothing") {
            return;
        }
        let p = pipeline_with(AudioIo::for_tests());
        let old = webrtc_peer(&p, LegId::for_test(1));
        p.set_branch(StreamKind::WebRtc, LegId::for_test(2)).unwrap();
        let opus = opus_source(&p);
        let before = children(&p);
        old.on_pad(bin(&p).upcast_ref(), &pad_of(opus.last().unwrap()));
        assert_eq!(children(&p), before);
        assert!(!pad_of(opus.last().unwrap()).is_linked());
        assert!(p.audio_sink_for_tests().is_none());
    }

    #[test]
    fn sound_output_that_cant_start_is_removed_and_reported() {
        if !ready("sound_output_that_cant_start_is_removed_and_reported") {
            return;
        }
        // `filesink` without a location fails to start, as an unopenable sound device does. No device involved.
        let p = pipeline_with(AudioIo { sink: "filesink".into(), mic: "audiotestsrc".into() });
        let faults = Arc::new(Mutex::new(Vec::new()));
        let seen = faults.clone();
        p.on_error(move |f| seen.lock().unwrap().push(f));
        let peer = webrtc_peer(&p, LegId::for_test(1));
        p.shared.pipeline.set_state(gst::State::Paused).unwrap();
        let opus = opus_source(&p);
        let pay_src = pad_of(opus.last().unwrap());
        peer.on_pad(bin(&p).upcast_ref(), &pay_src);

        assert!(bin(&p).by_name(OUT_BIN).is_none(), "the failed sound bin is removed");
        assert!(p.audio_sink_for_tests().is_none());
        assert!(pay_src.is_linked(), "the pad goes to a fakesink instead");
        let faults = faults.lock().unwrap();
        assert!(
            faults.iter().any(|f| matches!(f, PipelineFault::AudioOut(_))),
            "a sound fault is reported: {faults:?}"
        );
        assert!(!faults.iter().any(|f| matches!(f, PipelineFault::Video(_))), "no video fault: {faults:?}");
        drop(faults);
        p.stop();
    }

    #[test]
    fn replacing_the_branch_removes_the_mic() {
        if !ready("replacing_the_branch_removes_the_mic") {
            return;
        }
        let p = pipeline_with(AudioIo::for_tests());
        let leg = LegId::for_test(1);
        p.set_branch(StreamKind::WebRtc, leg).unwrap();
        p.play().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let out = WebRtcOut {
            answer: Box::new(move |sdp| {
                let _ = tx.send(sdp);
            }),
            candidate: Box::new(|_, _| {}),
            done: Box::new(|| {}),
            failed: Box::new(|_| {}),
        };
        let offer = webrtc::tests::ustreamer_offer(Some("sendrecv"));
        p.webrtc_offer(leg, &offer, None, true, out);
        rx.recv_timeout(Duration::from_secs(10)).expect("an answer");
        let mic = bin(&p).by_name(MIC_BIN).expect("the microphone bin is in the pipeline");

        p.set_branch(StreamKind::WebRtc, LegId::for_test(2)).unwrap();
        assert!(bin(&p).by_name(MIC_BIN).is_none(), "the microphone bin is removed with its branch");
        assert_eq!(mic.current_state(), gst::State::Null, "the microphone is closed");
        p.stop();
    }

    /// The WebRTC branch of `leg`, answered for an offer with sound and a microphone the device receives, with
    /// its sound pad added; returns once the microphone and sound bins are in the pipeline.
    fn branch_with_sound_and_mic(p: &VideoPipeline, leg: LegId) {
        let peer = webrtc_peer(p, leg);
        p.play().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let out = WebRtcOut {
            answer: Box::new(move |sdp| {
                let _ = tx.send(sdp);
            }),
            candidate: Box::new(|_, _| {}),
            done: Box::new(|| {}),
            failed: Box::new(|_| {}),
        };
        p.webrtc_offer(leg, &webrtc::tests::ustreamer_offer(Some("sendrecv")), None, true, out);
        rx.recv_timeout(Duration::from_secs(10)).expect("an answer");
        let opus = opus_source(p);
        peer.on_pad(bin(p).upcast_ref(), &pad_of(opus.last().unwrap()));
        assert!(bin(p).by_name(MIC_BIN).is_some() && bin(p).by_name(OUT_BIN).is_some());
    }

    #[test]
    fn ending_the_leg_closes_its_sound_and_mic() {
        if !ready("ending_the_leg_closes_its_sound_and_mic") {
            return;
        }
        let p = pipeline_with(AudioIo::for_tests());
        let leg = LegId::for_test(1);
        branch_with_sound_and_mic(&p, leg);
        let mic = bin(&p).by_name(MIC_BIN).unwrap();
        let out = bin(&p).by_name(OUT_BIN).unwrap();

        // Another leg's end (a late call for an older leg) leaves this one alone.
        p.frame_pusher().end_leg(LegId::for_test(7));
        assert!(bin(&p).by_name(MIC_BIN).is_some() && bin(&p).by_name(OUT_BIN).is_some());

        // No leg follows (a reconnect, a retry wait): the leg's end alone closes both.
        kvmd_client::media::FrameSink::end_leg(&mut p.frame_pusher(), leg);
        assert!(bin(&p).by_name(MIC_BIN).is_none(), "the microphone bin is removed");
        assert!(bin(&p).by_name(OUT_BIN).is_none(), "the sound bin is removed");
        assert_eq!(mic.current_state(), gst::State::Null, "the microphone is closed");
        assert_eq!(out.current_state(), gst::State::Null, "the sound output is closed");
        assert!(p.shared.peer(leg).is_none(), "the leg's branch is gone");
        p.stop();
    }

    #[test]
    fn a_late_end_of_an_old_leg_keeps_the_new_branch() {
        if !ready("a_late_end_of_an_old_leg_keeps_the_new_branch") {
            return;
        }
        let p = pipeline_with(AudioIo::for_tests());
        let _ = webrtc_peer(&p, LegId::for_test(1));
        let new = LegId::for_test(2);
        branch_with_sound_and_mic(&p, new);
        p.frame_pusher().end_leg(LegId::for_test(1));
        assert!(p.shared.peer(new).is_some());
        assert!(bin(&p).by_name(MIC_BIN).is_some() && bin(&p).by_name(OUT_BIN).is_some());
        p.stop();
    }

    #[test]
    fn ending_a_direct_leg_keeps_its_branch() {
        if !ready("ending_a_direct_leg_keeps_its_branch") {
            return;
        }
        let p = pipeline_with(AudioIo::for_tests());
        let leg = LegId::for_test(1);
        p.set_branch(StreamKind::Direct, leg).unwrap();
        let before = children(&p);
        p.frame_pusher().end_leg(leg);
        assert_eq!(children(&p), before);
        assert!(p.shared.current_appsrc().is_some(), "the Direct branch stays, as before");
    }

    #[test]
    fn mute_flag_is_kept_for_later_branches() {
        if !ready("mute_flag_is_kept_for_later_branches") {
            return;
        }
        let p = pipeline_with(AudioIo::for_tests());
        p.set_muted(true);
        let _ = webrtc_peer(&p, LegId::for_test(1));
        let peer = webrtc_peer(&p, LegId::for_test(2));
        let opus = opus_source(&p);
        peer.on_pad(bin(&p).upcast_ref(), &pad_of(opus.last().unwrap()));
        let out = bin(&p).by_name(OUT_BIN).unwrap();
        assert!(out.downcast_ref::<gst::Bin>().unwrap().by_name(VOLUME).unwrap().property::<bool>("mute"));
    }
}
