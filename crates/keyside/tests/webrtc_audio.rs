//! End to end: the fake's WebRTC sender with its Opus tone, played by the viewer's WebRTC branch into a
//! `fakesink`, and the viewer's microphone (a live `audiotestsrc`) counted by the fake: `VideoPipeline::new_with_sink`
//! never opens a real sound device or microphone.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use fake_kvmd::janus::JanusOptions;
use fake_kvmd::skip::{Need, skip};
use fake_kvmd::{FakeKvmd, FakeOptions};
use gst::prelude::*;
use keyside::audio::audio_support;
use keyside::video::{VideoPipeline, init, local_support};
use keyside::webrtc::{WebRtcSignal, on_session_event};
use kvmd_client::auth::{Credentials, Password};
use kvmd_client::session::{SessionConfig, SessionEvent, SessionHandle, spawn_session};
use kvmd_client::stream::StreamMode;
use kvmd_client::timing::Timing;
use kvmd_client::tls::{Endpoint, Fingerprint};

enum Msg {
    Session(SessionEvent),
    Signal(WebRtcSignal),
}

/// Whether the host can run these tests; prints the skip line otherwise.
fn can_run(test: &str) -> bool {
    init().unwrap();
    if !(local_support().webrtc && audio_support()) {
        skip(test, Need::GstElements, "GStreamer WebRTC or Opus plugins are missing");
        return false;
    }
    !fake_kvmd::netcheck::skip_without_self_udp(test)
}

/// A WebRTC session with sound against a fake with an Opus track, decoded into an appsink that counts frames.
struct Rig {
    rt: tokio::runtime::Runtime,
    fake: FakeKvmd,
    p: VideoPipeline,
    handle: SessionHandle,
    tx: mpsc::Sender<Msg>,
    rx: mpsc::Receiver<Msg>,
    frames: Arc<AtomicUsize>,
    /// `StreamStarting` events seen so far.
    starts: usize,
    /// `WebRtcOffer` events seen so far.
    offers: usize,
    /// The last field, so it outlives a hung teardown of the others.
    _watchdog: Watchdog,
}

/// Ends the test process when the test that holds it takes over two minutes. A GStreamer teardown that hangs can't be
/// unwound: a failing test's own cleanup would hang too, and with it the whole run.
struct Watchdog(#[allow(dead_code)] mpsc::Sender<()>);

impl Watchdog {
    fn start() -> Watchdog {
        let test = std::thread::current().name().unwrap_or("a test").to_owned();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            if rx.recv_timeout(Duration::from_secs(120)) == Err(mpsc::RecvTimeoutError::Timeout) {
                eprintln!("{test} hung");
                std::process::abort();
            }
        });
        Watchdog(tx)
    }
}

impl Rig {
    fn start() -> Rig {
        Rig::start_with(JanusOptions { audio: true, ..Default::default() })
    }

    /// Against a fake whose Janus has `janus`.
    fn start_with(janus: JanusOptions) -> Rig {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let fake =
            rt.block_on(FakeKvmd::start(FakeOptions { webrtc_media: true, janus, ..Default::default() })).unwrap();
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
            local: local_support(),
            audio: true,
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
        Rig { rt, fake, p, handle, tx, rx, frames, starts: 0, offers: 0, _watchdog: Watchdog::start() }
    }

    /// Routes signalling as the viewer's main loop does (copied from `tests/webrtc_decode.rs`) until `done`
    /// holds; fails after `within`.
    fn run_until(&mut self, within: Duration, what: &str, mut done: impl FnMut(&Rig) -> bool) {
        let deadline = Instant::now() + within;
        while !done(self) {
            assert!(Instant::now() < deadline, "after {within:?}: {what}; {} frames", self.frames());
            match self.rx.recv_timeout(Duration::from_millis(100)) {
                Ok(Msg::Session(mut ev)) => {
                    if let SessionEvent::StreamFailed { kind, reason, .. } = &ev {
                        panic!("{kind:?} failed: {reason}");
                    }
                    if matches!(ev, SessionEvent::StreamStarting { .. }) {
                        self.starts += 1;
                    }
                    // Keep the test offline: loopback ICE doesn't need the fake's public STUN server.
                    if let SessionEvent::WebRtcOffer { stun, .. } = &mut ev {
                        *stun = None;
                        self.offers += 1;
                    }
                    let signals = self.tx.clone();
                    on_session_event(&self.p, &ev, move |s| {
                        let _ = signals.send(Msg::Signal(s));
                    });
                }
                Ok(Msg::Signal(s)) => s.apply(&self.handle),
                Err(_) => {}
            }
        }
    }

    fn frames(&self) -> usize {
        self.frames.load(Ordering::SeqCst)
    }

