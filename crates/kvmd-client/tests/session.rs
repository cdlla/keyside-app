mod common;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use common::{admin, ms, secs};
use fake_kvmd::FakeOptions;
use kvmd_client::auth::{Credentials, Password};
use kvmd_client::hid::event::InputEvent;
use kvmd_client::media::FrameSink;
use kvmd_client::session::{SessionConfig, SessionEvent, SessionStatus, backoff_delay, spawn_session};
use kvmd_client::stream::FrameKind;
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

struct NullSink;
impl FrameSink for NullSink {
    fn frame(&mut self, _kind: FrameKind, _data: Bytes) {}
}

fn cfg(ep: &Endpoint, pin: &Fingerprint, creds: Credentials) -> SessionConfig {
    SessionConfig { endpoint: ep.clone(), pin: *pin, credentials: creds, timing: common::fast() }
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
    let rec = Recorder::new();
    let h = spawn_session(&Handle::current(), cfg(&ep, &pin, admin()), Box::new(NullSink), rec.callback());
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
    let rec = Recorder::new();
    let _h = spawn_session(&Handle::current(), cfg(&ep, &pin, admin()), Box::new(NullSink), rec.callback());
    rec.wait_for(live, secs(5)).await;
    f.drop_connections();
    rec.wait_for(|e| matches!(e, SessionEvent::Status(SessionStatus::Reconnecting { attempt: 1, .. })), secs(5)).await;
    rec.wait_for_count(live, 2, secs(5)).await;
    assert_eq!(f.login_attempts(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn relogs_in_when_token_revoked() {
    let (f, ep, pin) = common::start(Default::default()).await;
    let rec = Recorder::new();
    let _h = spawn_session(&Handle::current(), cfg(&ep, &pin, admin()), Box::new(NullSink), rec.callback());
    rec.wait_for(live, secs(5)).await;
    f.revoke_tokens();
    f.drop_connections();
    rec.wait_for_count(live, 2, secs(5)).await;
    assert_eq!(f.login_attempts(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn stops_on_login_refused() {
    let (f, ep, pin) = common::start(Default::default()).await;
    let rec = Recorder::new();
    let creds = Credentials { password: Password::new("nope".into()), ..admin() };
    let _h = spawn_session(&Handle::current(), cfg(&ep, &pin, creds), Box::new(NullSink), rec.callback());
    rec.wait_for(|e| *e == SessionEvent::Status(SessionStatus::LoginRefused), secs(5)).await;
    tokio::time::sleep(ms(300)).await;
    assert_eq!(f.login_attempts(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn stops_on_certificate_change() {
    let (f, ep, _pin) = common::start(Default::default()).await;
    let rec = Recorder::new();
    let _h =
        spawn_session(&Handle::current(), cfg(&ep, &Fingerprint([0; 32]), admin()), Box::new(NullSink), rec.callback());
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
    let rec = Recorder::new();
    let _h = spawn_session(&Handle::current(), cfg(&ep, &pin, admin()), Box::new(NullSink), rec.callback());
    rec.wait_for(live, secs(5)).await;
    f.set_source_online(false);
    rec.wait_for(|e| *e == SessionEvent::Status(SessionStatus::NoSignal), secs(2)).await;
    f.set_source_online(true);
    rec.wait_for_count(live, 2, secs(2)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn fails_without_h264() {
    let (_f, ep, pin) = common::start(FakeOptions { offer_h264: false, ..Default::default() }).await;
    let rec = Recorder::new();
    let _h = spawn_session(&Handle::current(), cfg(&ep, &pin, admin()), Box::new(NullSink), rec.callback());
    rec.wait_for(
        |e| {
            *e == SessionEvent::Status(SessionStatus::Failed(
                "This PiKVM offers no H.264 stream. Direct H.264 needs a recent kvmd with H.264 enabled.".into(),
            ))
        },
        secs(5),
    )
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn retries_with_backoff_while_unreachable() {
    let ep = Endpoint::new("127.0.0.1", closed_port().port());
    let rec = Recorder::new();
    let _h =
        spawn_session(&Handle::current(), cfg(&ep, &Fingerprint([0; 32]), admin()), Box::new(NullSink), rec.callback());
    for (a, d) in [(1, 20), (2, 40), (3, 80)] {
        rec.wait_for(|e| *e == SessionEvent::Status(SessionStatus::Reconnecting { attempt: a, delay: ms(d) }), secs(3))
            .await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn reconnect_now_skips_backoff() {
    let ep = Endpoint::new("127.0.0.1", closed_port().port());
    let rec = Recorder::new();
    let config = SessionConfig {
        timing: Timing { backoff_unit: secs(10), ..common::fast() },
        ..cfg(&ep, &Fingerprint([0; 32]), admin())
    };
    let h = spawn_session(&Handle::current(), config, Box::new(NullSink), rec.callback());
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
    let rec = Recorder::new();
    let h = spawn_session(&Handle::current(), cfg(&ep, &pin, admin()), Box::new(NullSink), rec.callback());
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
    let rec = Recorder::new();
    let h = spawn_session(&Handle::current(), cfg(&ep, &pin, admin()), Box::new(NullSink), rec.callback());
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

    let rec = Recorder::new();
    let h = spawn_session(&Handle::current(), cfg(&ep, &pin, admin()), Box::new(NullSink), rec.callback());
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
