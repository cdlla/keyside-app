//! The WebRTC branch's front end (`webrtcbin`, bundle-policy max-bundle, feeding `rtph264depay ! h264parse !
//! queue ! <decoder>`) and the signalling glue between it and the session.
//!
//! `webrtcbin` signals fire on GStreamer threads; their handlers only call the [`WebRtcOut`] closures.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use anyhow::{Result, anyhow};
use gst::prelude::*;
use kvmd_client::session::{LegId, SessionEvent, SessionHandle};
use tracing::{debug, warn};

use crate::audio::{self, AudioIo, PipelineFault};
use crate::backlog;
use crate::sdp_audio::{OfferAudio, offer_audio};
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
        SessionEvent::WebRtcOffer { leg, sdp, stun, sent, .. } => {
            debug!("WebRTC offer: {sdp}");
            pipeline.webrtc_offer(*leg, sdp, stun.as_deref(), sent.mic, WebRtcOut::signals(*leg, send));
        }
        SessionEvent::WebRtcCandidate { leg, mline, candidate } => {
            pipeline.webrtc_remote_candidate(*leg, *mline, candidate);
        }
        _ => {}
    }
}

/// The offer's audio m-line to send the microphone on: only when the user asked for the mic (`want_mic`) and
/// the device takes audio there (`recvonly` or `sendrecv`).
pub(crate) fn mic_plan(want_mic: bool, sdp: &str) -> Option<OfferAudio> {
    if !want_mic {
        return None;
    }
    offer_audio(sdp).filter(|a| a.direction.device_receives())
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
    /// Elements added to the pipeline for `webrtcbin`'s pads (the playback bin, fallback fakesinks, the
    /// microphone bin), removed with the branch. Its lock also orders adding them against [`Peer::take_extra`].
    extra: Mutex<Vec<gst::Element>>,
}

