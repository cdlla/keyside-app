//! Real WebRTC media for the fake Janus: the clip's access units through GStreamer `webrtcbin`.
//!
//! `appsrc ! h264parse ! rtph264pay ! capsfilter ! webrtcbin`, plus, when the watch asked for sound, an Opus tone
//! (`audiotestsrc ! … ! opusenc ! rtpopuspay`). A client's microphone arrives on a `webrtcbin` src pad and is decoded
//! into a `fakesink` whose buffers are counted. No audio device is ever opened. The offer and the local ICE
//! candidates are reported as [`RtcEvent`]s; the Janus layer turns them into signalling frames.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Once};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::{Context, anyhow};
use gst::prelude::*;
use tokio::sync::mpsc::UnboundedSender;

use crate::janus::{MediaSource, RtcEvent};

/// Opus RTP caps as ustreamer's sdp.c offers them: payload 111, 48 kHz.
fn opus_rtp_caps() -> gst::Caps {
    gst::Caps::builder("application/x-rtp")
        .field("media", "audio")
        .field("encoding-name", "OPUS")
        .field("clock-rate", 48000i32)
        // RFC 7587: Opus is always `opus/48000/2` in SDP, as ustreamer writes it. Some GStreamer versions leave the
        // channel count out of `rtpopuspay`'s caps, so pin it here.
        .field("encoding-params", "2")
        .field("payload", 111i32)
        .build()
}

fn make(factory: &str) -> anyhow::Result<gst::Element> {
    gst::ElementFactory::make(factory).build().with_context(|| format!("GStreamer element `{factory}` is missing"))
}

/// Adds `audiotestsrc ! audioconvert ! audioresample ! audio/x-raw,rate=48000,channels=2 ! opusenc ! rtpopuspay
/// ! <opus caps>` to `pipeline` and returns its last element.
fn add_tone(pipeline: &gst::Pipeline) -> anyhow::Result<gst::Element> {
    let src = gst::ElementFactory::make("audiotestsrc")
        .property("is-live", true)
        .property_from_str("wave", "sine")
        .property("freq", 440f64)
        .build()
        .context("GStreamer element `audiotestsrc` is missing")?;
    let raw = gst::ElementFactory::make("capsfilter")
        .property("caps", gst::Caps::builder("audio/x-raw").field("rate", 48000i32).field("channels", 2i32).build())
        .build()?;
    let pay = gst::ElementFactory::make("rtpopuspay")
        .property("pt", 111u32)
        .build()
        .context("GStreamer element `rtpopuspay` is missing")?;
    let rtp_caps = gst::ElementFactory::make("capsfilter").property("caps", opus_rtp_caps()).build()?;
    let chain = [src, make("audioconvert")?, make("audioresample")?, raw, make("opusenc")?, pay, rtp_caps.clone()];
    pipeline.add_many(&chain)?;
    gst::Element::link_many(&chain)?;
    Ok(rtp_caps)
}

/// Adds `rtpopusdepay ! opusdec ! fakesink sync=false` to `pipeline`, counting the buffers that reach the sink in
/// `count`, and returns the depayloader.
fn add_mic_counter(pipeline: &gst::Pipeline, count: Arc<AtomicUsize>) -> anyhow::Result<gst::Element> {
    let sink = gst::ElementFactory::make("fakesink").property("sync", false).build()?;
    sink.static_pad("sink").ok_or_else(|| anyhow!("fakesink has no sink pad"))?.add_probe(
        gst::PadProbeType::BUFFER,
        move |_, _| {
            count.fetch_add(1, Ordering::SeqCst);
            gst::PadProbeReturn::Ok
        },
    );
    let chain = [make("rtpopusdepay")?, make("opusdec")?, sink];
    pipeline.add_many(&chain)?;
    let started = gst::Element::link_many(&chain)
        .map_err(anyhow::Error::from)
        .and_then(|()| chain.iter().try_for_each(|e| e.sync_state_with_parent().map_err(anyhow::Error::from)));
    if let Err(e) = started {
        for el in &chain {
            let _ = el.set_state(gst::State::Null);
        }
        let _ = pipeline.remove_many(&chain);
        return Err(e);
    }
    Ok(chain[0].clone())
}

