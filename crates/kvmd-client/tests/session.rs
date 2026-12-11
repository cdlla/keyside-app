mod common;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::{ReportingSink, admin, ms, secs, wait_until};
use fake_kvmd::{FakeKvmd, FakeOptions, JanusOptions};
use kvmd_client::auth::{Credentials, Password};
use kvmd_client::hid::event::InputEvent;
use kvmd_client::janus::AvRequest;
use kvmd_client::session::{
    LegId, SessionConfig, SessionEvent, SessionHandle, SessionStatus, backoff_delay, spawn_session,
};
use kvmd_client::stream::{LocalSupport, StreamKind, StreamMode};
use kvmd_client::timing::Timing;
use kvmd_client::tls::{Endpoint, Fingerprint};
use tokio::runtime::Handle;

#[derive(Clone, Default)]
struct Recorder(Arc<Mutex<Vec<SessionEvent>>>);

impl Recorder {
    fn new() -> Self {
        Self::default()
    }

    fn callback(&self) -> Box<dyn Fn(SessionEvent) + Send + Sync> {
        let seen = self.0.clone();
        Box::new(move |e| seen.lock().unwrap().push(e))
    }

    fn first(&self) -> Option<SessionEvent> {
        self.0.lock().unwrap().first().cloned()
    }

    fn count(&self, pred: impl Fn(&SessionEvent) -> bool) -> usize {
        self.0.lock().unwrap().iter().filter(|e| pred(e)).count()
    }

    async fn wait_for(&self, pred: impl Fn(&SessionEvent) -> bool, timeout: Duration) {
        self.wait_for_count(pred, 1, timeout).await;
    }

    async fn wait_for_count(&self, pred: impl Fn(&SessionEvent) -> bool, n: usize, timeout: Duration) {
        let start = std::time::Instant::now();
        while self.count(&pred) < n {
            if start.elapsed() > timeout {
                panic!("expected {n} matching events within {timeout:?}; seen: {:#?}", self.0.lock().unwrap());
            }
            tokio::time::sleep(ms(10)).await;
        }
    }
}

fn cfg(ep: &Endpoint, pin: &Fingerprint, creds: Credentials) -> SessionConfig {
    SessionConfig {
        endpoint: ep.clone(),
        pin: *pin,
        credentials: creds,
        timing: common::fast(),
        stream: StreamMode::Auto,
        local: LocalSupport { webrtc: true, mjpeg: true },
        audio: false,
    }
}

/// Spawns a session whose sink reports frames like the viewer's pad probe does.
fn spawn(config: SessionConfig) -> (SessionHandle, Recorder, ReportingSink) {
    let rec = Recorder::new();
    let sink = ReportingSink::default();
    let (record, tag) = (rec.callback(), sink.clone());
    let on_event = Box::new(move |e: SessionEvent| {
        if let SessionEvent::StreamStarting { leg, .. } = e {
            tag.set_leg(leg);
        }
        record(e);
    });
    let h = spawn_session(&Handle::current(), config, sink.boxed(), on_event);
    sink.attach(&h);
    (h, rec, sink)
}

fn starting(kind: StreamKind) -> impl Fn(&SessionEvent) -> bool {
    move |e| matches!(e, SessionEvent::StreamStarting { kind: k, .. } if *k == kind)
}

/// Ids of the legs of `kind` started so far, in order.
fn legs(rec: &Recorder, kind: StreamKind) -> Vec<LegId> {
    let seen = rec.0.lock().unwrap();
    seen.iter()
        .filter_map(|e| match e {
            SessionEvent::StreamStarting { kind: k, leg, .. } if *k == kind => Some(*leg),
            _ => None,
        })
        .collect()
}

fn offer_for(leg: LegId) -> impl Fn(&SessionEvent) -> bool {
    move |e| matches!(e, SessionEvent::WebRtcOffer { leg: l, .. } if *l == leg)
}

fn active(kind: StreamKind) -> impl Fn(&SessionEvent) -> bool {
    move |e| *e == SessionEvent::StreamActive(kind)
}

fn any_active(e: &SessionEvent) -> bool {
    matches!(e, SessionEvent::StreamActive(_))
}

fn failed(e: &SessionEvent) -> bool {
    matches!(e, SessionEvent::StreamFailed { .. })
}

fn offer(e: &SessionEvent) -> bool {
    matches!(e, SessionEvent::WebRtcOffer { .. })
}

fn live(e: &SessionEvent) -> bool {
    *e == SessionEvent::Status(SessionStatus::Live)
}

/// A local port with nothing listening on it.
fn closed_port() -> std::net::SocketAddr {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    l.local_addr().unwrap()
}

#[test]
fn backoff_sequence() {
    let d: Vec<u64> = (1..=7).map(|a| backoff_delay(a, secs(1)).as_secs()).collect();
    assert_eq!(d, vec![1, 2, 4, 8, 15, 15, 15]);
}

