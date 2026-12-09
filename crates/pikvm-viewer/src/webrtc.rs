//! The WebRTC branch's front end (`webrtcbin`, bundle-policy max-bundle, feeding `rtph264depay ! h264parse !
//! <decoder>`) and the signalling glue between it and the session.
//!
//! `webrtcbin` signals fire on GStreamer threads; their handlers only call the [`WebRtcOut`] closures.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use anyhow::{Result, anyhow};
use gst::prelude::*;
use kvmd_client::session::{LegId, SessionEvent, SessionHandle};
use tracing::{debug, warn};

use crate::audio::{self, AudioIo, PipelineFault};
use crate::video::VideoPipeline;

/// The reason reported when the WebRTC peer gives up.
const NETWORK_FAILED: &str = "WebRTC couldn't connect (network)";

/// Where the local peer's signalling goes, all bound to the leg of the offer being answered. Called from
/// GStreamer threads.
pub struct WebRtcOut {
    pub answer: Box<dyn Fn(String) + Send + Sync>,
    pub candidate: Box<dyn Fn(u32, String) + Send + Sync>,
    pub done: Box<dyn Fn() + Send + Sync>,
    pub failed: Box<dyn Fn(String) + Send + Sync>,
}

/// One piece of local signalling for the session, as a message (for marshalling to the thread that owns the
/// `SessionHandle`).
#[derive(Debug, Clone, PartialEq)]
pub enum WebRtcSignal {
    Answer(LegId, String),
    Candidate(LegId, u32, String),
    Done(LegId),
    Failed(LegId, String),
}

impl WebRtcSignal {
    /// Hands the signal to the session.
    pub fn apply(self, h: &SessionHandle) {
        match self {
            WebRtcSignal::Answer(leg, sdp) => h.webrtc_answer(leg, sdp),
            WebRtcSignal::Candidate(leg, mline, c) => h.webrtc_candidate(leg, mline, c),
            WebRtcSignal::Done(leg) => h.webrtc_candidates_done(leg),
            WebRtcSignal::Failed(leg, reason) => h.webrtc_failed(leg, reason),
        }
    }
}

impl WebRtcOut {
    /// Outputs that turn everything into [`WebRtcSignal`]s for `leg` and pass them to `send`.
    pub fn signals(leg: LegId, send: impl Fn(WebRtcSignal) + Clone + Send + Sync + 'static) -> WebRtcOut {
        let (s1, s2, s3, s4) = (send.clone(), send.clone(), send.clone(), send);
        WebRtcOut {
            answer: Box::new(move |sdp| s1(WebRtcSignal::Answer(leg, sdp))),
            candidate: Box::new(move |mline, c| s2(WebRtcSignal::Candidate(leg, mline, c))),
            done: Box::new(move || s3(WebRtcSignal::Done(leg))),
            failed: Box::new(move |reason| s4(WebRtcSignal::Failed(leg, reason))),
        }
    }
}

/// Routes the session's WebRTC events into the pipeline; the local signalling comes back through `send`.
/// Other events are ignored.
pub fn on_session_event(
    pipeline: &VideoPipeline,
    ev: &SessionEvent,
    send: impl Fn(WebRtcSignal) + Clone + Send + Sync + 'static,
) {
    match ev {
        SessionEvent::WebRtcOffer { leg, sdp, stun, .. } => {
            debug!("WebRTC offer: {sdp}");
            pipeline.webrtc_offer(*leg, sdp, stun.as_deref(), WebRtcOut::signals(*leg, send));
        }
        SessionEvent::WebRtcCandidate { leg, mline, candidate } => {
            pipeline.webrtc_remote_candidate(*leg, *mline, candidate);
        }
        _ => {}
    }
}

/// `stun:host:port` (as kvmd sends it) in `webrtcbin`'s `stun://host:port` form.
fn stun_server(url: &str) -> String {
    match url.strip_prefix("stun:") {
        Some(rest) if !rest.starts_with("//") => format!("stun://{rest}"),
        _ => url.to_owned(),
    }
}