/// Whether a `webrtcbin` src pad carries Opus.
fn is_opus(pad: &gst::Pad) -> bool {
    let caps = pad.current_caps().unwrap_or_else(|| pad.query_caps(None));
    caps.structure(0)
        .and_then(|s| s.get::<String>("encoding-name").ok())
        .is_some_and(|n| n.eq_ignore_ascii_case("OPUS"))
}

fn init() -> anyhow::Result<()> {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let _ = gst::init();
    });
    gst::assert_initialized();
    Ok(())
}

/// `profile-level-id` of the clip's first SPS (NAL type 7: profile, constraint flags, level), as the payloader
/// requires the offer to match the stream. Constrained baseline for the bundled clips.
fn profile_level_id(aus: &[crate::annexb::AccessUnit]) -> String {
    let data = aus.first().map(|a| &a.data[..]).unwrap_or_default();
    let sps = data.windows(4).position(|w| w[..3] == [0, 0, 1] && w[3] & 0x1f == 7).map(|i| i + 4);
    match sps.and_then(|i| data.get(i..i + 3)) {
        Some(b) => format!("{:02x}{:02x}{:02x}", b[0], b[1], b[2]),
        None => "42e01f".into(),
    }
}

/// One sending pipeline, owned by one Janus socket. Dropping it stops the media.
pub(crate) struct Sender {
    pipeline: gst::Pipeline,
    webrtcbin: gst::Element,
    restart: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    pusher: Option<JoinHandle<()>>,
}

