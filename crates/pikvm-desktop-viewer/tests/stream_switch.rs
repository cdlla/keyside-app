//! A running, prerolled Direct leg is switched to WebRTC with `set_stream`, on the same pipeline and sink.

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
fn direct_switches_to_webrtc_on_a_running_pipeline() {
    init().unwrap();
    let local = local_support();
    if !local.webrtc {
        skip(
            "direct_switches_to_webrtc_on_a_running_pipeline",
            Need::GstElements,
            "GStreamer WebRTC plugins (webrtcbin, libnice, rtph264depay) are missing",
        );
        return;
    }
    if fake_kvmd::netcheck::skip_without_self_udp("direct_switches_to_webrtc_on_a_running_pipeline") {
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
        stream: StreamMode::Direct,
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

    let deadline = Instant::now() + Duration::from_secs(30);
    let mut direct_active = false;
    let mut webrtc_active = false;
    let mut switched = false;
    // Frames decoded when the switch was requested.
    let mut before = 0;
    loop {
        let seen = frames.load(Ordering::SeqCst);
        if switched && webrtc_active && seen >= before + 10 {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "after 30 s: {seen} frames ({before} before the switch); Direct active: {direct_active}, WebRTC active: {webrtc_active}"
        );
        if direct_active && !switched && seen >= 10 {
            before = seen;
            switched = true;
            handle.set_stream(StreamMode::WebRtc);
        }
        match rx.recv_timeout(Duration::from_millis(50)) {
            Ok(Msg::Session(mut ev)) => {
                if let SessionEvent::StreamFailed { kind, reason, .. } = &ev {
                    panic!("{kind:?} failed: {reason}");
                }
                direct_active |= ev == SessionEvent::StreamActive(StreamKind::Direct);
                webrtc_active |= ev == SessionEvent::StreamActive(StreamKind::WebRtc);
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
