//! End to end: a `kvmd-client` session in WebRTC mode against the fake's real WebRTC sender, decoded by the
//! viewer's WebRTC branch into a headless sink.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use fake_kvmd::skip::{Need, skip};
use fake_kvmd::{FakeKvmd, FakeOptions};
use gst::prelude::*;
use kvmd_client::auth::{Credentials, Password};
use kvmd_client::session::{SessionConfig, SessionEvent, spawn_session};
use kvmd_client::stream::{StreamKind, StreamMode};
use kvmd_client::timing::Timing;
use kvmd_client::tls::{Endpoint, Fingerprint};
use pikvm_desktop_viewer::video::{VideoPipeline, init, local_support};
use pikvm_desktop_viewer::webrtc::{WebRtcSignal, on_session_event};

enum Msg {
    Session(SessionEvent),
    Signal(WebRtcSignal),
}

#[test]
fn webrtc_leg_decodes_into_the_sink() {
    init().unwrap();
    let local = local_support();
    if !local.webrtc {
        skip(
            "webrtc_leg_decodes_into_the_sink",
            Need::GstElements,
            "GStreamer WebRTC plugins (webrtcbin, libnice, rtph264depay) are missing",
        );
        return;
    }
    if fake_kvmd::netcheck::skip_without_self_udp("webrtc_leg_decodes_into_the_sink") {
        return;
    }
    let rt = tokio::runtime::Runtime::new().unwrap();
    let fake = rt.block_on(FakeKvmd::start(FakeOptions { webrtc_media: true, ..Default::default() })).unwrap();

    let sink = gst_app::AppSink::builder().caps(&gst::Caps::builder("video/x-raw").build()).sync(false).build();
    let frames = Arc::new(AtomicUsize::new(0));
    let count = frames.clone();
    sink.set_callbacks(
        gst_app::AppSinkCallbacks::builder()
            .new_sample(move |s| {
                s.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                count.fetch_add(1, Ordering::SeqCst);
                Ok(gst::FlowSuccess::Ok)
            })
            .build(),
    );
    let p = VideoPipeline::new_with_sink(None, sink.upcast()).unwrap();
    p.play().unwrap();

    let (tx, rx) = mpsc::channel::<Msg>();
    let cfg = SessionConfig {
        endpoint: Endpoint::new("127.0.0.1", fake.addr().port()),
        pin: Fingerprint(fake.fingerprint()),
        credentials: Credentials { user: "admin".into(), password: Password::new("admin".into()), totp: None },
        timing: Timing::default(),
        stream: StreamMode::WebRtc,
        local,
        audio: false,
    };
    let events = tx.clone();
    let handle = spawn_session(
        rt.handle(),
        cfg,
        Box::new(p.frame_pusher()),
        Box::new(move |ev| {
            let _ = events.send(Msg::Session(ev));
        }),
    );
    p.set_frame_reporter(handle.frame_reporter());

    // The same routing the viewer's main loop does: session events into the pipeline, the pipeline's WebRTC
    // signalling back into the session.
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut active = false;
    while !(active && frames.load(Ordering::SeqCst) >= 10) {
        assert!(
            Instant::now() < deadline,
            "after 15 s: {} decoded frames, StreamActive(WebRtc) seen: {active}",
            frames.load(Ordering::SeqCst)
        );
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(Msg::Session(mut ev)) => {
                if let SessionEvent::StreamFailed { kind, reason, .. } = &ev {
                    panic!("{kind:?} failed: {reason}");
                }
                active |= ev == SessionEvent::StreamActive(StreamKind::WebRtc);
                // Keep the test offline: the fake advertises a public STUN server, which loopback ICE doesn't need.
                if let SessionEvent::WebRtcOffer { stun, .. } = &mut ev {
                    *stun = None;
                }
                let signals = tx.clone();
                on_session_event(&p, &ev, move |s| {
                    let _ = signals.send(Msg::Signal(s));
                });
            }
            Ok(Msg::Signal(s)) => s.apply(&handle),
            Err(_) => {}
        }
    }
    rt.block_on(handle.shutdown());
    p.stop();
}