    /// Waits for the sound bin and counts the buffers reaching its sink.
    fn count_sound(&mut self) -> (gst::Element, Arc<AtomicUsize>) {
        self.run_until(Duration::from_secs(10), "no sound bin", |r| r.p.audio_sink_for_tests().is_some());
        let sink = self.p.audio_sink_for_tests().unwrap();
        let buffers = Arc::new(AtomicUsize::new(0));
        let count = buffers.clone();
        sink.static_pad("sink").unwrap().add_probe(gst::PadProbeType::BUFFER, move |_, _| {
            count.fetch_add(1, Ordering::SeqCst);
            gst::PadProbeReturn::Ok
        });
        (sink, buffers)
    }

    fn stop(self) {
        self.rt.block_on(self.handle.shutdown());
        self.p.stop();
    }
}

#[test]
fn webrtc_sound_decodes_to_stereo_48k() {
    if !can_run("webrtc_sound_decodes_to_stereo_48k") {
        return;
    }
    let mut rig = Rig::start();
    let (sink, buffers) = rig.count_sound();
    rig.run_until(Duration::from_secs(10), "fewer than 10 sound buffers", |_| buffers.load(Ordering::SeqCst) >= 10);
    let caps = sink.static_pad("sink").unwrap().current_caps().expect("negotiated sound caps");
    let s = caps.structure(0).unwrap();
    assert_eq!(s.get::<i32>("rate").unwrap(), 48000, "{caps}");
    assert_eq!(s.get::<i32>("channels").unwrap(), 2, "{caps}");
    rig.stop();
}

#[test]
fn muting_keeps_the_stream() {
    if !can_run("muting_keeps_the_stream") {
        return;
    }
    let mut rig = Rig::start();
    let (sink, buffers) = rig.count_sound();
    rig.run_until(Duration::from_secs(10), "fewer than 10 sound buffers", |_| buffers.load(Ordering::SeqCst) >= 10);
    let starts = rig.starts;
    rig.p.set_muted(true);
    let bin = sink.parent().and_downcast::<gst::Bin>().expect("the sound bin");
    assert!(bin.by_name("vol").expect("the volume element").property::<bool>("mute"));
    let frames = rig.frames();
    rig.run_until(Duration::from_secs(5), "video stopped after muting", |r| r.frames() >= frames + 5);
    assert_eq!(rig.starts, starts, "muting restarted the stream");
    rig.stop();
}

#[test]
fn webrtc_mic_reaches_the_fake() {
    if !can_run("webrtc_mic_reaches_the_fake") {
        return;
    }
    let mut rig = Rig::start_with(JanusOptions { audio: true, mic: true, ..Default::default() });
    rig.run_until(Duration::from_secs(10), "no offer", |r| r.offers >= 1);
    // Turning the mic on restarts the leg; its offer is answered with the microphone.
    rig.handle.set_mic(true);
    rig.run_until(Duration::from_secs(10), "fewer than 10 mic buffers at the fake", |r| r.fake.mic_buffers() >= 10);
    assert!(rig.offers >= 2, "the mic came with a new leg");
    rig.stop();
}

/// The microphone feeds `webrtcbin`, so a leg that ends while it sends must stop it first; otherwise each could wait
/// for the other for good.
#[test]
fn a_leg_whose_mic_sends_always_ends() {
    if !can_run("a_leg_whose_mic_sends_always_ends") {
        return;
    }
    let mut rig = Rig::start_with(JanusOptions { audio: true, mic: true, ..Default::default() });
    rig.run_until(Duration::from_secs(10), "no offer", |r| r.offers >= 1);
    for round in 1..=12 {
        let heard = rig.fake.mic_buffers();
        rig.handle.set_mic(true);
        rig.run_until(Duration::from_secs(10), &format!("round {round}: no mic"), |r| {
            r.fake.mic_buffers() >= heard + 5
        });
        // Turning the mic off ends the leg that sends it and starts another.
        let offers = rig.offers;
        rig.handle.set_mic(false);
        rig.run_until(Duration::from_secs(10), &format!("round {round}: the leg hung"), |r| r.offers > offers);
    }
    rig.stop();
}

/// As when the viewer's window closes: the whole pipeline stops while the microphone sends.
#[test]
fn stopping_while_the_mic_sends_never_hangs() {
    if !can_run("stopping_while_the_mic_sends_never_hangs") {
        return;
    }
    for _ in 0..6 {
        let mut rig = Rig::start_with(JanusOptions { audio: true, mic: true, ..Default::default() });
        rig.run_until(Duration::from_secs(10), "no offer", |r| r.offers >= 1);
        rig.handle.set_mic(true);
        rig.run_until(Duration::from_secs(10), "no mic", |r| r.fake.mic_buffers() >= 10);
        rig.p.stop();
        rig.stop();
    }
}