#[tokio::test(flavor = "multi_thread")]
async fn goes_live() {
    let (_f, ep, pin) = common::start(Default::default()).await;
    let (h, rec, _sink) = spawn(cfg(&ep, &pin, admin()));
    rec.wait_for(live, secs(5)).await;
    assert_eq!(rec.first(), Some(SessionEvent::Status(SessionStatus::Connecting)));
    assert!(rec.count(|e| *e == SessionEvent::LoginSucceeded) == 1);
    assert!(rec.count(|e| matches!(e, SessionEvent::Hid(h) if h.mouse_absolute)) >= 1);
    h.shutdown().await;
    rec.wait_for(|e| *e == SessionEvent::Status(SessionStatus::Closed), secs(2)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn reconnects_after_drop_without_relogin() {
    let (f, ep, pin) = common::start(Default::default()).await;
    let (_h, rec, _sink) = spawn(cfg(&ep, &pin, admin()));
    rec.wait_for(live, secs(5)).await;
    f.drop_connections();
    rec.wait_for(|e| matches!(e, SessionEvent::Status(SessionStatus::Reconnecting { attempt: 1, .. })), secs(5)).await;
    rec.wait_for_count(live, 2, secs(5)).await;
    assert_eq!(f.login_attempts(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn relogs_in_when_token_revoked() {
    let (f, ep, pin) = common::start(Default::default()).await;
    let (_h, rec, _sink) = spawn(cfg(&ep, &pin, admin()));
    rec.wait_for(live, secs(5)).await;
    f.revoke_tokens();
    f.drop_connections();
    rec.wait_for_count(live, 2, secs(5)).await;
    assert_eq!(f.login_attempts(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn stops_on_login_refused() {
    let (f, ep, pin) = common::start(Default::default()).await;
    let creds = Credentials { password: Password::new("nope".into()), ..admin() };
    let (_h, rec, _sink) = spawn(cfg(&ep, &pin, creds));
    rec.wait_for(|e| *e == SessionEvent::Status(SessionStatus::LoginRefused), secs(5)).await;
    tokio::time::sleep(ms(300)).await;
    assert_eq!(f.login_attempts(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn stops_on_certificate_change() {
    let (f, ep, _pin) = common::start(Default::default()).await;
    let (_h, rec, _sink) = spawn(cfg(&ep, &Fingerprint([0; 32]), admin()));
    rec.wait_for(
        |e| {
            *e == SessionEvent::Status(SessionStatus::CertificateChanged {
                expected: Fingerprint([0; 32]),
                got: Fingerprint(f.fingerprint()),
            })
        },
        secs(5),
    )
    .await;
    assert_eq!(f.login_attempts(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn reports_no_signal_and_recovery() {
    let (f, ep, pin) = common::start(Default::default()).await;
    let (_h, rec, _sink) = spawn(cfg(&ep, &pin, admin()));
    rec.wait_for(live, secs(5)).await;
    f.set_source_online(false);
    rec.wait_for(|e| *e == SessionEvent::Status(SessionStatus::NoSignal), secs(2)).await;
    f.set_source_online(true);
    rec.wait_for_count(live, 2, secs(2)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn retries_with_backoff_while_unreachable() {
    let ep = Endpoint::new("127.0.0.1", closed_port().port());
    let (_h, rec, _sink) = spawn(cfg(&ep, &Fingerprint([0; 32]), admin()));
    for (a, d) in [(1, 20), (2, 40), (3, 80)] {
        rec.wait_for(|e| *e == SessionEvent::Status(SessionStatus::Reconnecting { attempt: a, delay: ms(d) }), secs(3))
            .await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn reconnect_now_skips_backoff() {
    let ep = Endpoint::new("127.0.0.1", closed_port().port());
    let config = SessionConfig {
        timing: Timing { backoff_unit: secs(10), ..common::fast() },
        ..cfg(&ep, &Fingerprint([0; 32]), admin())
    };
    let (h, rec, _sink) = spawn(config);
    rec.wait_for(|e| matches!(e, SessionEvent::Status(SessionStatus::Reconnecting { attempt: 1, .. })), secs(3)).await;
    h.reconnect_now();
    // The stale "Reconnecting in N s" must be replaced by Connecting as soon as the sleep ends.
    let connecting = |e: &SessionEvent| *e == SessionEvent::Status(SessionStatus::Connecting);
    rec.wait_for_count(connecting, 2, secs(1)).await;
    rec.wait_for(|e| matches!(e, SessionEvent::Status(SessionStatus::Reconnecting { attempt: 2, .. })), secs(1)).await;
    let seen = rec.0.lock().unwrap();
    let pos = |pred: &dyn Fn(&SessionEvent) -> bool, nth: usize| {
        seen.iter().enumerate().filter(|(_, e)| pred(e)).nth(nth).map(|(i, _)| i)
    };
    let first = pos(&|e| matches!(e, SessionEvent::Status(SessionStatus::Reconnecting { attempt: 1, .. })), 0).unwrap();
    let second =
        pos(&|e| matches!(e, SessionEvent::Status(SessionStatus::Reconnecting { attempt: 2, .. })), 0).unwrap();
    let mid = pos(&connecting, 1).unwrap();
    assert!(first < mid && mid < second, "order: {seen:#?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn discards_input_queued_during_handshake() {
    let (f, ep, pin) = common::start(FakeOptions { ws_delay: ms(400), ..Default::default() }).await;
    let (h, rec, _sink) = spawn(cfg(&ep, &pin, admin()));
    rec.wait_for(|e| *e == SessionEvent::LoginSucceeded, secs(5)).await;
    // Logged in, but the /api/ws upgrade is still pending.
    for code in ["KeyA", "KeyB"] {
        h.send(InputEvent::Key { code, pressed: true });
    }
    rec.wait_for(live, secs(5)).await;
    tokio::time::sleep(ms(800)).await;
    assert!(f.input_messages().is_empty(), "replayed: {:?}", f.input_messages());
}

#[tokio::test(flavor = "multi_thread")]
async fn shutdown_flushes_queued_releases() {
    let (f, ep, pin) = common::start(Default::default()).await;
    let (h, rec, _sink) = spawn(cfg(&ep, &pin, admin()));
    rec.wait_for(live, secs(5)).await;
    // Wait for the input websocket to be connected, then queue a release and shut down at once.
    common::wait_until(|| f.stream_clients() == 1, secs(2)).await;
    tokio::time::sleep(ms(50)).await;
    h.send(InputEvent::Key { code: "KeyA", pressed: false });
    h.shutdown().await;
    common::wait_until(|| !f.input_messages().is_empty(), secs(2)).await;
    let seen: Vec<String> = f.input_messages().iter().map(|m| fake_kvmd::describe_input(m)).collect();
    assert_eq!(seen, vec!["key KeyA up".to_string()]);
}

#[tokio::test(flavor = "multi_thread")]
async fn reconnect_now_sends_queued_releases_first() {
    let (f, ep, pin) = common::start(Default::default()).await;
    let (h, rec, _sink) = spawn(cfg(&ep, &pin, admin()));
    rec.wait_for(live, secs(5)).await;
    common::wait_until(|| f.stream_clients() == 1, secs(2)).await;
    tokio::time::sleep(ms(50)).await;
    // What System → Reconnect does while a macro holds keys: queue the releases, then reconnect at once.
    for code in ["ControlLeft", "AltLeft", "KeyA"] {
        h.send(InputEvent::Key { code, pressed: false });
    }
    h.reconnect_now();
    common::wait_until(|| f.input_messages().len() >= 3, secs(2)).await;
    let seen: Vec<String> = f.input_messages().iter().map(|m| fake_kvmd::describe_input(m)).collect();
    assert_eq!(seen, vec!["key ControlLeft up", "key AltLeft up", "key KeyA up"]);
    h.shutdown().await;
}

const CODES: &[&str] = &[
    "KeyA", "KeyB", "KeyC", "KeyD", "KeyE", "KeyF", "KeyG", "KeyH", "KeyI", "KeyJ", "KeyK", "KeyL", "KeyM", "KeyN",
    "KeyO", "KeyP", "KeyQ", "KeyR", "KeyS", "KeyT", "KeyU", "KeyV", "KeyW", "KeyX", "KeyY", "KeyZ",
];

#[tokio::test(flavor = "multi_thread")]
async fn reconnect_now_sends_a_long_queue_in_order() {
    let (f, ep, pin) = common::start(Default::default()).await;
    let (h, rec, _sink) = spawn(cfg(&ep, &pin, admin()));
    rec.wait_for(live, secs(5)).await;
    common::wait_until(|| f.stream_clients() == 1, secs(2)).await;
    tokio::time::sleep(ms(50)).await;
    for i in 0..2000 {
        h.send(InputEvent::Key { code: CODES[i % 26], pressed: false });
    }
    h.reconnect_now();
    common::wait_until(|| f.input_messages().len() >= 2000, secs(5)).await;
    common::wait_until(|| f.ws_queries().len() >= 2, secs(5)).await;
    // Everything arrived on the first connection: nothing more once the second one is up.
    assert_eq!(f.input_messages().len(), 2000);
    let seen: Vec<String> = f.input_messages().iter().map(|m| fake_kvmd::describe_input(m)).collect();
    let want: Vec<String> = (0..2000).map(|i| format!("key {} up", CODES[i % 26])).collect();
    assert_eq!(seen, want);
    h.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn reconnect_now_during_handshake_reconnects_without_replaying() {
    let (f, ep, pin) = common::start(FakeOptions { ws_delay: ms(400), ..Default::default() }).await;
    let (h, rec, _sink) = spawn(cfg(&ep, &pin, admin()));
    rec.wait_for(|e| *e == SessionEvent::LoginSucceeded, secs(5)).await;
    // Logged in, but the /api/ws upgrade is still pending. The short sleep lets the supervisor get past its
    // stale-input drain at the top of the loop, so the reconnect request lands during the handshake.
    tokio::time::sleep(ms(50)).await;
    h.send(InputEvent::Key { code: "KeyA", pressed: true });
    h.reconnect_now();
    common::wait_until(|| f.ws_queries().len() >= 2, secs(5)).await;
    // Live on the second connection: a Live after the reconnect's Connecting.
    let connecting = |e: &SessionEvent| *e == SessionEvent::Status(SessionStatus::Connecting);
    rec.wait_for_count(connecting, 2, secs(5)).await;
    let live_after_reconnect = || {
        let seen = rec.0.lock().unwrap();
        let second = seen.iter().enumerate().filter(|(_, e)| connecting(e)).nth(1).map(|(i, _)| i).unwrap();
        seen.iter().skip(second).any(live)
    };
    common::wait_until(live_after_reconnect, secs(5)).await;
    tokio::time::sleep(ms(300)).await;
    assert!(f.input_messages().is_empty(), "replayed: {:?}", f.input_messages());
    h.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn discards_input_queued_while_disconnected() {
    let addr = closed_port();
    let ep = Endpoint::new("127.0.0.1", addr.port());
    // The pin must be known before the fake listens, so a probe fake creates the certificate in a shared
    // directory and the real fake reuses it.
    let dir = std::env::temp_dir().join(format!("kvmd-session-discard-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let probe =
        fake_kvmd::FakeKvmd::start(FakeOptions { cert_dir: Some(dir.clone()), ..Default::default() }).await.unwrap();
    let pin = Fingerprint(probe.fingerprint());
    drop(probe);

    let (h, rec, _sink) = spawn(cfg(&ep, &pin, admin()));
    rec.wait_for(|e| matches!(e, SessionEvent::Status(SessionStatus::Reconnecting { .. })), secs(3)).await;
    for code in ["KeyA", "KeyB", "KeyC"] {
        h.send(InputEvent::Key { code, pressed: true });
    }
    let f = fake_kvmd::FakeKvmd::start(FakeOptions {
        listen: Some(addr),
        cert_dir: Some(dir.clone()),
        ..Default::default()
    })
    .await
    .unwrap();
    rec.wait_for(live, secs(5)).await;
    tokio::time::sleep(ms(100)).await;
    assert!(f.input_messages().is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

fn with_mode(ep: &Endpoint, pin: &Fingerprint, stream: StreamMode) -> SessionConfig {
    SessionConfig { stream, ..cfg(ep, pin, admin()) }
}

fn janus_ever_opened(f: &FakeKvmd) -> bool {
    !f.janus_requests().is_empty()
}

#[tokio::test(flavor = "multi_thread")]
async fn auto_starts_direct() {
    let (f, ep, pin) = common::start(Default::default()).await;
    let (_h, rec, _sink) = spawn(cfg(&ep, &pin, admin()));
    rec.wait_for(active(StreamKind::Direct), secs(5)).await;
    rec.wait_for(live, secs(1)).await;
    assert_eq!(rec.count(starting(StreamKind::Direct)), 1);
    assert_eq!(rec.count(failed), 0);
    assert_eq!(f.mjpeg_clients(), 0);
    assert!(!janus_ever_opened(&f));
}

#[tokio::test(flavor = "multi_thread")]
async fn auto_falls_to_webrtc_when_no_h264_media() {
    let (_f, ep, pin) = common::start(FakeOptions { offer_h264: false, ..Default::default() }).await;
    let (h, rec, sink) = spawn(cfg(&ep, &pin, admin()));
    rec.wait_for(
        |e| {
            *e == SessionEvent::StreamFailed {
                kind: StreamKind::Direct,
                reason: "not offered by this PiKVM".into(),
                offer_auto: false,
            }
        },
        secs(5),
    )
    .await;
    rec.wait_for(starting(StreamKind::WebRtc), secs(2)).await;
    rec.wait_for(offer, secs(5)).await;
    // The fake offers a public STUN server; a loopback host doesn't use it.
    assert!(rec.count(|e| matches!(e, SessionEvent::WebRtcOffer { sdp, stun: None, .. } if sdp.contains("H264"))) == 1);
    h.webrtc_answer(legs(&rec, StreamKind::WebRtc)[0], "v=0\r\nanswer".into());
    rec.wait_for(|e| matches!(e, SessionEvent::WebRtcCandidate { mline: 0, .. }), secs(5)).await;
    sink.seen();
    rec.wait_for(active(StreamKind::WebRtc), secs(2)).await;
    rec.wait_for(live, secs(1)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn auto_on_mjpeg_only_device() {
    let opts = FakeOptions { offer_h264: false, features_h264: false, ..Default::default() };
    let (f, ep, pin) = common::start(opts).await;
    let (_h, rec, _sink) = spawn(cfg(&ep, &pin, admin()));
    rec.wait_for(active(StreamKind::Mjpeg), secs(5)).await;
    assert_eq!(rec.count(starting(StreamKind::WebRtc)), 0);
    assert!(!janus_ever_opened(&f));
    assert_eq!(f.mjpeg_clients(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn fixed_direct_banner_after_two_failures() {
    let (_f, ep, pin) = common::start(FakeOptions { offer_h264: false, ..Default::default() }).await;
    let (_h, rec, _sink) = spawn(with_mode(&ep, &pin, StreamMode::Direct));
    let failure = |offer_auto| {
        move |e: &SessionEvent| {
            *e == SessionEvent::StreamFailed {
                kind: StreamKind::Direct,
                reason: "not offered by this PiKVM".into(),
                offer_auto,
            }
        }
    };
    rec.wait_for(failure(true), secs(5)).await;
    let seen = rec.0.lock().unwrap().clone();
    let fails: Vec<_> = seen.iter().filter(|e| failed(e)).collect();
    assert_eq!(fails.len(), 2, "{seen:#?}");
    assert!(failure(false)(fails[0]));
    assert_eq!(
        seen.iter()
            .filter(|e| matches!(e, SessionEvent::StreamStarting { kind, .. } if *kind != StreamKind::Direct))
            .count(),
        0
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn webrtc_no_frames_fails_after_timeout() {
    let (_f, ep, pin) = common::start(Default::default()).await;
    let (h, rec, _sink) = spawn(with_mode(&ep, &pin, StreamMode::WebRtc));
    let started = std::time::Instant::now();
    rec.wait_for(offer, secs(5)).await;
    h.webrtc_answer(legs(&rec, StreamKind::WebRtc)[0], "v=0\r\nanswer".into());
    rec.wait_for(failed, secs(5)).await;
    // webrtc_first_frame_timeout is 1 s in `fast()`.
    assert!(started.elapsed() >= ms(900), "failed too early: {:?}", started.elapsed());
    assert_eq!(
        rec.0.lock().unwrap().iter().find(|e| failed(e)).cloned(),
        Some(SessionEvent::StreamFailed {
            kind: StreamKind::WebRtc,
            reason: "WebRTC couldn't connect (network)".into(),
            offer_auto: false,
        })
    );
    assert_eq!(rec.count(any_active), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn webrtc_unanswered_offer_fails_after_timeout() {
    let (_f, ep, pin) = common::start(Default::default()).await;
    let (_h, rec, _sink) = spawn(with_mode(&ep, &pin, StreamMode::WebRtc));
    rec.wait_for(offer, secs(5)).await;
    let offered = std::time::Instant::now();
    // The viewer never answers. webrtc_first_frame_timeout is 1 s in `fast()`.
    rec.wait_for(failed, secs(5)).await;
    assert!(offered.elapsed() >= ms(900), "failed too early: {:?}", offered.elapsed());
    assert_eq!(
        rec.0.lock().unwrap().iter().find(|e| failed(e)).cloned(),
        Some(SessionEvent::StreamFailed {
            kind: StreamKind::WebRtc,
            reason: "WebRTC couldn't connect (network)".into(),
            offer_auto: false,
        })
    );
    assert_eq!(rec.count(any_active), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn auto_unanswered_webrtc_offer_falls_to_mjpeg() {
    let opts = FakeOptions { offer_h264: false, ..Default::default() };
    let (_f, ep, pin) = common::start(opts).await;
    let (_h, rec, _sink) = spawn(cfg(&ep, &pin, admin()));
    rec.wait_for(offer, secs(5)).await;
    rec.wait_for(starting(StreamKind::Mjpeg), secs(5)).await;
    assert_eq!(rec.count(|e| matches!(e, SessionEvent::StreamFailed { kind: StreamKind::WebRtc, .. })), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn set_stream_keeps_input_connection() {
    let (f, ep, pin) = common::start(Default::default()).await;
    let (h, rec, _sink) = spawn(cfg(&ep, &pin, admin()));
    rec.wait_for(active(StreamKind::Direct), secs(5)).await;
    wait_until(|| f.stream_clients() == 1, secs(2)).await;
    assert_eq!(f.ws_queries().len(), 1);
    h.set_stream(StreamMode::Mjpeg);
    rec.wait_for(active(StreamKind::Mjpeg), secs(5)).await;
    h.send(InputEvent::Key { code: "KeyA", pressed: true });
    wait_until(|| !f.input_messages().is_empty(), secs(2)).await;
    let seen: Vec<String> = f.input_messages().iter().map(|m| fake_kvmd::describe_input(m)).collect();
    assert_eq!(seen, vec!["key KeyA down".to_string()]);
    assert_eq!(f.ws_queries().len(), 1);
    assert_eq!(rec.count(failed), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn rapid_switch_runs_only_last_leg() {
    let (f, ep, pin) = common::start(Default::default()).await;
    let (h, rec, _sink) = spawn(cfg(&ep, &pin, admin()));
    rec.wait_for(active(StreamKind::Direct), secs(5)).await;
    h.set_stream(StreamMode::WebRtc);
    h.set_stream(StreamMode::Direct);
    h.set_stream(StreamMode::Mjpeg);
    rec.wait_for(active(StreamKind::Mjpeg), secs(5)).await;
    wait_until(|| f.janus_sessions() == 0, secs(3)).await;
    tokio::time::sleep(ms(700)).await;
    assert_eq!(f.janus_sessions(), 0);
    assert_eq!(f.mjpeg_clients(), 1);
    let seen = rec.0.lock().unwrap().clone();
    let actives: Vec<_> = seen.iter().filter(|e| any_active(e)).collect();
    assert_eq!(
        actives,
        vec![&SessionEvent::StreamActive(StreamKind::Direct), &SessionEvent::StreamActive(StreamKind::Mjpeg)]
    );
    assert_eq!(seen.iter().filter(|e| failed(e)).count(), 0, "{seen:#?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn live_silence_nudges_once_without_failing() {
    let (f, ep, pin) = common::start(Default::default()).await;
    let (_h, rec, _sink) = spawn(cfg(&ep, &pin, admin()));
    rec.wait_for(active(StreamKind::Direct), secs(5)).await;
    tokio::time::sleep(ms(100)).await;
    let before = f.keyframe_requests();
    f.set_paused(true);
    // live_nudge_after is 500 ms in `fast()`; stay silent for three times that.
    tokio::time::sleep(ms(1500)).await;
    assert_eq!(f.keyframe_requests() - before, 1);
    assert_eq!(rec.count(failed), 0);
    f.set_paused(false);
    tokio::time::sleep(ms(300)).await;
    assert_eq!(rec.count(failed), 0);
    assert_eq!(rec.count(any_active), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn auth_expiry_on_leg_relogs_in() {
    let (f, ep, pin) = common::start(Default::default()).await;
    let (h, rec, _sink) = spawn(cfg(&ep, &pin, admin()));
    rec.wait_for(active(StreamKind::Direct), secs(5)).await;
    f.revoke_tokens();
    h.set_stream(StreamMode::Mjpeg);
    rec.wait_for(active(StreamKind::Mjpeg), secs(5)).await;
    assert_eq!(f.login_attempts(), 2);
    assert_eq!(rec.count(|e| *e == SessionEvent::LoginSucceeded), 2);
    assert_eq!(rec.count(failed), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn reconnect_keeps_sticky_leg() {
    let opts = FakeOptions { offer_h264: false, features_h264: false, ..Default::default() };
    let (f, ep, pin) = common::start(opts).await;
    let (_h, rec, _sink) = spawn(cfg(&ep, &pin, admin()));
    rec.wait_for(active(StreamKind::Mjpeg), secs(5)).await;
    assert_eq!(rec.count(starting(StreamKind::Direct)), 1);
    f.drop_connections();
    rec.wait_for(|e| matches!(e, SessionEvent::Status(SessionStatus::Reconnecting { .. })), secs(5)).await;
    rec.wait_for_count(active(StreamKind::Mjpeg), 2, secs(5)).await;
    assert_eq!(rec.count(starting(StreamKind::Direct)), 1);
    assert_eq!(f.login_attempts(), 1);
    wait_until(|| f.mjpeg_clients() == 1, secs(2)).await;
}

fn start_requests(f: &FakeKvmd) -> usize {
    f.janus_requests().iter().filter(|r| r["body"]["request"] == "start").count()
}

/// Fixed WebRTC: the first leg is answered, times out (1 s in `fast()`) and the retry starts as a second leg.
async fn webrtc_retry(ep: &Endpoint, pin: &Fingerprint) -> (SessionHandle, Recorder, LegId, LegId) {
    let (h, rec, _sink) = spawn(with_mode(ep, pin, StreamMode::WebRtc));
    rec.wait_for(offer, secs(5)).await;
    h.webrtc_answer(legs(&rec, StreamKind::WebRtc)[0], "v=0\r\nfirst".into());
    rec.wait_for(failed, secs(5)).await;
    rec.wait_for_count(starting(StreamKind::WebRtc), 2, secs(2)).await;
    let ids = legs(&rec, StreamKind::WebRtc);
    assert_ne!(ids[0], ids[1]);
    rec.wait_for(offer_for(ids[1]), secs(5)).await;
    (h, rec, ids[0], ids[1])
}

#[tokio::test(flavor = "multi_thread")]
async fn stale_webrtc_failed_is_ignored() {
    let (_f, ep, pin) = common::start(Default::default()).await;
    let (h, rec, old, new) = webrtc_retry(&ep, &pin).await;
    h.webrtc_failed(old, "WebRTC couldn't connect (network)".into());
    tokio::time::sleep(ms(300)).await;
    assert_eq!(rec.count(failed), 1);
    // The current leg's report does count, and it is the second failure in a row.
    h.webrtc_failed(new, "WebRTC couldn't connect (network)".into());
    rec.wait_for(
        |e| {
            *e == SessionEvent::StreamFailed {
                kind: StreamKind::WebRtc,
                reason: "WebRTC couldn't connect (network)".into(),
                offer_auto: true,
            }
        },
        ms(300),
    )
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn stale_answer_is_ignored() {
    let (f, ep, pin) = common::start(Default::default()).await;
    let (h, _rec, old, new) = webrtc_retry(&ep, &pin).await;
    // The first leg's own answer was the only one so far.
    assert_eq!(start_requests(&f), 1);
    h.webrtc_answer(old, "v=0\r\nstale".into());
    tokio::time::sleep(ms(300)).await;
    assert_eq!(start_requests(&f), 1);
    h.webrtc_answer(new, "v=0\r\nanswer".into());
    wait_until(|| start_requests(&f) == 2, secs(2)).await;
    let starts: Vec<_> = f.janus_requests().into_iter().filter(|r| r["body"]["request"] == "start").collect();
    assert_eq!(starts[1]["jsep"]["sdp"], "v=0\r\nanswer");
}

#[tokio::test(flavor = "multi_thread")]
async fn stale_frame_report_is_ignored() {
    let (_f, ep, pin) = common::start(Default::default()).await;
    let (h, rec, sink) = spawn(cfg(&ep, &pin, admin()));
    rec.wait_for(active(StreamKind::Direct), secs(5)).await;
    let direct = legs(&rec, StreamKind::Direct)[0];
    h.set_stream(StreamMode::WebRtc);
    rec.wait_for(starting(StreamKind::WebRtc), secs(2)).await;
    let webrtc = legs(&rec, StreamKind::WebRtc)[0];
    rec.wait_for(offer_for(webrtc), secs(5)).await;
    h.webrtc_answer(webrtc, "v=0\r\nanswer".into());
    let started = std::time::Instant::now();
    // Late frames of the old branch keep arriving while the WebRTC leg waits for its first frame.
    while started.elapsed() < ms(800) {
        sink.seen_leg(direct);
        tokio::time::sleep(ms(20)).await;
    }
    assert_eq!(rec.count(active(StreamKind::WebRtc)), 0);
    rec.wait_for(
        |e| matches!(e, SessionEvent::StreamFailed { kind: StreamKind::WebRtc, reason, .. } if reason == "WebRTC couldn't connect (network)"),
        secs(2),
    )
    .await;
}

/// Logs `begin_leg` and `end_leg` calls and frames in the order the session makes them.
struct LegLog(Arc<Mutex<Vec<String>>>);

impl kvmd_client::media::FrameSink for LegLog {
    fn begin_leg(&mut self, kind: StreamKind, leg: LegId) {
        self.0.lock().unwrap().push(format!("begin {kind:?} {leg:?}"));
    }

    fn end_leg(&mut self, leg: LegId) {
        self.0.lock().unwrap().push(format!("end {leg:?}"));
    }

    fn frame(&mut self, _kind: kvmd_client::stream::FrameKind, _data: bytes::Bytes) {
        self.0.lock().unwrap().push("frame".into());
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn sink_is_told_each_leg_before_its_first_frame() {
    let (_f, ep, pin) = common::start(Default::default()).await;
    let log = Arc::new(Mutex::new(Vec::new()));
    let rec = Recorder::new();
    let h = spawn_session(&Handle::current(), cfg(&ep, &pin, admin()), Box::new(LegLog(log.clone())), rec.callback());
    rec.wait_for(starting(StreamKind::Direct), secs(5)).await;
    let leg = legs(&rec, StreamKind::Direct)[0];
    wait_until(|| log.lock().unwrap().iter().any(|l| l == "frame"), secs(5)).await;
    let log = log.lock().unwrap().clone();
    assert_eq!(log[0], format!("begin Direct {leg:?}"), "{log:?}");
    h.shutdown().await;
}

/// A fixed-WebRTC session with a long back-off, whose sink logs legs; returns once the first leg's offer is out.
async fn logged_webrtc(ep: &Endpoint, pin: &Fingerprint) -> (SessionHandle, Recorder, Arc<Mutex<Vec<String>>>, LegId) {
    let log = Arc::new(Mutex::new(Vec::new()));
    let rec = Recorder::new();
    let config = SessionConfig {
        timing: Timing { backoff_unit: secs(10), ..common::fast() },
        ..with_mode(ep, pin, StreamMode::WebRtc)
    };
    let h = spawn_session(&Handle::current(), config, Box::new(LegLog(log.clone())), rec.callback());
    rec.wait_for(offer, secs(5)).await;
    let leg = legs(&rec, StreamKind::WebRtc)[0];
    (h, rec, log, leg)
}

#[tokio::test(flavor = "multi_thread")]
async fn sink_is_told_a_leg_ended_on_connection_loss() {
    let (f, ep, pin) = common::start(Default::default()).await;
    let (h, rec, log, leg) = logged_webrtc(&ep, &pin).await;
    // The offer can arrive before `/api/ws` is up (seen on a slow CI runner): drop only once the input socket has
    // delivered state, or there is no connection to lose.
    rec.wait_for(|e| matches!(e, SessionEvent::DeviceOnline(true)), secs(5)).await;
    f.drop_connections();
    rec.wait_for(|e| matches!(e, SessionEvent::Status(SessionStatus::Reconnecting { attempt: 1, .. })), secs(5)).await;
    // No leg follows during the back-off: the sink must not wait for one to release this leg.
    let end = format!("end {leg:?}");
    wait_until(|| log.lock().unwrap().contains(&end), secs(2)).await;
    assert_eq!(log.lock().unwrap().clone(), vec![format!("begin WebRtc {leg:?}"), end]);
    h.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn sink_is_told_a_leg_ended_before_a_retry_wait() {
    let (_f, ep, pin) = common::start(Default::default()).await;
    let (h, rec, log, leg) = logged_webrtc(&ep, &pin).await;
    h.webrtc_failed(leg, "ICE failed".into());
    rec.wait_for(failed, secs(5)).await;
    let end = format!("end {leg:?}");
    wait_until(|| log.lock().unwrap().contains(&end), secs(2)).await;
    tokio::time::sleep(ms(200)).await;
    assert_eq!(log.lock().unwrap().clone(), vec![format!("begin WebRtc {leg:?}"), end]);
    h.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn two_sessions_never_share_a_leg_id() {
    let (_f, ep, pin) = common::start(Default::default()).await;
    let (h1, rec1, _sink1) = spawn(with_mode(&ep, &pin, StreamMode::Direct));
    rec1.wait_for(starting(StreamKind::Direct), secs(5)).await;
    h1.shutdown().await;
    // The next session (a reconnect from the viewer, a new window) numbers its legs on from the last one.
    let (h2, rec2, _sink2) = spawn(with_mode(&ep, &pin, StreamMode::Direct));
    rec2.wait_for(starting(StreamKind::Direct), secs(5)).await;
    let (first, second) = (legs(&rec1, StreamKind::Direct), legs(&rec2, StreamKind::Direct));
    assert!(first.iter().all(|l| !second.contains(l)), "{first:?} vs {second:?}");
    h2.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn sink_is_told_the_last_leg_ended_on_shutdown() {
    let (_f, ep, pin) = common::start(Default::default()).await;
    let (h, _rec, log, leg) = logged_webrtc(&ep, &pin).await;
    h.shutdown().await;
    assert_eq!(log.lock().unwrap().clone(), vec![format!("begin WebRtc {leg:?}"), format!("end {leg:?}")]);
}

#[tokio::test(flavor = "multi_thread")]
async fn silent_network_loss_never_offers_auto() {
    let (f, ep, pin) = common::start(Default::default()).await;
    let (_h, rec, _sink) = spawn(with_mode(&ep, &pin, StreamMode::Direct));
    rec.wait_for(active(StreamKind::Direct), secs(5)).await;
    // The network goes silent: no pongs on either socket and no frames. The media heartbeat (5 pings) ends the
    // leg well before `/api/ws` gives up (15 pings), and every retry fails the same way.
    f.set_answer_pings(false);
    f.set_paused(true);
    rec.wait_for(|e| matches!(e, SessionEvent::Status(SessionStatus::Reconnecting { attempt: 2, .. })), secs(5)).await;
    let seen = rec.0.lock().unwrap().clone();
    assert_eq!(
        seen.iter().filter(|e| matches!(e, SessionEvent::StreamFailed { offer_auto: true, .. })).count(),
        0,
        "{seen:#?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn failure_count_resets_on_reconnect() {
    let (f, ep, pin) = common::start(FakeOptions { offer_h264: false, ..Default::default() }).await;
    let config = SessionConfig {
        timing: Timing { backoff_unit: secs(1), ..common::fast() },
        ..with_mode(&ep, &pin, StreamMode::Direct)
    };
    let (_h, rec, _sink) = spawn(config);
    rec.wait_for(failed, secs(5)).await;
    // One failure, then the connection drops before the retry.
    f.drop_connections();
    rec.wait_for(|e| matches!(e, SessionEvent::Status(SessionStatus::Reconnecting { .. })), secs(2)).await;
    rec.wait_for_count(failed, 2, secs(5)).await;
    let seen = rec.0.lock().unwrap().clone();
    let fails: Vec<_> = seen.iter().filter(|e| failed(e)).collect();
    assert!(fails.iter().all(|e| matches!(e, SessionEvent::StreamFailed { offer_auto: false, .. })), "{seen:#?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn webrtc_start_timeout_counts_from_the_answer() {
    let (_f, ep, pin) = common::start(Default::default()).await;
    let (h, rec, _sink) = spawn(with_mode(&ep, &pin, StreamMode::WebRtc));
    rec.wait_for(offer, secs(5)).await;
    // The offer-to-answer timeout (1 s in `fast()`) is superseded by the answer-anchored one.
    tokio::time::sleep(ms(600)).await;
    assert_eq!(rec.count(failed), 0);
    let answered = std::time::Instant::now();
    h.webrtc_answer(legs(&rec, StreamKind::WebRtc)[0], "v=0\r\nanswer".into());
    // Past the offer deadline, but the answer restarted the clock.
    tokio::time::sleep(ms(700)).await;
    assert_eq!(rec.count(failed), 0);
    rec.wait_for(failed, secs(5)).await;
    assert!(answered.elapsed() >= ms(900), "failed too early: {:?}", answered.elapsed());
}

#[tokio::test(flavor = "multi_thread")]
async fn webrtc_key_requests_repeat_until_live() {
    let (f, ep, pin) = common::start(Default::default()).await;
    let timing = Timing {
        webrtc_first_frame_timeout: secs(10),
        live_nudge_after: secs(10),
        webrtc_key_every: ms(200),
        ..common::fast()
    };
    let (h, rec, sink) = spawn(SessionConfig { timing, ..with_mode(&ep, &pin, StreamMode::WebRtc) });
    rec.wait_for(offer, secs(5)).await;
    h.webrtc_answer(legs(&rec, StreamKind::WebRtc)[0], "v=0\r\nanswer".into());
    // `started` and `webrtcup` ask once each; the session keeps asking while no frame arrives.
    wait_until(|| f.janus_key_requests() >= 4, secs(3)).await;
    sink.seen();
    rec.wait_for(active(StreamKind::WebRtc), secs(2)).await;
    tokio::time::sleep(ms(100)).await;
    let live = f.janus_key_requests();
    tokio::time::sleep(ms(800)).await;
    assert_eq!(f.janus_key_requests(), live);
}

/// Calls `print_text` and returns the receiver for the result passed to `done`.
fn print(h: &SessionHandle, text: &str) -> tokio::sync::oneshot::Receiver<Result<(), kvmd_client::Error>> {
    print_with(h, text, None)
}

fn print_with(
    h: &SessionHandle,
    text: &str,
    keymap: Option<&str>,
) -> tokio::sync::oneshot::Receiver<Result<(), kvmd_client::Error>> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    h.print_text(
        text.to_string(),
        keymap.map(str::to_string),
        Box::new(move |r| {
            let _ = tx.send(r);
        }),
    );
    rx
}

#[tokio::test(flavor = "multi_thread")]
async fn print_text_posts_body_with_cookie() {
    let (f, ep, pin) = common::start(Default::default()).await;
    let (h, rec, _sink) = spawn(cfg(&ep, &pin, admin()));
    rec.wait_for(live, secs(5)).await;
    let r = tokio::time::timeout(secs(2), print(&h, "héllo\nworld")).await.unwrap().unwrap();
    assert!(r.is_ok(), "{r:?}");
    assert_eq!(f.print_requests(), vec![("limit=0".to_string(), "héllo\nworld".to_string())]);
}

#[tokio::test(flavor = "multi_thread")]
async fn keymaps_event_reaches_the_session() {
    let (_f, ep, pin) = common::start(Default::default()).await;
    let (_h, rec, _sink) = spawn(cfg(&ep, &pin, admin()));
    rec.wait_for(live, secs(5)).await;
    rec.wait_for(
        |e| {
            matches!(e, SessionEvent::Keymaps(k)
                if k.default == "en-us" && k.available == ["de", "en-us", "fr"])
        },
        secs(2),
    )
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn print_text_sends_keymap() {
    let (f, ep, pin) = common::start(Default::default()).await;
    let (h, rec, _sink) = spawn(cfg(&ep, &pin, admin()));
    rec.wait_for(live, secs(5)).await;
    let r = tokio::time::timeout(secs(2), print_with(&h, "hallo", Some("de"))).await.unwrap().unwrap();
    assert!(r.is_ok(), "{r:?}");
    assert_eq!(f.print_requests(), vec![("limit=0&keymap=de".to_string(), "hallo".to_string())]);
}

#[tokio::test(flavor = "multi_thread")]
async fn print_text_bad_keymap_is_refused() {
    let (f, ep, pin) = common::start(Default::default()).await;
    let (h, rec, _sink) = spawn(cfg(&ep, &pin, admin()));
    rec.wait_for(live, secs(5)).await;
    let r = tokio::time::timeout(secs(2), print_with(&h, "x", Some("xx"))).await.unwrap().unwrap();
    assert!(
        matches!(&r, Err(kvmd_client::Error::Refused(m)) if m == "The argument 'xx' is not a valid keymap"),
        "{r:?}"
    );
    assert_eq!(f.print_requests().len(), 1, "the raw query is still recorded");
}

#[tokio::test(flavor = "multi_thread")]
async fn print_text_sends_multiline_unicode_byte_exact() {
    let (f, ep, pin) = common::start(Default::default()).await;
    let (h, rec, _sink) = spawn(cfg(&ep, &pin, admin()));
    rec.wait_for(live, secs(5)).await;
    let text = "héllo\nwörld ✓\r\n\ttab";
    let r = tokio::time::timeout(secs(2), print(&h, text)).await.unwrap().unwrap();
    assert!(r.is_ok(), "{r:?}");
    let requests = f.print_requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].0, "limit=0");
    assert_eq!(requests[0].1.as_bytes(), text.as_bytes());
}

#[tokio::test(flavor = "multi_thread")]
async fn print_text_while_disconnected_errors() {
    let ep = Endpoint::new("127.0.0.1", closed_port().port());
    let (h, rec, _sink) = spawn(cfg(&ep, &Fingerprint([0; 32]), admin()));
    rec.wait_for(|e| matches!(e, SessionEvent::Status(SessionStatus::Reconnecting { .. })), secs(3)).await;
    let r = tokio::time::timeout(secs(1), print(&h, "x")).await.unwrap().unwrap();
    assert!(matches!(r, Err(kvmd_client::Error::Unreachable(_))), "{r:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn print_text_auth_failure_maps_to_auth_required() {
    let (f, ep, pin) = common::start(Default::default()).await;
    let (h, rec, _sink) = spawn(cfg(&ep, &pin, admin()));
    rec.wait_for(live, secs(5)).await;
    f.revoke_tokens();
    let r = tokio::time::timeout(secs(2), print(&h, "x")).await.unwrap().unwrap();
    assert!(matches!(r, Err(kvmd_client::Error::AuthRequired)), "{r:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn print_text_during_long_backoff_errors_immediately() {
    let ep = Endpoint::new("127.0.0.1", closed_port().port());
    let config = SessionConfig {
        timing: Timing { backoff_unit: secs(30), ..common::fast() },
        ..cfg(&ep, &Fingerprint([0; 32]), admin())
    };
    let (h, rec, _sink) = spawn(config);
    rec.wait_for(|e| matches!(e, SessionEvent::Status(SessionStatus::Reconnecting { .. })), secs(3)).await;
    let r = tokio::time::timeout(ms(200), print(&h, "x")).await.unwrap().unwrap();
    assert!(matches!(r, Err(kvmd_client::Error::Unreachable(_))), "{r:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn print_text_queued_at_shutdown_still_completes() {
    let ep = Endpoint::new("127.0.0.1", closed_port().port());
    let config = SessionConfig {
        timing: Timing { backoff_unit: secs(30), ..common::fast() },
        ..cfg(&ep, &Fingerprint([0; 32]), admin())
    };
    let (h, rec, _sink) = spawn(config);
    rec.wait_for(|e| matches!(e, SessionEvent::Status(SessionStatus::Reconnecting { .. })), secs(3)).await;
    let rx = print(&h, "x");
    h.shutdown().await;
    let r = tokio::time::timeout(secs(1), rx).await.unwrap().expect("done must be called");
    assert!(matches!(r, Err(kvmd_client::Error::Unreachable(_))), "{r:?}");
}

/// A fake whose Janus has sound and a microphone.
fn av_fake(opts: FakeOptions) -> FakeOptions {
    FakeOptions { janus: JanusOptions { audio: true, mic: true, ..Default::default() }, ..opts }
}

/// Offers in these tests are never answered: a long start timeout keeps the leg from failing and retrying on its
/// own, so a new leg can only come from the restart under test.
fn unanswered(config: SessionConfig) -> SessionConfig {
    SessionConfig { timing: Timing { webrtc_first_frame_timeout: secs(30), ..common::fast() }, ..config }
}

/// `(audio, mic)` of every Janus `watch` so far, in order.
fn watches(f: &FakeKvmd) -> Vec<(bool, bool)> {
    f.janus_requests()
        .iter()
        .filter(|r| r["body"]["request"] == "watch")
        .map(|r| {
            let p = &r["body"]["params"];
            (p["audio"].as_bool().unwrap(), p["mic"].as_bool().unwrap())
        })
        .collect()
}

async fn wait_watches(f: &FakeKvmd, n: usize) -> Vec<(bool, bool)> {
    wait_until(|| watches(f).len() >= n, secs(5)).await;
    watches(f)
}

/// The `sent` of leg `leg`'s offer, once it arrives.
async fn sent_of(rec: &Recorder, leg: LegId) -> AvRequest {
    rec.wait_for(offer_for(leg), secs(5)).await;
    rec.0
        .lock()
        .unwrap()
        .iter()
        .find_map(|e| match e {
            SessionEvent::WebRtcOffer { leg: l, sent, .. } if *l == leg => Some(*sent),
            _ => None,
        })
        .unwrap()
}

/// Waits for WebRTC leg number `n` (1-based) and returns its id.
async fn webrtc_leg(rec: &Recorder, n: usize) -> LegId {
    rec.wait_for_count(starting(StreamKind::WebRtc), n, secs(5)).await;
    legs(rec, StreamKind::WebRtc)[n - 1]
}

#[tokio::test(flavor = "multi_thread")]
async fn set_audio_restarts_only_a_webrtc_leg() {
    let (f, ep, pin) = common::start(av_fake(Default::default())).await;
    let (h, rec, _sink) = spawn(unanswered(with_mode(&ep, &pin, StreamMode::WebRtc)));
    let first = webrtc_leg(&rec, 1).await;
    assert_eq!(sent_of(&rec, first).await, AvRequest { audio: false, mic: false });
    // Input queued before `/api/ws` is connected is discarded. The fake sees the socket's query before the session
    // has finished connecting, so wait for the session's own signal that the socket delivered state.
    rec.wait_for(|e| matches!(e, SessionEvent::DeviceOnline(true)), secs(10)).await;
    h.send(InputEvent::Key { code: "KeyA", pressed: true });
    wait_until(|| !f.input_messages().is_empty(), secs(10)).await;
    h.set_audio(true);
    let second = webrtc_leg(&rec, 2).await;
    assert_ne!(second, first);
    assert_eq!(wait_watches(&f, 2).await, vec![(false, false), (true, false)]);
    assert_eq!(sent_of(&rec, second).await, AvRequest { audio: true, mic: false });
    assert_eq!(rec.count(failed), 0);
    // Input runs on `/api/ws`, which the restart leaves alone: the held key is released on the same socket.
    h.send(InputEvent::Key { code: "KeyA", pressed: false });
    wait_until(|| f.input_messages().len() >= 2, secs(10)).await;
    let seen: Vec<String> = f.input_messages().iter().map(|m| fake_kvmd::describe_input(m)).collect();
    assert_eq!(seen, vec!["key KeyA down".to_string(), "key KeyA up".to_string()]);
    assert_eq!(f.ws_queries().len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn set_audio_on_direct_waits_for_webrtc() {
    let (f, ep, pin) = common::start(av_fake(Default::default())).await;
    let (h, rec, _sink) = spawn(unanswered(with_mode(&ep, &pin, StreamMode::Direct)));
    rec.wait_for(active(StreamKind::Direct), secs(5)).await;
    h.set_audio(true);
    tokio::time::sleep(ms(500)).await;
    assert_eq!(rec.count(|e| matches!(e, SessionEvent::StreamStarting { .. })), 1);
    assert!(watches(&f).is_empty());
    h.set_stream(StreamMode::WebRtc);
    assert_eq!(wait_watches(&f, 1).await, vec![(true, false)]);
}

#[tokio::test(flavor = "multi_thread")]
async fn set_mic_restarts_with_mic() {
    let (f, ep, pin) = common::start(av_fake(Default::default())).await;
    let (h, rec, _sink) = spawn(unanswered(with_mode(&ep, &pin, StreamMode::WebRtc)));
    let first = webrtc_leg(&rec, 1).await;
    sent_of(&rec, first).await;
    h.set_mic(true);
    let second = webrtc_leg(&rec, 2).await;
    assert_eq!(wait_watches(&f, 2).await[1], (false, true));
    assert_eq!(sent_of(&rec, second).await, AvRequest { audio: false, mic: true });
    h.set_audio(true);
    let third = webrtc_leg(&rec, 3).await;
    assert_eq!(wait_watches(&f, 3).await[2], (true, true));
    sent_of(&rec, third).await;
    h.set_mic(false);
    webrtc_leg(&rec, 4).await;
    assert_eq!(wait_watches(&f, 4).await[3], (true, false));
    assert_eq!(rec.count(failed), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn mic_is_cleared_by_reconnect_and_stream_switch() {
    let (f, ep, pin) = common::start(av_fake(Default::default())).await;
    let (h, rec, _sink) = spawn(unanswered(with_mode(&ep, &pin, StreamMode::WebRtc)));
    sent_of(&rec, webrtc_leg(&rec, 1).await).await;
    h.set_mic(true);
    sent_of(&rec, webrtc_leg(&rec, 2).await).await;
    assert_eq!(wait_watches(&f, 2).await[1], (false, true));
    h.reconnect_now();
    sent_of(&rec, webrtc_leg(&rec, 3).await).await;
    assert_eq!(wait_watches(&f, 3).await[2], (false, false));
    h.set_mic(true);
    sent_of(&rec, webrtc_leg(&rec, 4).await).await;
    assert_eq!(wait_watches(&f, 4).await[3], (false, true));
    h.set_stream(StreamMode::WebRtc);
    webrtc_leg(&rec, 5).await;
    assert_eq!(wait_watches(&f, 5).await[4], (false, false));
}

#[tokio::test(flavor = "multi_thread")]
async fn restart_is_not_a_failure() {
    let (f, ep, pin) = common::start(av_fake(FakeOptions { offer_h264: false, ..Default::default() })).await;
    let (h, rec, _sink) = spawn(unanswered(cfg(&ep, &pin, admin())));
    sent_of(&rec, webrtc_leg(&rec, 1).await).await;
    // Auto reaches WebRTC only after Direct failed.
    assert_eq!(rec.count(|e| matches!(e, SessionEvent::StreamFailed { kind: StreamKind::Direct, .. })), 1);
    assert_eq!(rec.count(failed), 1);
    h.set_audio(true);
    sent_of(&rec, webrtc_leg(&rec, 2).await).await;
    assert_eq!(wait_watches(&f, 2).await[1], (true, false));
    tokio::time::sleep(ms(200)).await;
    let kinds: Vec<StreamKind> = rec
        .0
        .lock()
        .unwrap()
        .iter()
        .filter_map(|e| match e {
            SessionEvent::StreamStarting { kind, .. } => Some(*kind),
            _ => None,
        })
        .collect();
    assert_eq!(kinds, vec![StreamKind::Direct, StreamKind::WebRtc, StreamKind::WebRtc]);
    assert_eq!(rec.count(failed), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn mic_is_cleared_by_a_retry() {
    // The viewer's peer gives up on the mic leg; fixed WebRTC then retries the same kind after the back-off.
    let (f, ep, pin) = common::start(av_fake(Default::default())).await;
    let (h, rec, _sink) = spawn(unanswered(with_mode(&ep, &pin, StreamMode::WebRtc)));
    rec.wait_for(offer_for(webrtc_leg(&rec, 1).await), secs(5)).await;
    h.set_mic(true);
    let second = webrtc_leg(&rec, 2).await;
    assert_eq!(sent_of(&rec, second).await, AvRequest { audio: false, mic: true });
    h.webrtc_failed(second, "ICE failed".into());
    rec.wait_for(failed, secs(5)).await;
    webrtc_leg(&rec, 3).await;
    assert_eq!(wait_watches(&f, 3).await[1..], [(false, true), (false, false)]);
}

#[tokio::test(flavor = "multi_thread")]
async fn set_audio_to_the_same_value_does_not_restart() {
    let (f, ep, pin) = common::start(av_fake(Default::default())).await;
    let (h, rec, _sink) = spawn(unanswered(with_mode(&ep, &pin, StreamMode::WebRtc)));
    sent_of(&rec, webrtc_leg(&rec, 1).await).await;
    h.set_audio(false);
    // Commands run in order: once the `true` restart is seen, the `false` before it was handled.
    h.set_audio(true);
    sent_of(&rec, webrtc_leg(&rec, 2).await).await;
    h.set_audio(true);
    tokio::time::sleep(ms(300)).await;
    assert_eq!(rec.count(starting(StreamKind::WebRtc)), 2);
    assert_eq!(watches(&f), vec![(false, false), (true, false)]);
}

#[tokio::test(flavor = "multi_thread")]
async fn set_mic_to_the_same_value_does_not_restart() {
    let (f, ep, pin) = common::start(av_fake(Default::default())).await;
    let (h, rec, _sink) = spawn(unanswered(with_mode(&ep, &pin, StreamMode::WebRtc)));
    sent_of(&rec, webrtc_leg(&rec, 1).await).await;
    h.set_mic(false);
    h.set_mic(true);
    sent_of(&rec, webrtc_leg(&rec, 2).await).await;
    h.set_mic(true);
    tokio::time::sleep(ms(300)).await;
    assert_eq!(rec.count(starting(StreamKind::WebRtc)), 2);
    assert_eq!(watches(&f), vec![(false, false), (false, true)]);
}

fn reset_streamer(h: &SessionHandle) -> tokio::sync::oneshot::Receiver<Result<(), kvmd_client::Error>> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    h.reset_streamer(Box::new(move |r| {
        let _ = tx.send(r);
    }));
    rx
}

#[tokio::test(flavor = "multi_thread")]
async fn streamer_reset_restarts_same_kind_without_failure() {
    let (f, ep, pin) = common::start(Default::default()).await;
    let config = cfg(&ep, &pin, admin());
    let settle = config.timing.streamer_reset_settle;
    let (h, rec, _sink) = spawn(config);
    rec.wait_for(active(StreamKind::Direct), secs(5)).await;
    let first = legs(&rec, StreamKind::Direct)[0];
    let called = std::time::Instant::now();
    let r = tokio::time::timeout(secs(5), reset_streamer(&h)).await.unwrap().unwrap();
    assert!(r.is_ok(), "{r:?}");
    rec.wait_for_count(starting(StreamKind::Direct), 2, secs(5)).await;
    assert!(called.elapsed() >= settle, "restarted too early: {:?}", called.elapsed());
    let second = legs(&rec, StreamKind::Direct)[1];
    assert_ne!(first, second);
    rec.wait_for_count(active(StreamKind::Direct), 2, secs(5)).await;
    assert_eq!(rec.count(failed), 0, "{:#?}", rec.0.lock().unwrap());
    assert_eq!(rec.count(|e| matches!(e, SessionEvent::StreamStarting { .. })), 2);
    assert!(f.device_requests().contains(&("POST".to_string(), "/api/streamer/reset".to_string())));
}

#[tokio::test(flavor = "multi_thread")]
async fn streamer_reset_in_mjpeg_reconnects_mjpeg() {
    let (f, ep, pin) = common::start(Default::default()).await;
    let config = SessionConfig {
        timing: Timing { streamer_reset_settle: ms(500), ..common::fast() },
        ..with_mode(&ep, &pin, StreamMode::Mjpeg)
    };
    let (h, rec, _sink) = spawn(config);
    rec.wait_for(active(StreamKind::Mjpeg), secs(5)).await;
    wait_until(|| f.mjpeg_clients() == 1, secs(5)).await;
    let rx = reset_streamer(&h);
    wait_until(|| f.mjpeg_clients() == 0, secs(5)).await;
    wait_until(|| f.mjpeg_clients() == 1, secs(5)).await;
    let r = tokio::time::timeout(secs(5), rx).await.unwrap().unwrap();
    assert!(r.is_ok(), "{r:?}");
    rec.wait_for_count(starting(StreamKind::Mjpeg), 2, secs(5)).await;
    assert_eq!(rec.count(failed), 0, "{:#?}", rec.0.lock().unwrap());
}

#[tokio::test(flavor = "multi_thread")]
async fn streamer_reset_while_disconnected_errors() {
    let ep = Endpoint::new("127.0.0.1", closed_port().port());
    let (h, rec, _sink) = spawn(cfg(&ep, &Fingerprint([0; 32]), admin()));
    rec.wait_for(|e| matches!(e, SessionEvent::Status(SessionStatus::Reconnecting { .. })), secs(3)).await;
    let r = tokio::time::timeout(secs(1), reset_streamer(&h)).await.unwrap().unwrap();
    assert!(matches!(r, Err(kvmd_client::Error::Unreachable(_))), "{r:?}");
}

/// The `mic` of leg `leg`'s `StreamStarting`.
fn mic_of(rec: &Recorder, leg: LegId) -> bool {
    rec.0
        .lock()
        .unwrap()
        .iter()
        .find_map(|e| match e {
            SessionEvent::StreamStarting { leg: l, mic, .. } if *l == leg => Some(*mic),
            _ => None,
        })
        .unwrap()
}

/// Number of `StreamFailed` events recorded after the `n`th `StreamStarting`.
fn failures_after_start(rec: &Recorder, n: usize) -> usize {
    let seen = rec.0.lock().unwrap();
    let starts = seen.iter().enumerate().filter(|(_, e)| matches!(e, SessionEvent::StreamStarting { .. }));
    let Some((at, _)) = starts.clone().nth(n - 1) else { panic!("no StreamStarting #{n}: {seen:#?}") };
    seen[at..].iter().filter(|e| failed(e)).count()
}

#[tokio::test(flavor = "multi_thread")]
async fn stream_starting_says_whether_the_leg_asks_for_the_mic() {
    let (f, ep, pin) = common::start(av_fake(Default::default())).await;
    let (h, rec, _sink) = spawn(unanswered(with_mode(&ep, &pin, StreamMode::WebRtc)));
    let first = webrtc_leg(&rec, 1).await;
    assert!(!mic_of(&rec, first));
    sent_of(&rec, first).await;
    h.set_mic(true);
    let second = webrtc_leg(&rec, 2).await;
    assert!(mic_of(&rec, second), "the set_mic(true) restart asks for the mic");
    assert_eq!(sent_of(&rec, second).await, AvRequest { audio: false, mic: true });
    let r = tokio::time::timeout(secs(5), reset_streamer(&h)).await.unwrap().unwrap();
    assert!(r.is_ok(), "{r:?}");
    let third = webrtc_leg(&rec, 3).await;
    assert!(!mic_of(&rec, third), "a streamer reset starts the leg with the mic off");
    assert_eq!(sent_of(&rec, third).await, AvRequest { audio: false, mic: false });
    assert_eq!(wait_watches(&f, 3).await[2], (false, false));
}

#[tokio::test(flavor = "multi_thread")]
async fn streamer_reset_with_a_retry_pending_restarts_that_kind_after_the_settle() {
    // A long back-off keeps the failure retry from firing within the test's 5 s waits: a new leg can only come
    // from the reset re-arming the retry with the settle time.
    let (_f, ep, pin) = common::start(av_fake(Default::default())).await;
    let config = SessionConfig {
        timing: Timing { backoff_unit: secs(30), webrtc_first_frame_timeout: secs(30), ..common::fast() },
        ..with_mode(&ep, &pin, StreamMode::WebRtc)
    };
    let settle = config.timing.streamer_reset_settle;
    let (h, rec, _sink) = spawn(config);
    let first = webrtc_leg(&rec, 1).await;
    rec.wait_for(offer_for(first), secs(5)).await;
    h.webrtc_failed(first, "ICE failed".into());
    rec.wait_for(failed, secs(5)).await;
    let called = std::time::Instant::now();
    let r = tokio::time::timeout(secs(5), reset_streamer(&h)).await.unwrap().unwrap();
    assert!(r.is_ok(), "{r:?}");
    webrtc_leg(&rec, 2).await;
    assert!(called.elapsed() >= settle, "restarted too early: {:?}", called.elapsed());
    assert_eq!(rec.count(starting(StreamKind::WebRtc)), 2);
    assert_eq!(failures_after_start(&rec, 2), 0, "{:#?}", rec.0.lock().unwrap());
    assert_eq!(rec.count(failed), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn set_stream_during_the_settle_cancels_the_restart() {
    let (_f, ep, pin) = common::start(Default::default()).await;
    let config = SessionConfig {
        timing: Timing { streamer_reset_settle: ms(1500), ..common::fast() },
        ..with_mode(&ep, &pin, StreamMode::Direct)
    };
    let settle = config.timing.streamer_reset_settle;
    let (h, rec, _sink) = spawn(config);
    rec.wait_for(active(StreamKind::Direct), secs(5)).await;
    let rx = reset_streamer(&h);
    // Commands run in order: the switch lands during the settle.
    h.set_stream(StreamMode::Mjpeg);
    let called = std::time::Instant::now();
    rec.wait_for(active(StreamKind::Mjpeg), secs(5)).await;
    let r = tokio::time::timeout(secs(5), rx).await.unwrap().unwrap();
    assert!(r.is_ok(), "{r:?}");
    // Past the settle (lower bound), no late Direct leg started.
    while called.elapsed() < settle + ms(500) {
        tokio::time::sleep(ms(50)).await;
    }
    assert_eq!(rec.count(starting(StreamKind::Direct)), 1, "{:#?}", rec.0.lock().unwrap());
    assert_eq!(rec.count(starting(StreamKind::Mjpeg)), 1);
    assert_eq!(rec.count(failed), 0, "{:#?}", rec.0.lock().unwrap());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_double_reset_restarts_once() {
    let (f, ep, pin) = common::start(Default::default()).await;
    let config = SessionConfig {
        timing: Timing { streamer_reset_settle: ms(500), ..common::fast() },
        ..with_mode(&ep, &pin, StreamMode::Direct)
    };
    let settle = config.timing.streamer_reset_settle;
    let (h, rec, _sink) = spawn(config);
    rec.wait_for(active(StreamKind::Direct), secs(5)).await;
    let first = reset_streamer(&h);
    // Taken before the second reset, so the settle that counts runs from after it.
    let called = std::time::Instant::now();
    let second = reset_streamer(&h);
    for rx in [first, second] {
        let r = tokio::time::timeout(secs(5), rx).await.unwrap().unwrap();
        assert!(r.is_ok(), "{r:?}");
    }
    rec.wait_for_count(active(StreamKind::Direct), 2, secs(5)).await;
    assert!(called.elapsed() >= settle, "restarted too early: {:?}", called.elapsed());
    // Past another settle, still only one new leg.
    let seen = std::time::Instant::now();
    while seen.elapsed() < settle + ms(500) {
        tokio::time::sleep(ms(50)).await;
    }
    assert_eq!(rec.count(starting(StreamKind::Direct)), 2, "{:#?}", rec.0.lock().unwrap());
    assert_eq!(rec.count(failed), 0, "{:#?}", rec.0.lock().unwrap());
    let posts = f.device_requests().iter().filter(|r| r.1 == "/api/streamer/reset").count();
    assert_eq!(posts, 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_viewer_that_fell_behind_gets_a_keyframe() {
    let (f, ep, pin) = common::start(Default::default()).await;
    let (_h, rec, sink) = spawn(cfg(&ep, &pin, admin()));
    rec.wait_for(active(StreamKind::Direct), secs(5)).await;
    let leg = legs(&rec, StreamKind::Direct)[0];
    let before = f.keyframe_requests();
    sink.behind_leg(LegId::for_test(u64::MAX));
    tokio::time::sleep(ms(200)).await;
    assert_eq!(f.keyframe_requests(), before, "another leg's report counts for nothing");
    sink.behind_leg(leg);
    // Well before the nudge that a silent stream gets.
    wait_until(|| f.keyframe_requests() == before + 1, ms(300)).await;
    assert_eq!(rec.count(failed), 0);
}

fn connecting(e: &SessionEvent) -> bool {
    *e == SessionEvent::Status(SessionStatus::Connecting)
}

fn any_starting(e: &SessionEvent) -> bool {
    matches!(e, SessionEvent::StreamStarting { .. })
}

#[tokio::test(flavor = "multi_thread")]
async fn a_paused_session_stops_the_stream_and_keeps_input() {
    for (mode, kind) in [(StreamMode::Direct, StreamKind::Direct), (StreamMode::Mjpeg, StreamKind::Mjpeg)] {
        let (f, ep, pin) = common::start(Default::default()).await;
        let (h, rec, _sink) = spawn(with_mode(&ep, &pin, mode));
        rec.wait_for(active(kind), secs(5)).await;
        rec.wait_for(live, secs(5)).await;
        assert_eq!(f.media_clients() + f.mjpeg_clients(), 1);
        h.set_paused(true);
        wait_until(|| f.media_clients() + f.mjpeg_clients() == 0, secs(2)).await;
        // Past every stream timeout: nothing may start, fail or be reported.
        tokio::time::sleep(ms(900)).await;
        assert_eq!(rec.count(any_starting), 1, "{kind:?}");
        h.send(InputEvent::Key { code: "KeyA", pressed: true });
        wait_until(|| !f.input_messages().is_empty(), secs(2)).await;
        h.set_paused(false);
        rec.wait_for_count(active(kind), 2, secs(2)).await;
        assert_eq!(f.media_clients() + f.mjpeg_clients(), 1);
        // The picture never counts as gone meanwhile, so nothing covers it.
        assert_eq!((rec.count(connecting), rec.count(live), rec.count(failed)), (1, 1, 0), "{kind:?}");
        assert_eq!(f.ws_queries().len(), 1, "one input connection throughout");
        assert_eq!(f.login_attempts(), 1);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_paused_session_stays_paused_across_a_reconnect() {
    let (f, ep, pin) = common::start(Default::default()).await;
    let (h, rec, _sink) = spawn(cfg(&ep, &pin, admin()));
    rec.wait_for(live, secs(5)).await;
    h.set_paused(true);
    wait_until(|| f.media_clients() == 0, secs(2)).await;
    f.drop_connections();
    rec.wait_for(|e| matches!(e, SessionEvent::Status(SessionStatus::Reconnecting { .. })), secs(5)).await;
    rec.wait_for_count(live, 2, secs(5)).await;
    tokio::time::sleep(ms(700)).await;
    assert_eq!((f.media_clients(), rec.count(any_starting)), (0, 1));
    h.set_paused(false);
    rec.wait_for_count(active(StreamKind::Direct), 2, secs(2)).await;
    assert_eq!(rec.count(failed), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn pausing_before_the_connection_is_up_counts() {
    let opts = FakeOptions { ws_delay: ms(200), ..Default::default() };
    let (f, ep, pin) = common::start(opts).await;
    let (h, rec, _sink) = spawn(cfg(&ep, &pin, admin()));
    h.set_paused(true);
    rec.wait_for(|e| matches!(e, SessionEvent::DeviceOnline(true)), secs(5)).await;
    tokio::time::sleep(ms(300)).await;
    assert_eq!(f.media_clients(), 0);
    h.set_paused(false);
    rec.wait_for(active(StreamKind::Direct), secs(2)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stream_chosen_while_paused_starts_later() {
    let (f, ep, pin) = common::start(Default::default()).await;
    let (h, rec, _sink) = spawn(cfg(&ep, &pin, admin()));
    rec.wait_for(active(StreamKind::Direct), secs(5)).await;
    h.set_paused(true);
    h.set_stream(StreamMode::Mjpeg);
    tokio::time::sleep(ms(300)).await;
    assert_eq!((f.media_clients(), f.mjpeg_clients()), (0, 0));
    h.set_paused(false);
    rec.wait_for(active(StreamKind::Mjpeg), secs(2)).await;
    assert_eq!(rec.count(starting(StreamKind::Direct)), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_stream_after_a_pause_still_shows() {
    let (f, ep, pin) = common::start(Default::default()).await;
    let (h, rec, _sink) = spawn(with_mode(&ep, &pin, StreamMode::Direct));
    rec.wait_for(live, secs(5)).await;
    h.set_paused(true);
    wait_until(|| f.media_clients() == 0, secs(2)).await;
    f.set_paused(true);
    h.set_paused(false);
    // No frame comes (500 ms in `fast()`): that is a failure, and the status says the picture is gone.
    rec.wait_for(failed, secs(2)).await;
    rec.wait_for_count(connecting, 2, secs(2)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn webrtc_goes_on_while_paused() {
    let (f, ep, pin) = common::start(Default::default()).await;
    let (h, rec, _sink) = spawn(unanswered(with_mode(&ep, &pin, StreamMode::WebRtc)));
    webrtc_leg(&rec, 1).await;
    h.set_paused(true);
    tokio::time::sleep(ms(300)).await;
    h.set_paused(false);
    tokio::time::sleep(ms(300)).await;
    // It may be playing sound.
    assert_eq!((f.janus_sessions(), rec.count(any_starting)), (1, 1));
}