impl Sender {
    /// Builds the pipeline, starts pushing the clip and asks `webrtcbin` for an offer. `(audio, mic)` is what the
    /// watch asked for, ANDed with the fake's options: `audio` adds the Opus tone (`sendrecv` with `mic`, else
    /// `sendonly`); `mic` alone adds a `recvonly` Opus transceiver. The video m-line comes first.
    pub(crate) fn start(
        media: &MediaSource,
        (audio, mic): (bool, bool),
        events: UnboundedSender<RtcEvent>,
    ) -> anyhow::Result<Sender> {
        init()?;
        let appsrc = gst_app::AppSrc::builder()
            .is_live(true)
            .format(gst::Format::Time)
            .do_timestamp(true)
            .caps(
                &gst::Caps::builder("video/x-h264")
                    .field("stream-format", "byte-stream")
                    .field("alignment", "au")
                    .build(),
            )
            .build();
        let parse = make("h264parse")?;
        let pay = gst::ElementFactory::make("rtph264pay")
            .property("pt", 96u32)
            .property("config-interval", -1i32)
            .build()
            .context("GStreamer element `rtph264pay` is missing")?;
        let rtp_caps = gst::ElementFactory::make("capsfilter")
            .property(
                "caps",
                gst::Caps::builder("application/x-rtp")
                    .field("media", "video")
                    .field("encoding-name", "H264")
                    .field("clock-rate", 90000i32)
                    .field("payload", 96i32)
                    .field("packetization-mode", "1")
                    .field("profile-level-id", profile_level_id(&media.aus))
                    .build(),
            )
            .build()?;
        let webrtcbin = gst::ElementFactory::make("webrtcbin")
            .property_from_str("bundle-policy", "max-bundle")
            .build()
            .context("GStreamer element `webrtcbin` is missing (needs the WebRTC plugins and libnice)")?;
        let pipeline = gst::Pipeline::new();
        pipeline.add_many([appsrc.upcast_ref(), &parse, &pay, &rtp_caps, &webrtcbin])?;
        gst::Element::link_many([appsrc.upcast_ref(), &parse, &pay, &rtp_caps])?;
        let sink = webrtcbin.request_pad_simple("sink_%u").ok_or_else(|| anyhow!("webrtcbin has no sink pad"))?;
        rtp_caps.static_pad("src").ok_or_else(|| anyhow!("no src pad"))?.link(&sink)?;
        if let Some(t) = sink.property::<Option<gst_webrtc::WebRTCRTPTransceiver>>("transceiver") {
            t.set_property("direction", gst_webrtc::WebRTCRTPTransceiverDirection::Sendonly);
        }

        use gst_webrtc::WebRTCRTPTransceiverDirection as Dir;
        if audio {
            let tone = add_tone(&pipeline)?;
            let sink =
                webrtcbin.request_pad_simple("sink_%u").ok_or_else(|| anyhow!("webrtcbin has no audio sink pad"))?;
            tone.static_pad("src").ok_or_else(|| anyhow!("no src pad"))?.link(&sink)?;
            let t = sink
                .property::<Option<gst_webrtc::WebRTCRTPTransceiver>>("transceiver")
                .ok_or_else(|| anyhow!("the audio sink pad has no transceiver"))?;
            t.set_property("direction", if mic { Dir::Sendrecv } else { Dir::Sendonly });
        } else if mic {
            // `encoding-params` makes the rtpmap `OPUS/48000/2`, as in ustreamer's offer and the canned one.
            let mut caps = opus_rtp_caps();
            if let Some(s) = caps.make_mut().structure_mut(0) {
                s.set("encoding-params", "2");
            }
            webrtcbin.emit_by_name::<gst_webrtc::WebRTCRTPTransceiver>("add-transceiver", &[&Dir::Recvonly, &caps]);
        }
        if mic {
            let (weak, count) = (pipeline.downgrade(), media.mic_buffers.clone());
            let taken = AtomicBool::new(false);
            webrtcbin.connect_pad_added(move |_, pad| {
                let Some(pipeline) = weak.upgrade() else { return };
                if pad.direction() != gst::PadDirection::Src || pad.is_linked() || !is_opus(pad) {
                    return;
                }
                // One decode chain per sender: a second Opus pad is left alone.
                if taken.swap(true, Ordering::SeqCst) {
                    return;
                }
                // A late pad on a stopping pipeline, or a missing decoder: the mic just goes uncounted.
                if let Ok(depay) = add_mic_counter(&pipeline, count.clone())
                    && let Some(sink) = depay.static_pad("sink")
                {
                    let _ = pad.link(&sink);
                }
            });
        }

        let tx = events.clone();
        webrtcbin.connect("on-ice-candidate", false, move |args| {
            let mline = args[1].get::<u32>().ok()?;
            let candidate = args[2].get::<String>().ok()?;
            let _ = tx.send(RtcEvent::Candidate { mline, candidate });
            None
        });
        let tx = events.clone();
        webrtcbin.connect_notify(Some("ice-gathering-state"), move |e, _| {
            if e.property::<gst_webrtc::WebRTCICEGatheringState>("ice-gathering-state")
                == gst_webrtc::WebRTCICEGatheringState::Complete
            {
                let _ = tx.send(RtcEvent::Completed);
            }
        });
        let (tx, up) = (events.clone(), Arc::new(AtomicBool::new(false)));
        webrtcbin.connect_notify(Some("ice-connection-state"), move |e, _| {
            use gst_webrtc::WebRTCICEConnectionState as S;
            let state = e.property::<S>("ice-connection-state");
            if matches!(state, S::Connected | S::Completed) && !up.swap(true, Ordering::SeqCst) {
                let _ = tx.send(RtcEvent::Up);
            }
        });

        pipeline.set_state(gst::State::Playing).context("starting the sender pipeline")?;

        let wb = webrtcbin.clone();
        let tx = events.clone();
        let promise = gst::Promise::with_change_func(move |reply| {
            let offer = reply.ok().flatten().and_then(|s| s.get::<gst_webrtc::WebRTCSessionDescription>("offer").ok());
            let Some(offer) = offer else {
                let _ = tx.send(RtcEvent::Failed("webrtcbin could not create an offer".into()));
                return;
            };
            // The offer goes first: gathering starts on another thread as soon as the description is set, and no
            // candidate may reach the client before the offer.
            let _ = tx.send(RtcEvent::Offer(offer.sdp().to_string()));
            wb.emit_by_name::<()>("set-local-description", &[&offer, &None::<gst::Promise>]);
        });
        webrtcbin.emit_by_name::<()>("create-offer", &[&None::<gst::Structure>, &promise]);

        let (restart, stop) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
        let pusher = {
            let (aus, fps, paused) = (media.aus.clone(), media.fps.max(1), media.paused.clone());
            let (restart, stop) = (restart.clone(), stop.clone());
            std::thread::spawn(move || {
                let period = Duration::from_millis(1000 / u64::from(fps));
                let (mut next, mut due) = (0usize, Instant::now());
                while !stop.load(Ordering::SeqCst) {
                    due += period;
                    std::thread::sleep(due.saturating_duration_since(Instant::now()));
                    if paused.load(Ordering::SeqCst) || aus.is_empty() {
                        due = Instant::now();
                        continue;
                    }
                    if restart.swap(false, Ordering::SeqCst) {
                        next = 0;
                    }
                    let au = &aus[next];
                    next = (next + 1) % aus.len();
                    let mut buf = gst::Buffer::from_slice(au.data.clone());
                    if !au.key {
                        buf.get_mut().expect("fresh buffer").set_flags(gst::BufferFlags::DELTA_UNIT);
                    }
                    if appsrc.push_buffer(buf).is_err() {
                        break;
                    }
                }
            })
        };
        Ok(Sender { pipeline, webrtcbin, restart, stop, pusher: Some(pusher) })
    }