/// The branch's elements, source first: `webrtcbin`, then `rtph264depay ! h264parse ! queue ! decoder` linked
/// together. `webrtcbin`'s pads are handled as they appear (see [`Peer::on_pad`]): H.264 goes to the
/// depayloader, Opus to a playback bin, anything else to a fakesink. `ask` asks the device for a keyframe.
pub(crate) fn build(
    decoder: &str,
    audio: BranchAudio,
    ask: impl Fn() + Send + Sync + 'static,
) -> Result<(Arc<Peer>, Vec<gst::Element>)> {
    let missing = |_| anyhow!("needs GStreamer WebRTC plugins (libnice)");
    let webrtcbin = gst::ElementFactory::make("webrtcbin")
        .property_from_str("bundle-policy", "max-bundle")
        .build()
        .map_err(missing)?;
    let depay = gst::ElementFactory::make("rtph264depay").build().map_err(missing)?;
    let parse = gst::ElementFactory::make("h264parse").build()?;
    let queue = backlog::recent_h264(ask)?;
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
    Ok((peer, vec![webrtcbin, depay, parse, queue, decoder]))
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

    /// Answers `sdp`, sending the microphone when `mic` (the user asked for it) and the offer takes it; only
    /// the first offer is answered (a branch serves one leg).
    pub(crate) fn offer(self: &Arc<Self>, sdp: &str, stun: Option<&str>, mic: bool, out: WebRtcOut) {
        if self.answered.swap(true, Ordering::SeqCst) {
            debug!("ignoring a second WebRTC offer on one branch");
            return;
        }
        let mic = mic_plan(mic, sdp).map(|a| (a, Arc::downgrade(self)));
        answer(&self.webrtcbin, sdp, stun, mic, out, self.stopping.clone());
    }

    /// Adds the microphone bin on the offer's audio m-line `a` (after the offer is set, before the answer is
    /// created). On failure nothing stays added, a microphone fault is reported, and the answer goes without it.
    fn add_mic(&self, a: OfferAudio) {
        // Held while adding, as in `on_pad`: nothing is added once the branch stops.
        let mut extra = self.extra.lock().unwrap_or_else(PoisonError::into_inner);
        if self.stopping.load(Ordering::SeqCst) {
            return debug!("not adding the microphone: the branch is stopping");
        }
        let Some(parent) = self.webrtcbin.parent().and_then(|p| p.downcast::<gst::Bin>().ok()) else {
            return debug!("not adding the microphone: the branch is out of the pipeline");
        };
        match self.link_mic(&parent, a) {
            Ok(bin) => extra.push(bin.upcast()),
            Err(e) => {
                warn!("can't send the microphone: {e:#}");
                (self.audio.faults)(PipelineFault::Mic(format!("{e:#}")));
            }
        }
    }

    /// Adds the microphone bin to `parent`, links it to a `sink_<mline>` pad for the offer's audio m-line `a.mline`
    /// whose transceiver sends (see [`mic_sink`]) and starts it. On failure the bin, the pad and the direction are
    /// undone.
    fn link_mic(&self, parent: &gst::Bin, a: OfferAudio) -> Result<gst::Bin> {
        use gst_webrtc::WebRTCRTPTransceiverDirection as Dir;
        let wb = &self.webrtcbin;
        let bin = audio::mic_bin(&self.audio.io, a.pt)?;
        parent.add(&bin)?;
        let mut added: Option<MicSink> = None;
        let started = (|| {
            let send = if a.direction.device_sends() { Dir::Sendrecv } else { Dir::Sendonly };
            let sink = added.insert(mic_sink(wb, a.mline, send)?);
            let src = bin.static_pad("src").ok_or_else(|| anyhow!("the microphone bin has no src pad"))?;
            src.link(&sink.pad).map_err(|e| anyhow!("linking the microphone: {e:?}"))?;
            bin.sync_state_with_parent().map_err(|_| anyhow!("couldn't start the microphone"))
        })();
        if let Err(e) = started {
            let _ = bin.set_state(gst::State::Null);
            let _ = parent.remove(&bin);
            if let Some(sink) = added {
                wb.release_request_pad(&sink.pad);
                sink.transceiver.set_property("direction", sink.before);
            }
            return Err(e);
        }
        Ok(bin)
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

/// A `webrtcbin` sink pad for an offered m-line, its transceiver, and the direction to put back on that
/// transceiver if the pad is given up.
struct MicSink {
    pad: gst::Pad,
    transceiver: gst_webrtc::WebRTCRTPTransceiver,
    before: gst_webrtc::WebRTCRTPTransceiverDirection,
}

/// Requests `sink_<mline>` on `webrtcbin`, after the remote offer is set and before the answer is created, with the
/// m-line's transceiver set to `send` (spec 5.4). Works on both `webrtcbin` behaviours:
///
/// - Newer GStreamer (1.28 does) associates a `recvonly` transceiver with every offered m-line when the remote
///   offer is set (RFC 9429 5.10), and refuses a sink pad for a `recvonly` m-line: the direction goes first, then
///   the pad.
/// - GStreamer 1.24 creates no transceiver until `create-answer`: the pad goes first and brings a new transceiver
///   locked to `mline`, which `create-answer` then picks for the m-line by its caps; its direction (`sendrecv` by
///   default) is set through the pad's `transceiver`. Given up, it goes back to `recvonly`, the direction
///   `create-answer` would have given a transceiver of its own.
fn mic_sink(webrtcbin: &gst::Element, mline: u32, send: gst_webrtc::WebRTCRTPTransceiverDirection) -> Result<MicSink> {
    use gst_webrtc::WebRTCRTPTransceiverDirection as Dir;
    let name = format!("sink_{mline}");
    let existing = (0..)
        .map_while(|i: i32| {
            webrtcbin.emit_by_name::<Option<gst_webrtc::WebRTCRTPTransceiver>>("get-transceiver", &[&i])
        })
        .find(|t| t.mlineindex() == mline);
    if let Some(transceiver) = existing {
        let before = transceiver.property::<Dir>("direction");
        transceiver.set_property("direction", send);
        return match webrtcbin.request_pad_simple(&name) {
            Some(pad) => Ok(MicSink { pad, transceiver, before }),
            None => {
                transceiver.set_property("direction", before);
                Err(anyhow!("webrtcbin refused pad {name}"))
            }
        };
    }
    let pad = webrtcbin.request_pad_simple(&name).ok_or_else(|| anyhow!("webrtcbin refused pad {name}"))?;
    let Some(transceiver) = pad.property::<Option<gst_webrtc::WebRTCRTPTransceiver>>("transceiver") else {
        webrtcbin.release_request_pad(&pad);
        return Err(anyhow!("pad {name} has no transceiver"));
    };
    transceiver.set_property("direction", send);
    Ok(MicSink { pad, transceiver, before: Dir::Recvonly })
}

/// Answers `sdp` on `webrtcbin`: sets the remote offer, adds the microphone on the offer's audio m-line when
/// `mic` says so (through its peer), creates and sets the answer (handed to `out.answer` before it is set, so
/// it precedes every local candidate), and forwards local candidates and failures.
fn answer(
    webrtcbin: &gst::Element,
    sdp: &str,
    stun: Option<&str>,
    mic: Option<(OfferAudio, std::sync::Weak<Peer>)>,
    out: WebRtcOut,
    stopping: Arc<AtomicBool>,
) {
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
        // Before `create-answer` (spec 5.4), so the answer's audio m-line sends.
        if let Some((a, peer)) = &mic
            && let Some(peer) = peer.upgrade()
        {
            peer.add_mic(*a);
        }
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
pub(crate) mod tests {
    use super::*;

    /// A ustreamer-shaped offer (sdp.c): H.264 video at m-line 0, then Opus audio with `audio_dir` if any.
    pub(crate) fn ustreamer_offer(audio_dir: Option<&str>) -> String {
        const ICE: &str = "a=ice-ufrag:abcd\r\na=ice-pwd:abcdefghijklmnopqrstuvwx\r\n\
            a=fingerprint:sha-256 00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF\r\n\
            a=setup:actpass\r\n";
        let bundle = if audio_dir.is_some() { "0 a" } else { "0" };
        let mut sdp = format!(
            "v=0\r\no=- 1 1 IN IP4 127.0.0.1\r\ns=PiKVM\r\nt=0 0\r\na=group:BUNDLE {bundle}\r\n\
             m=video 9 UDP/TLS/RTP/SAVPF 96\r\nc=IN IP4 0.0.0.0\r\na=mid:0\r\na=sendonly\r\na=rtcp-mux\r\n{ICE}\
             a=rtpmap:96 H264/90000\r\na=fmtp:96 profile-level-id=42E01F;packetization-mode=1\r\n"
        );
        if let Some(d) = audio_dir {
            sdp.push_str(&format!(
                "m=audio 9 UDP/TLS/RTP/SAVPF 111\r\nc=IN IP4 0.0.0.0\r\na=mid:a\r\na={d}\r\na=rtcp-mux\r\n{ICE}\
                 a=rtpmap:111 OPUS/48000/2\r\na=fmtp:111 sprop-stereo=1\r\n"
            ));
        }
        sdp
    }

    #[test]
    fn mic_plan_needs_both_gates() {
        assert_eq!(mic_plan(false, &ustreamer_offer(Some("sendrecv"))), None);
        assert_eq!(mic_plan(true, &ustreamer_offer(Some("sendonly"))), None);
        assert_eq!(mic_plan(true, &ustreamer_offer(Some("inactive"))), None);
        assert_eq!(mic_plan(true, &ustreamer_offer(Some("recvonly"))).map(|a| a.mline), Some(1));
        assert_eq!(mic_plan(true, &ustreamer_offer(Some("sendrecv"))).map(|a| (a.mline, a.pt)), Some((1, 111)));
        assert_eq!(mic_plan(true, &ustreamer_offer(None)), None);
    }

    /// A WebRTC branch in a playing pipeline, as the viewer builds it, with `io` for sound and the faults it
    /// reports; `None` (after the skip line) without the WebRTC/Opus plugins or an H.264 decoder.
    type Seen = Arc<Mutex<Vec<PipelineFault>>>;

    fn peer_with(test: &str, io: AudioIo) -> Option<(gst::Pipeline, Arc<Peer>, Seen)> {
        gst::init().unwrap();
        let has = |n: &str| gst::ElementFactory::find(n).is_some();
        let Some(decoder) =
            crate::video::pick_decoder(None, has).filter(|_| audio::audio_support() && has("webrtcbin"))
        else {
            fake_kvmd::skip::skip(test, fake_kvmd::skip::Need::GstElements, "WebRTC/Opus plugins or H.264 decoder");
            return None;
        };
        let faults = Arc::new(Mutex::new(Vec::new()));
        let seen = faults.clone();
        let audio = BranchAudio { io, muted: Arc::default(), faults: Arc::new(move |f| seen.lock().unwrap().push(f)) };
        let (peer, elements) = build(&decoder, audio, || ()).unwrap();
        let pipeline = gst::Pipeline::new();
        pipeline.add_many(&elements).unwrap();
        pipeline.set_state(gst::State::Playing).unwrap();
        Some((pipeline, peer, faults))
    }

    /// Drives `Peer::offer` with `offer` (no peer on the other side, no UDP traffic) and returns the answer.
    fn answer_of(peer: &Arc<Peer>, offer: &str, mic: bool) -> String {
        let (tx, rx) = std::sync::mpsc::channel();
        let out = WebRtcOut {
            answer: Box::new(move |sdp| {
                let _ = tx.send(sdp);
            }),
            candidate: Box::new(|_, _| {}),
            done: Box::new(|| {}),
            failed: Box::new(|why| panic!("WebRTC failed: {why}")),
        };
        peer.offer(offer, None, mic, out);
        rx.recv_timeout(std::time::Duration::from_secs(10)).expect("an answer")
    }

    /// The direction attribute of the answer's audio section.
    fn audio_direction(answer: &str) -> String {
        let section = answer.split("\r\nm=").find(|s| s.starts_with("audio ")).expect("an audio section");
        let found = section
            .lines()
            .filter_map(|l| l.strip_prefix("a="))
            .find(|a| ["sendrecv", "sendonly", "recvonly", "inactive"].contains(a));
        found.unwrap_or("sendrecv").to_owned()
    }

    #[test]
    fn answer_sends_the_mic_on_the_offers_audio_mline() {
        for (offer_dir, want) in [("sendrecv", "sendrecv"), ("recvonly", "sendonly")] {
            let Some((pipeline, peer, faults)) =
                peer_with("answer_sends_the_mic_on_the_offers_audio_mline", AudioIo::for_tests())
            else {
                return;
            };
            let answer = answer_of(&peer, &ustreamer_offer(Some(offer_dir)), true);
            assert_eq!(audio_direction(&answer), want, "offer {offer_dir}: {answer}");
            let mic = pipeline.by_name(audio::MIC_BIN).expect("the microphone bin is in the pipeline");
            assert!(mic.static_pad("src").unwrap().is_linked(), "linked to webrtcbin");
            assert!(faults.lock().unwrap().is_empty(), "{:?}", faults.lock().unwrap());
            pipeline.set_state(gst::State::Null).unwrap();
        }
    }

    #[test]
    fn answer_without_the_mic_only_receives() {
        let Some((pipeline, peer, _)) = peer_with("answer_without_the_mic_only_receives", AudioIo::for_tests()) else {
            return;
        };
        let answer = answer_of(&peer, &ustreamer_offer(Some("sendrecv")), false);
        assert_eq!(audio_direction(&answer), "recvonly", "{answer}");
        assert!(pipeline.by_name(audio::MIC_BIN).is_none());
        pipeline.set_state(gst::State::Null).unwrap();
    }

    #[test]
    fn mic_that_cant_start_is_removed_reported_and_left_out() {
        // `filesrc` without a location fails to start, as an unopenable microphone does. No device involved.
        let io = AudioIo { sink: "fakesink".into(), mic: "filesrc".into() };
        let Some((pipeline, peer, faults)) = peer_with("mic_that_cant_start_is_removed_reported_and_left_out", io)
        else {
            return;
        };
        let answer = answer_of(&peer, &ustreamer_offer(Some("sendrecv")), true);
        assert_eq!(audio_direction(&answer), "recvonly", "answered without the mic: {answer}");
        assert!(pipeline.by_name(audio::MIC_BIN).is_none(), "the failed microphone bin is removed");
        assert!(peer.take_extra().is_empty());
        let faults = faults.lock().unwrap();
        assert!(matches!(faults.as_slice(), [PipelineFault::Mic(_)]), "one microphone fault: {faults:?}");
        drop(faults);
        pipeline.set_state(gst::State::Null).unwrap();
    }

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
