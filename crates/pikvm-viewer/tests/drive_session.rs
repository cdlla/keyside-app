//! The Drive menu's flow against the fake, through a running session: the calls the Mass storage dialog makes, and
//! what the Drive rules make of the `msd` states the session reports back (Task 10's smoke, as a test: ruling R14).

use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use bytes::Bytes;
use fake_kvmd::{FakeKvmd, FakeOptions};
use kvmd_client::Error;
use kvmd_client::auth::{Credentials, Password};
use kvmd_client::device::{DeviceCall, MsdParams};
use kvmd_client::media::FrameSink;
use kvmd_client::proto::device::MsdState;
use kvmd_client::session::{SessionConfig, SessionEvent, SessionHandle, spawn_session};
use kvmd_client::stream::{FrameKind, LocalSupport, StreamMode};
use kvmd_client::timing::Timing;
use kvmd_client::tls::{Endpoint, Fingerprint};
use pikvm_viewer::ui::device::{can_remove, drive_status, msd_controls, needs_disconnect_confirm};
use pikvm_viewer::ui::drive::image_choices;

struct NoFrames;

impl FrameSink for NoFrames {
    fn frame(&mut self, _kind: FrameKind, _data: Bytes) {}
}

const WAIT: Duration = Duration::from_secs(5);

/// The latest `msd` state the session reported.
#[derive(Clone, Default)]
struct LastMsd(Arc<Mutex<Option<MsdState>>>);

impl LastMsd {
    /// Waits until the latest state satisfies `pred`, and returns it.
    fn wait(&self, what: &str, pred: impl Fn(&MsdState) -> bool) -> MsdState {
        let start = Instant::now();
        loop {
            if let Some(m) = self.0.lock().unwrap().as_ref().filter(|m| pred(m)) {
                return m.clone();
            }
            assert!(start.elapsed() < WAIT, "no msd state with {what}; last: {:#?}", self.0.lock().unwrap());
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

fn call(h: &SessionHandle, c: DeviceCall) -> Result<(), Error> {
    let (tx, rx) = mpsc::channel();
    h.device_call(
        c,
        Box::new(move |r| {
            let _ = tx.send(r);
        }),
    );
    rx.recv_timeout(WAIT).expect("the call answers")
}

#[test]
fn drive_flow_against_fake() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let fake = rt.block_on(FakeKvmd::start(FakeOptions::default())).unwrap();
    let cfg = SessionConfig {
        endpoint: Endpoint::new("127.0.0.1", fake.addr().port()),
        pin: Fingerprint(fake.fingerprint()),
        credentials: Credentials { user: "admin".into(), password: Password::new("admin".into()), totp: None },
        timing: Timing::default(),
        stream: StreamMode::Auto,
        local: LocalSupport { webrtc: false, mjpeg: true },
        audio: false,
    };
    let last = LastMsd::default();
    let seen = last.0.clone();
    let h = spawn_session(
        rt.handle(),
        cfg,
        Box::new(NoFrames),
        Box::new(move |e| {
            if let SessionEvent::Msd(m) = e {
                *seen.lock().unwrap() = Some(m);
            }
        }),
    );

    let m = last.wait("both images", |m| m.storage.as_ref().is_some_and(|s| s.images.len() == 2));
    let names: Vec<String> = image_choices(&m).into_iter().map(|(v, _)| v).collect();
    assert_eq!(names, ["", "debian.iso", "static.img"]);
    assert!(!can_remove(&m, "static.img"), "static.img has no Remove button");

    // Select debian.iso as a CD-ROM, as the Image and Mode rows do.
    let select = MsdParams { image: Some("debian.iso".into()), ..MsdParams::default() };
    call(&h, DeviceCall::MsdSetParams(select)).unwrap();
    call(&h, DeviceCall::MsdSetParams(MsdParams { cdrom: Some(true), ..MsdParams::default() })).unwrap();
    let m = last.wait("debian.iso as a CD-ROM", |m| drive_status(m) == "debian.iso · CD-ROM · not connected");
    let c = msd_controls(&m, true, false);
    assert!(c.can_connect && c.can_select && !c.can_disconnect);

    // Connect, as Drive → Connect to remote machine does.
    call(&h, DeviceCall::MsdSetConnected(true)).unwrap();
    let m = last.wait("connected", |m| drive_status(m) == "debian.iso · CD-ROM · connected");
    let c = msd_controls(&m, true, false);
    assert!(c.can_disconnect && !c.can_select && !c.can_connect);
    assert!(!needs_disconnect_confirm(&m), "a CD-ROM disconnects at once");
    assert!(!can_remove(&m, "debian.iso"), "connected");

    // Disconnect, then remove debian.iso.
    call(&h, DeviceCall::MsdSetConnected(false)).unwrap();
    let m = last.wait("disconnected", |m| drive_status(m) == "debian.iso · CD-ROM · not connected");
    assert!(can_remove(&m, "debian.iso"));
    call(&h, DeviceCall::MsdRemove("debian.iso".into())).unwrap();
    let m = last.wait("debian.iso gone", |m| m.storage.as_ref().is_some_and(|s| s.images.len() == 1));
    let names: Vec<String> = image_choices(&m).into_iter().map(|(v, _)| v).collect();
    assert_eq!(names, ["", "static.img"]);

    // static.img as a read-write flash drive: disconnecting it asks first.
    let flash = MsdParams { image: Some("static.img".into()), cdrom: Some(false), rw: Some(true) };
    call(&h, DeviceCall::MsdSetParams(flash)).unwrap();
    call(&h, DeviceCall::MsdSetConnected(true)).unwrap();
    let m = last.wait("static.img rw", |m| drive_status(m) == "static.img · Flash · read-write · connected");
    assert!(needs_disconnect_confirm(&m));
    call(&h, DeviceCall::MsdSetConnected(false)).unwrap();

    rt.block_on(h.shutdown());
    drop(fake);
}