/// Where the pipeline's faults go (the callback set with `VideoPipeline::on_error`). Called from GStreamer
/// threads.
pub(crate) type Faults = Arc<dyn Fn(PipelineFault) + Send + Sync>;

/// What the WebRTC branch needs for sound.
pub(crate) struct BranchAudio {
    pub io: AudioIo,
    /// Whether the sound starts muted; the pipeline's mute flag, shared with every branch.
    pub muted: Arc<AtomicBool>,
    /// Sound and microphone faults that aren't bus errors (an output that can't start, a mic pad that can't be
    /// linked).
    pub faults: Faults,
}

/// The branch's `webrtcbin`, which answers one offer.
pub(crate) struct Peer {
    webrtcbin: gst::Element,
    answered: AtomicBool,
    /// Set when the branch is removed: the peer connection closing then is ours, not a failure, and pads that
    /// appear late get nothing added.
    stopping: Arc<AtomicBool>,
    /// The video depayloader's sink, where the H.264 pad goes.
    depay_sink: gst::Pad,
    audio: BranchAudio,
    /// The playback bin ([`audio::OUT_BIN`]) once the Opus pad has appeared.
    audio_out: Mutex<Option<gst::Bin>>,
    /// Elements added to the pipeline for `webrtcbin`'s pads (the playback bin, fallback fakesinks), removed
    /// with the branch. Its lock also orders adding them against [`Peer::take_extra`].
    extra: Mutex<Vec<gst::Element>>,
}

/// The branch's elements, source first: `webrtcbin`, then `rtph264depay ! h264parse ! decoder` linked
/// together. `webrtcbin`'s pads are handled as they appear (see [`Peer::on_pad`]): H.264 goes to the
/// depayloader, Opus to a playback bin, anything else to a fakesink.
pub(crate) fn build(decoder: &str, audio: BranchAudio) -> Result<(Arc<Peer>, Vec<gst::Element>)> {
    let missing = |_| anyhow!("needs GStreamer WebRTC plugins (libnice)");
    let webrtcbin = gst::ElementFactory::make("webrtcbin")
        .property_from_str("bundle-policy", "max-bundle")
        .build()
        .map_err(missing)?;
    let depay = gst::ElementFactory::make("rtph264depay").build().map_err(missing)?;
    let parse = gst::ElementFactory::make("h264parse").build()?;
    let decoder = gst::ElementFactory::make(decoder).build()?;
    let depay_sink = depay.static_pad("sink").ok_or_else(|| anyhow!("rtph264depay has no sink pad"))?;
    let peer = Arc::new(Peer {
        webrtcbin: webrtcbin.clone(),
        answered: false.into(),
        stopping: Arc::default(),
        depay_sink,
        audio,
        audio_out: Mutex::default(),
        extra: Mutex::default(),
    });
    // Weak: `webrtcbin` holds this closure and the peer holds `webrtcbin`.
    let weak = Arc::downgrade(&peer);
    webrtcbin.connect_pad_added(move |wb, pad| {
        let Some(peer) = weak.upgrade() else { return };
        match wb.parent().and_then(|p| p.downcast::<gst::Bin>().ok()) {
            Some(parent) => peer.on_pad(&parent, pad),
            None => debug!("ignoring WebRTC pad {}: the branch is out of the pipeline", pad.name()),
        }
    });
    Ok((peer, vec![webrtcbin, depay, parse, decoder]))
}

/// What a `webrtcbin` source pad carries, from its caps.
#[derive(Debug, PartialEq, Eq)]
enum PadMedia {
    H264,
    Opus,
    Other,
}

fn pad_media(caps: &gst::CapsRef) -> PadMedia {
    let h264 = gst::Caps::builder("application/x-rtp").field("encoding-name", "H264").build();
    let opus = gst::Caps::builder("application/x-rtp").field("media", "audio").field("encoding-name", "OPUS").build();
    if caps.can_intersect(&h264) {
        PadMedia::H264
    } else if caps.can_intersect(&opus) {
        PadMedia::Opus
    } else {
        PadMedia::Other
    }
}

