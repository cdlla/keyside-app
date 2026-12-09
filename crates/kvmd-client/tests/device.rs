//! Device state events and device calls through a running session, against the fake.

mod common;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::{ReportingSink, admin, ms, secs};
use fake_kvmd::{FakeKvmd, FakeOptions};
use kvmd_client::Error;
use kvmd_client::device::{AtxButton, DeviceCall, MsdParams, PowerAction};
use kvmd_client::proto::device::StreamerParams;
use kvmd_client::session::{SessionConfig, SessionEvent, SessionHandle, SessionStatus, spawn_session};
use kvmd_client::stream::{LocalSupport, StreamMode};
use kvmd_client::timing::Timing;
use kvmd_client::tls::{Endpoint, Fingerprint};
use tokio::runtime::Handle;
use tokio::sync::oneshot;

#[derive(Clone, Default)]
struct Recorder(Arc<Mutex<Vec<SessionEvent>>>);

impl Recorder {
    fn count(&self, pred: impl Fn(&SessionEvent) -> bool) -> usize {
        self.0.lock().unwrap().iter().filter(|e| pred(e)).count()
    }

    fn len(&self) -> usize {
        self.0.lock().unwrap().len()
    }

    /// Waits for an event matching `pred` among those from index `from` on, and returns its index.
    async fn wait_from(&self, from: usize, pred: impl Fn(&SessionEvent) -> bool, timeout: Duration) -> usize {
        let start = std::time::Instant::now();
        loop {
            if let Some(i) = self.0.lock().unwrap().iter().skip(from).position(&pred) {
                return from + i;
            }
            if start.elapsed() > timeout {
                panic!("no matching event within {timeout:?}; seen: {:#?}", self.0.lock().unwrap());
            }
            tokio::time::sleep(ms(10)).await;
        }
    }

    async fn wait_for(&self, pred: impl Fn(&SessionEvent) -> bool, timeout: Duration) -> usize {
        self.wait_from(0, pred, timeout).await
    }

    fn get(&self, i: usize) -> SessionEvent {
        self.0.lock().unwrap()[i].clone()
    }
}

fn cfg(ep: &Endpoint, pin: &Fingerprint) -> SessionConfig {
    SessionConfig {
        endpoint: ep.clone(),
        pin: *pin,
        credentials: admin(),
        timing: common::fast(),
        stream: StreamMode::Auto,
        local: LocalSupport { webrtc: false, mjpeg: true },
        audio: false,
    }
}

fn spawn(config: SessionConfig) -> (SessionHandle, Recorder) {
    let rec = Recorder::default();
    let sink = ReportingSink::default();
    let (seen, tag) = (rec.0.clone(), sink.clone());
    let on_event = Box::new(move |e: SessionEvent| {
        if let SessionEvent::StreamStarting { leg, .. } = e {
            tag.set_leg(leg);
        }
        seen.lock().unwrap().push(e);
    });
    let h = spawn_session(&Handle::current(), config, sink.boxed(), on_event);
    sink.attach(&h);
    (h, rec)
}

async fn start(opts: FakeOptions) -> (FakeKvmd, SessionHandle, Recorder) {
    let (fake, ep, pin) = common::start(opts).await;
    let (h, rec) = spawn(cfg(&ep, &pin));
    rec.wait_for(|e| *e == SessionEvent::DeviceOnline(true), secs(5)).await;
    (fake, h, rec)
}

/// Calls `device_call` and returns the receiver for the result passed to `done`.
fn call(h: &SessionHandle, c: DeviceCall) -> oneshot::Receiver<Result<(), Error>> {
    let (tx, rx) = oneshot::channel();
    h.device_call(
        c,
        Box::new(move |r| {
            let _ = tx.send(r);
        }),
    );
    rx
}

async fn call_ok(h: &SessionHandle, c: DeviceCall) -> Result<(), Error> {
    tokio::time::timeout(secs(5), call(h, c)).await.expect("done in time").expect("done called")
}

fn closed_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

fn is_atx(e: &SessionEvent) -> bool {
    matches!(e, SessionEvent::Atx(_))
}

fn is_msd(e: &SessionEvent) -> bool {
    matches!(e, SessionEvent::Msd(_))
}