    /// Applies the client's answer.
    pub(crate) fn set_answer(&self, sdp: &str) -> anyhow::Result<()> {
        let sdp = gst_sdp::SDPMessage::parse_buffer(sdp.as_bytes()).map_err(|_| anyhow!("unparsable answer SDP"))?;
        let answer = gst_webrtc::WebRTCSessionDescription::new(gst_webrtc::WebRTCSDPType::Answer, sdp);
        self.webrtcbin.emit_by_name::<()>("set-remote-description", &[&answer, &None::<gst::Promise>]);
        Ok(())
    }

    /// Applies a candidate trickled by the client.
    pub(crate) fn add_candidate(&self, mline: u32, candidate: &str) {
        self.webrtcbin.emit_by_name::<()>("add-ice-candidate", &[&mline, &candidate]);
    }

    /// Restarts the clip from access unit 0, a keyframe.
    pub(crate) fn request_key(&self) {
        self.restart.store(true, Ordering::SeqCst);
    }
}

impl Drop for Sender {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.pusher.take() {
            let _ = t.join();
        }
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::skip::{Need, skip};

    /// UDP-free: the tone branch's RTP, fed straight into the mic branch, is decoded and counted.
    #[test]
    fn mic_counter_counts_the_tone() {
        init().unwrap();
        let elements =
            ["audiotestsrc", "audioconvert", "audioresample", "opusenc", "rtpopuspay", "rtpopusdepay", "opusdec"];
        for f in elements {
            if gst::ElementFactory::find(f).is_none() {
                skip("mic_counter_counts_the_tone", Need::GstElements, &format!("GStreamer element `{f}` is missing"));
                return;
            }
        }
        let pipeline = gst::Pipeline::new();
        let count = Arc::new(AtomicUsize::new(0));
        let tone = add_tone(&pipeline).unwrap();
        let depay = add_mic_counter(&pipeline, count.clone()).unwrap();
        tone.link(&depay).unwrap();
        pipeline.set_state(gst::State::Playing).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while count.load(Ordering::SeqCst) < 10 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        pipeline.set_state(gst::State::Null).unwrap();
        assert!(count.load(Ordering::SeqCst) >= 10, "only {} buffers", count.load(Ordering::SeqCst));
    }
}