impl Peer {
    /// Handles a new pad of `webrtcbin` (whose parent is `parent`): H.264 is linked to the depayloader; the
    /// first Opus pad gets the playback bin; anything else (or when the bin can't start) gets a fakesink, so
    /// an unexpected stream can't stall `webrtcbin` with not-linked. Nothing is added once the branch stops.
    pub(crate) fn on_pad(&self, parent: &gst::Bin, pad: &gst::Pad) {
        if pad.direction() != gst::PadDirection::Src {
            return;
        }
        let caps = pad.current_caps().unwrap_or_else(|| pad.query_caps(None));
        let media = pad_media(&caps);
        debug!("WebRTC pad {}: {media:?} ({caps})", pad.name());
        if media == PadMedia::H264 && !self.depay_sink.is_linked() {
            if let Err(e) = pad.link(&self.depay_sink) {
                warn!("can't link the WebRTC video pad: {e:?}");
            }
            return;
        }
        // Held while adding, so `take_extra` (after `stop`) sees every element added before it, and nothing is
        // added after it.
        let mut extra = self.extra.lock().unwrap_or_else(PoisonError::into_inner);
        if self.stopping.load(Ordering::SeqCst) {
            return debug!("not linking WebRTC pad {}: the branch is stopping", pad.name());
        }
        let mut audio_out = self.audio_out.lock().unwrap_or_else(PoisonError::into_inner);
        if media == PadMedia::Opus && audio_out.is_none() {
            match self.add_output(parent, pad) {
                Ok(bin) => {
                    extra.push(bin.clone().upcast());
                    *audio_out = Some(bin);
                    return;
                }
                Err(e) => {
                    warn!("can't play the WebRTC sound: {e:#}");
                    (self.audio.faults)(PipelineFault::AudioOut(format!("{e:#}")));
                }
            }
        }
        match add_fakesink(parent, pad) {
            Ok(sink) => extra.push(sink),
            Err(e) => warn!("can't link WebRTC pad {}: {e:#}", pad.name()),
        }
    }

    /// Adds the playback bin to `parent`, links `pad` to it and starts it. On failure nothing stays added.
    fn add_output(&self, parent: &gst::Bin, pad: &gst::Pad) -> Result<gst::Bin> {
        let bin = audio::output_bin(&self.audio.io, self.audio.muted.load(Ordering::SeqCst))?;
        parent.add(&bin)?;
        let started = (|| {
            let sink = bin.static_pad("sink").ok_or_else(|| anyhow!("the sound bin has no sink pad"))?;
            pad.link(&sink).map_err(|e| anyhow!("linking the sound pad: {e:?}"))?;
            bin.sync_state_with_parent().map_err(|_| anyhow!("couldn't start the sound output"))
        })();
        if let Err(e) = started {
            let _ = bin.set_state(gst::State::Null);
            let _ = parent.remove(&bin);
            return Err(e);
        }
        Ok(bin)
    }

    /// Mutes or unmutes the playback bin, if there is one. Callers set the shared flag first, so a bin made
    /// meanwhile starts with the new value.
    pub(crate) fn set_muted(&self, on: bool) {
        let audio_out = self.audio_out.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(vol) = audio_out.as_ref().and_then(|b| b.by_name(audio::VOLUME)) {
            vol.set_property("mute", on);
        }
    }

    /// The playback bin's sink element, if the bin exists.
    pub(crate) fn audio_sink(&self) -> Option<gst::Element> {
        let audio_out = self.audio_out.lock().unwrap_or_else(PoisonError::into_inner);
        audio_out.as_ref().and_then(|b| b.by_name(audio::AUDIO_SINK))
    }

    /// Hands over the elements added for `webrtcbin`'s pads, for removal with the branch. Call after
    /// [`Peer::stop`]: nothing is added afterwards.
    pub(crate) fn take_extra(&self) -> Vec<gst::Element> {
        let mut extra = self.extra.lock().unwrap_or_else(PoisonError::into_inner);
        self.audio_out.lock().unwrap_or_else(PoisonError::into_inner).take();
        std::mem::take(&mut *extra)
    }