fn is_gpio(e: &SessionEvent) -> bool {
    matches!(e, SessionEvent::Gpio(_))
}

#[tokio::test(flavor = "multi_thread")]
async fn session_emits_device_state_and_online() {
    let (fake, _h, rec) = start(Default::default()).await;
    rec.wait_for(|e| matches!(e, SessionEvent::Atx(a) if a.enabled), secs(2)).await;
    rec.wait_for(
        |e| {
            matches!(e, SessionEvent::Msd(m)
                if m.enabled && m.storage.as_ref().is_some_and(|s| s.images.len() == 2))
        },
        secs(2),
    )
    .await;
    // Ruling R5: the fake's table has a relay row, a separator, a led row and a button row.
    rec.wait_for(|e| matches!(e, SessionEvent::Gpio(g) if g.model.table.len() == 4), secs(2)).await;
    rec.wait_for(|e| matches!(e, SessionEvent::StreamerSettings(s) if s.params.quality == Some(80)), secs(2)).await;
    assert_eq!(rec.count(|e| *e == SessionEvent::DeviceOnline(true)), 1);
    assert_eq!(rec.count(|e| *e == SessionEvent::DeviceOnline(false)), 0);

    let mark = rec.len();
    fake.drop_connections();
    let off = rec.wait_from(mark, |e| *e == SessionEvent::DeviceOnline(false), secs(3)).await;
    // Back online after the reconnect.
    rec.wait_from(off, |e| *e == SessionEvent::DeviceOnline(true), secs(5)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn device_without_loop_goes_online_on_its_state() {
    // A kvmd-compatible device that never sends `loop` (spec section 10: NanoKVM's events are unconfirmed).
    let (_fake, _h, rec) = start(FakeOptions { ws_loop: false, ..Default::default() }).await;
    let online = rec.wait_for(|e| *e == SessionEvent::DeviceOnline(true), secs(1)).await;
    let state = rec.wait_for(|e| matches!(e, SessionEvent::Hid(_)), secs(2)).await;
    assert!(online < state, "online before the state it brings");
    tokio::time::sleep(ms(200)).await;
    assert_eq!(rec.count(|e| *e == SessionEvent::DeviceOnline(true)), 1, "once per connection");
}

#[tokio::test(flavor = "multi_thread")]
async fn streamer_settings_emitted_only_on_change() {
    let (fake, h, rec) = start(Default::default()).await;
    rec.wait_for(|e| matches!(e, SessionEvent::StreamerSettings(_)), secs(2)).await;
    tokio::time::sleep(ms(300)).await;
    let n = rec.count(|e| matches!(e, SessionEvent::StreamerSettings(_)));
    fake.set_source_online(false);
    fake.set_source_online(true);
    tokio::time::sleep(ms(300)).await;
    assert_eq!(
        rec.count(|e| matches!(e, SessionEvent::StreamerSettings(_))),
        n,
        "signal changes carry no settings change"
    );

    let params = StreamerParams { quality: Some(50), ..Default::default() };
    let r = call_ok(&h, DeviceCall::StreamerSetParams(params)).await;
    assert!(r.is_ok(), "{r:?}");
    rec.wait_for(|e| matches!(e, SessionEvent::StreamerSettings(s) if s.params.quality == Some(50)), secs(2)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn streamer_resolution_round_trip() {
    let (_fake, h, rec) = start(FakeOptions { streamer_resolution: true, ..Default::default() }).await;
    let i = rec.wait_for(|e| matches!(e, SessionEvent::StreamerSettings(_)), secs(2)).await;
    let SessionEvent::StreamerSettings(s) = rec.get(i) else { unreachable!() };
    assert!(s.features.resolution);
    assert_eq!(s.limits.available_resolutions, ["640x480", "1280x720", "1920x1080"]);
    assert_eq!(s.params.resolution.as_deref(), Some("1280x720"));
    let params = StreamerParams { resolution: Some("1920x1080".into()), ..Default::default() };
    call_ok(&h, DeviceCall::StreamerSetParams(params)).await.unwrap();
    rec.wait_for(
        |e| matches!(e, SessionEvent::StreamerSettings(s) if s.params.resolution.as_deref() == Some("1920x1080")),
        secs(2),
    )
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn device_call_reaches_fake_with_cookie() {
    let (fake, h, rec) = start(Default::default()).await;
    rec.wait_for(|e| matches!(e, SessionEvent::Atx(a) if !a.power_led), secs(2)).await;
    let mark = rec.len();
    let r = call_ok(&h, DeviceCall::AtxPower(PowerAction::On)).await;
    assert!(r.is_ok(), "{r:?}");
    assert_eq!(
        fake.device_requests().last().cloned(),
        Some(("POST".to_string(), "/api/atx/power?action=on".to_string()))
    );
    rec.wait_from(mark, |e| matches!(e, SessionEvent::Atx(a) if a.power_led), secs(2)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn device_call_errors_map() {
    let (fake, h, _rec) = start(Default::default()).await;
    let r = call_ok(&h, DeviceCall::MsdRemove("static.img".into())).await;
    assert!(matches!(&r, Err(Error::Refused(m)) if m == "This image can't be removed"), "{r:?}");

    fake.set_atx_busy(true);
    let r = call_ok(&h, DeviceCall::AtxClick(AtxButton::Reset)).await;
    assert!(matches!(r, Err(Error::Busy)), "{r:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn msd_reset_disconnects_and_maps_errors() {
    let (fake, h, rec) = start(Default::default()).await;
    for c in [
        DeviceCall::MsdSetParams(MsdParams { image: Some("static.img".into()), ..Default::default() }),
        DeviceCall::MsdSetConnected(true),
    ] {
        let r = call_ok(&h, c).await;
        assert!(r.is_ok(), "{r:?}");
    }
    assert_eq!(fake.msd_drive()["connected"], true);
    let mark = rec.len();
    let r = call_ok(&h, DeviceCall::MsdReset).await;
    assert!(r.is_ok(), "{r:?}");
    assert_eq!(fake.device_requests().last().cloned(), Some(("POST".to_string(), "/api/msd/reset".to_string())));
    rec.wait_from(
        mark,
        // Like kvmd, the selected image stays; only the connection goes.
        |e| matches!(e, SessionEvent::Msd(m) if m.drive.as_ref().is_some_and(|d| d.image.is_some() && !d.connected)),
        secs(5),
    )
    .await;
    // "Reset during an upload gives Busy" is covered deterministically by the fake's `msd_reset` unit test.

    let (_fake, h, _rec) = start(FakeOptions { msd: false, ..Default::default() }).await;
    let r = call_ok(&h, DeviceCall::MsdReset).await;
    assert!(matches!(&r, Err(Error::Refused(m)) if m == "MSD is disabled"), "{r:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn streamer_reset_is_recorded() {
    let (fake, h, _rec) = start(Default::default()).await;
    let r = call_ok(&h, DeviceCall::StreamerReset).await;
    assert!(r.is_ok(), "{r:?}");
    assert!(fake.device_requests().contains(&("POST".to_string(), "/api/streamer/reset".to_string())));
}

#[tokio::test(flavor = "multi_thread")]
async fn device_call_while_disconnected_fails_at_once() {
    let ep = Endpoint::new("127.0.0.1", closed_port());
    let config = SessionConfig {
        timing: Timing { backoff_unit: secs(30), ..common::fast() },
        ..cfg(&ep, &Fingerprint([0; 32]))
    };
    let (h, rec) = spawn(config);
    rec.wait_for(|e| matches!(e, SessionEvent::Status(SessionStatus::Reconnecting { .. })), secs(3)).await;
    let r = tokio::time::timeout(ms(100), call(&h, DeviceCall::HidReset)).await.expect("at once").unwrap();
    assert!(matches!(r, Err(Error::Unreachable(_))), "{r:?}");

    // Ruling R6: a call queued just before shutdown is answered exactly once.
    let calls = Arc::new(AtomicUsize::new(0));
    let (tx, rx) = oneshot::channel();
    let counted = calls.clone();
    h.device_call(
        DeviceCall::HidReset,
        Box::new(move |r| {
            counted.fetch_add(1, Ordering::SeqCst);
            let _ = tx.send(r);
        }),
    );
    h.shutdown().await;
    let r = tokio::time::timeout(secs(1), rx).await.unwrap().expect("done must be called");
    assert!(matches!(r, Err(Error::Unreachable(_))), "{r:?}");
    tokio::time::sleep(ms(100)).await;
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn msd_partial_diff_through_session() {
    let (fake, _h, rec) = start(Default::default()).await;
    rec.wait_for(
        |e| matches!(e, SessionEvent::Msd(m) if m.storage.as_ref().is_some_and(|s| !s.images.is_empty())),
        secs(2),
    )
    .await;
    let mark = rec.len();
    fake.send_event(r#"{"event_type":"msd","event":{"storage":{"images":{}}}}"#);
    let i = rec.wait_from(mark, is_msd, secs(2)).await;
    let SessionEvent::Msd(m) = rec.get(i) else { unreachable!() };
    assert!(m.enabled, "the rest of the state is kept");
    assert!(m.storage.as_ref().is_some_and(|s| s.images.is_empty()), "{m:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn minimal_device_sends_no_device_events_and_gets_no_requests() {
    let (fake, _h, rec) = start(FakeOptions { device_events: false, ..Default::default() }).await;
    tokio::time::sleep(secs(1)).await;
    assert_eq!(rec.count(|e| is_atx(e) || is_msd(e) || is_gpio(e)), 0);
    assert!(fake.device_requests().is_empty(), "{:?}", fake.device_requests());
}

fn scratch_dir() -> std::path::PathBuf {
    static N: AtomicUsize = AtomicUsize::new(0);
    let dir =
        std::env::temp_dir().join(format!("pikvm-snap-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn save(h: &SessionHandle, dest: std::path::PathBuf) -> oneshot::Receiver<Result<u64, Error>> {
    let (tx, rx) = oneshot::channel();
    h.save_snapshot(
        dest,
        Box::new(move |r| {
            let _ = tx.send(r);
        }),
    );
    rx
}

#[tokio::test(flavor = "multi_thread")]
async fn snapshot_saves_jpeg() {
    let (_fake, h, _rec) = start(Default::default()).await;
    let dir = scratch_dir();
    let dest = dir.join("shot.jpg");
    let n = tokio::time::timeout(secs(5), save(&h, dest.clone())).await.unwrap().unwrap().expect("saved");
    // Ruling R7: the fake serves its first sorted test JPEG.
    let want = std::fs::read(fake_kvmd::testdata("mjpeg/frame-00.jpg")).unwrap();
    let got = std::fs::read(&dest).unwrap();
    assert_eq!(&got[..2], &[0xFF, 0xD8]);
    assert_eq!(got.len(), want.len());
    assert_eq!(n, want.len() as u64);
    assert!(!kvmd_client::device::part_path(&dest).exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread")]
async fn snapshot_without_signal_is_unavailable() {
    let (fake, h, _rec) = start(Default::default()).await;
    fake.set_source_online(false);
    let dir = scratch_dir();
    let dest = dir.join("shot.jpg");
    let r = tokio::time::timeout(secs(5), save(&h, dest.clone())).await.unwrap().unwrap();
    assert!(matches!(r, Err(Error::Unavailable)), "{r:?}");
    assert!(!dest.exists());
    assert!(!kvmd_client::device::part_path(&dest).exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread")]
async fn snapshot_while_disconnected_fails_once() {
    let ep = Endpoint::new("127.0.0.1", closed_port());
    let config = SessionConfig {
        timing: Timing { backoff_unit: secs(30), ..common::fast() },
        ..cfg(&ep, &Fingerprint([0; 32]))
    };
    let (h, rec) = spawn(config);
    rec.wait_for(|e| matches!(e, SessionEvent::Status(SessionStatus::Reconnecting { .. })), secs(3)).await;
    let dest = scratch_dir().join("x.jpg");
    let r = tokio::time::timeout(ms(100), save(&h, dest)).await.expect("at once").unwrap();
    assert!(matches!(r, Err(Error::Unreachable(_))), "{r:?}");
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = calls.clone();
    h.save_snapshot(
        std::env::temp_dir().join("never.jpg"),
        Box::new(move |_| {
            counted.fetch_add(1, Ordering::SeqCst);
        }),
    );
    h.shutdown().await;
    tokio::time::sleep(ms(100)).await;
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}
