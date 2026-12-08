//! Real WebRTC media for the fake Janus: the clip's access units through GStreamer `webrtcbin`.
//!
//! `appsrc ! h264parse ! rtph264pay ! capsfilter ! webrtcbin`. The offer and the local ICE candidates are
//! reported as [`RtcEvent`]s; the Janus layer turns them into signalling frames.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Once};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::{Context, anyhow};
use gst::prelude::*;
use tokio::sync::mpsc::UnboundedSender;

use crate::janus::{MediaSource, RtcEvent};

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
    /// Builds the pipeline, starts pushing the clip and asks `webrtcbin` for an offer.
    pub(crate) fn start(media: &MediaSource, events: UnboundedSender<RtcEvent>) -> anyhow::Result<Sender> {
        init()?;
        let make = |factory: &str| {
            gst::ElementFactory::make(factory)
                .build()
                .with_context(|| format!("GStreamer element `{factory}` is missing"))
        };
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