    /// Answers `sdp`; only the first offer is answered (a branch serves one leg).
    pub(crate) fn offer(&self, sdp: &str, stun: Option<&str>, out: WebRtcOut) {
        if self.answered.swap(true, Ordering::SeqCst) {
            debug!("ignoring a second WebRTC offer on one branch");
            return;
        }
        answer(&self.webrtcbin, sdp, stun, out, self.stopping.clone());
    }

    /// The branch is going away; whatever the connection does from now on is not reported.
    pub(crate) fn stop(&self) {
        self.stopping.store(true, Ordering::SeqCst);
    }

    /// Applies a candidate trickled by the device. Valid as soon as the offer is set, also before the answer
    /// is. The empty end-of-candidates marker isn't needed.
    pub(crate) fn add_remote_candidate(&self, mline: u32, candidate: &str) {
        if !candidate.is_empty() {
            self.webrtcbin.emit_by_name::<()>("add-ice-candidate", &[&mline, &candidate]);
        }
    }
}

/// Answers `sdp` on `webrtcbin`: sets the remote offer, creates and sets the answer (handed to `out.answer`
/// before it is set, so it precedes every local candidate), and forwards local candidates and failures.
fn answer(webrtcbin: &gst::Element, sdp: &str, stun: Option<&str>, out: WebRtcOut, stopping: Arc<AtomicBool>) {
    let out = Arc::new(out);
    let failed = Arc::new(AtomicBool::new(false));
    let fail = {
        let (out, failed) = (out.clone(), failed.clone());
        move |why: &str| {
            if stopping.load(Ordering::SeqCst) {
                return debug!("WebRTC ended while stopping: {why}");
            }
            warn!("WebRTC failed: {why}");
            if !failed.swap(true, Ordering::SeqCst) {
                (out.failed)(NETWORK_FAILED.to_owned());
            }
        }
    };
    let offer = match gst_sdp::SDPMessage::parse_buffer(sdp.as_bytes()) {
        Ok(m) => gst_webrtc::WebRTCSessionDescription::new(gst_webrtc::WebRTCSDPType::Offer, m),
        Err(_) => return fail("unparsable offer SDP"),
    };
    if let Some(stun) = stun {
        webrtcbin.set_property("stun-server", stun_server(stun));
    }

    let done = Arc::new(AtomicBool::new(false));
    let finish = {
        let (out, done) = (out.clone(), done.clone());
        move || {
            if !done.swap(true, Ordering::SeqCst) {
                (out.done)();
            }
        }
    };
    {
        let (out, finish) = (out.clone(), finish.clone());
        webrtcbin.connect("on-ice-candidate", false, move |args| {
            let mline = args[1].get::<u32>().ok()?;
            let candidate = args[2].get::<String>().ok()?;
            if candidate.is_empty() {
                finish();
            } else {
                (out.candidate)(mline, candidate);
            }
            None
        });
    }
    webrtcbin.connect_notify(Some("ice-gathering-state"), move |e, _| {
        if e.property::<gst_webrtc::WebRTCICEGatheringState>("ice-gathering-state")
            == gst_webrtc::WebRTCICEGatheringState::Complete
        {
            finish();
        }
    });
    {
        let fail = fail.clone();
        webrtcbin.connect_notify(Some("ice-connection-state"), move |e, _| {
            let state = e.property::<gst_webrtc::WebRTCICEConnectionState>("ice-connection-state");
            if state == gst_webrtc::WebRTCICEConnectionState::Failed {
                fail("ICE failed");
            }
        });
    }
    {
        // DTLS failures end the peer connection; so does the remote closing it (DTLS close), which we didn't
        // ask for unless the branch is stopping.
        let fail = fail.clone();
        webrtcbin.connect_notify(Some("connection-state"), move |e, _| {
            use gst_webrtc::WebRTCPeerConnectionState as State;
            match e.property::<State>("connection-state") {
                State::Failed => fail("peer connection failed (DTLS)"),
                State::Closed => fail("peer connection closed"),
                _ => {}
            }
        });
    }

    let wb = webrtcbin.downgrade();
    let on_remote_set = gst::Promise::with_change_func(move |reply| {
        if let Err(why) = reply_ok(reply) {
            return fail(&format!("setting the offer: {why}"));
        }
        let Some(wb) = wb.upgrade() else { return };
        // The microphone goes in here, before `create-answer` (spec 5.4): the audio transceiver's direction,
        // then the mic bin into `sink_<mline>`.
        let weak = wb.downgrade();
        let on_answer = gst::Promise::with_change_func(move |reply| {
            let answer = reply_ok(reply).and_then(|s| {
                s.and_then(|s| s.get::<gst_webrtc::WebRTCSessionDescription>("answer").ok())
                    .ok_or_else(|| "no answer in the reply".to_owned())
            });
            let answer = match answer {
                Ok(a) => a,
                Err(why) => return fail(&format!("creating the answer: {why}")),
            };
            let Some(wb) = weak.upgrade() else { return };
            let text = answer.sdp().to_string();
            debug!("WebRTC answer: {text}");
            (out.answer)(text);
            wb.emit_by_name::<()>("set-local-description", &[&answer, &None::<gst::Promise>]);
        });
        wb.emit_by_name::<()>("create-answer", &[&None::<gst::Structure>, &on_answer]);
    });
    webrtcbin.emit_by_name::<()>("set-remote-description", &[&offer, &on_remote_set]);
}

/// A `fakesink sync=false async=false` added to `parent`, linked to `pad` and started.
fn add_fakesink(parent: &gst::Bin, pad: &gst::Pad) -> Result<gst::Element> {
    let sink = gst::ElementFactory::make("fakesink").property("sync", false).property("async", false).build()?;
    parent.add(&sink)?;
    let started = (|| {
        let target = sink.static_pad("sink").ok_or_else(|| anyhow!("fakesink has no sink pad"))?;
        pad.link(&target).map_err(|e| anyhow!("{e:?}"))?;
        sink.sync_state_with_parent().map_err(|e| anyhow!("{e:?}"))
    })();
    if let Err(e) = started {
        let _ = sink.set_state(gst::State::Null);
        let _ = parent.remove(&sink);
        return Err(e);
    }
    Ok(sink)
}

/// The reply of a successful promise (none for some), or why it failed.
fn reply_ok(
    reply: Result<Option<&gst::StructureRef>, gst::PromiseError>,
) -> Result<Option<&gst::StructureRef>, String> {
    match reply {
        Ok(Some(s)) if s.has_field("error") => Err(format!("{:?}", s.value("error"))),
        Ok(s) => Ok(s),
        Err(e) => Err(format!("{e:?}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stun_url_gets_webrtcbin_form() {
        assert_eq!(stun_server("stun:stun.l.google.com:19302"), "stun://stun.l.google.com:19302");
        assert_eq!(stun_server("stun://host:3478"), "stun://host:3478");
    }

    #[test]
    fn signals_carry_the_bound_leg() {
        let got = Arc::new(std::sync::Mutex::new(Vec::new()));
        let g = got.clone();
        let out = WebRtcOut::signals(LegId::for_test(7), move |s| g.lock().unwrap().push(s));
        (out.answer)("v=0".into());
        (out.candidate)(0, "candidate:1".into());
        (out.done)();
        (out.failed)("x".into());
        let leg = LegId::for_test(7);
        assert_eq!(
            *got.lock().unwrap(),
            vec![
                WebRtcSignal::Answer(leg, "v=0".into()),
                WebRtcSignal::Candidate(leg, 0, "candidate:1".into()),
                WebRtcSignal::Done(leg),
                WebRtcSignal::Failed(leg, "x".into()),
            ]
        );
    }
}
