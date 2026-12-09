//! The Drive menu's flow against the fake, through a running session: the calls the Mass storage dialog makes, and
//! what the Drive rules make of the `msd` states the session reports back (Tasks 10 and 11's smoke, as tests:
//! ruling R14).

use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use bytes::Bytes;
use fake_kvmd::{FakeKvmd, FakeOptions};
use kvmd_client::Error;
use kvmd_client::auth::{Credentials, Password};
use kvmd_client::device::{DeviceCall, MsdParams, UploadRequest};
use kvmd_client::media::FrameSink;
use kvmd_client::proto::device::MsdState;
use kvmd_client::session::{SessionConfig, SessionEvent, SessionHandle, UploadCancel, spawn_session};
use kvmd_client::stream::{FrameKind, LocalSupport, StreamMode};
use kvmd_client::timing::Timing;
use kvmd_client::tls::{Endpoint, Fingerprint};
use pikvm_desktop_viewer::ui::device::{
    OTHER_UPLOAD, UploadProblem, can_remove, drive_status, msd_controls, needs_disconnect_confirm, upload_check,
};
use pikvm_desktop_viewer::ui::drive::image_choices;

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

/// A session against `fake` that keeps its latest `msd` state in the returned `LastMsd`.
fn session(rt: &tokio::runtime::Runtime, fake: &FakeKvmd) -> (SessionHandle, LastMsd) {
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
    (h, last)
}

#[test]
fn drive_flow_against_fake() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let fake = rt.block_on(FakeKvmd::start(FakeOptions::default())).unwrap();
    let (h, last) = session(&rt, &fake);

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

/// A sparse file of `len` bytes in its own temporary directory.
fn sparse_file(tag: &str, len: u64) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("pikvm-desktop-viewer-upload-{tag}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(format!("{tag}.iso"));
    std::fs::File::create(&path).unwrap().set_len(len).unwrap();
    path
}

/// Starts uploading `path` as `name`; the outcome arrives on the returned receiver.
fn upload(h: &SessionHandle, path: &std::path::Path, name: &str) -> (UploadCancel, mpsc::Receiver<Result<(), Error>>) {
    let (tx, rx) = mpsc::channel();
    let req = UploadRequest { path: path.to_owned(), name: name.into() };
    let cancel = h.upload_image(
        req,
        Arc::new(|_, _| {}),
        Box::new(move |r| {
            let _ = tx.send(r);
        }),
    );
    (cancel, rx)
}

/// The upload pre-checks and the Drive rules against the `msd` states of a real (fake) upload: while it runs, another
/// client sees "Another upload is in progress"; a cancelled upload leaves no image; a finished one is then "already
/// on the PiKVM".
#[test]
fn upload_flow_against_fake() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let opts = FakeOptions { msd_write_delay: Duration::from_millis(5), ..FakeOptions::default() };
    let fake = rt.block_on(FakeKvmd::start(opts)).unwrap();
    let (h, last) = session(&rt, &fake);

    let m = last.wait("storage", |m| m.storage.is_some());
    let big = sparse_file("big", 64 * 1024 * 1024);
    let name = upload_check(&m, true, false, "big.iso", 64 * 1024 * 1024).expect("big.iso can be uploaded");
    let (cancel, done) = upload(&h, &big, &name);

    let m = last.wait("the upload", |m| m.storage.as_ref().is_some_and(|s| s.uploading.is_some()));
    assert!(drive_status(&m).starts_with("Uploading big.iso "), "{}", drive_status(&m));
    assert!(m.busy, "kvmd reports busy for the whole upload");
    // Another client of the same PiKVM:
    assert_eq!(upload_check(&m, true, false, "other.iso", 1), Err(UploadProblem::OtherUpload));
    let other = msd_controls(&m, true, false);
    assert!(!other.can_upload);
    assert_eq!(other.busy_reason, Some(OTHER_UPLOAD));
    // This app, while its own upload runs:
    assert_eq!(upload_check(&m, true, true, "other.iso", 1), Err(UploadProblem::OtherUpload));
    assert_eq!(msd_controls(&m, true, true).busy_reason, None);

    cancel.cancel();
    assert!(matches!(done.recv_timeout(WAIT), Ok(Err(Error::Cancelled))));
    let m = last.wait("the upload's end", |m| m.storage.as_ref().is_some_and(|s| s.uploading.is_none()));
    assert!(!m.busy);
    assert!(!m.storage.as_ref().unwrap().images.contains_key("big.iso"), "the partial image is removed");
    assert!(msd_controls(&m, true, false).can_upload);

    let small = sparse_file("small", 64 * 1024);
    let name = upload_check(&m, true, false, " small.iso", 64 * 1024).expect("small.iso can be uploaded");
    let (_cancel, done) = upload(&h, &small, &name);
    done.recv_timeout(WAIT).expect("the upload answers").expect("the upload succeeds");
    // The image is listed (incomplete) from the upload's start, and kvmd's reply can come before the event that
    // ends the upload: wait for the ended state.
    let m = last.wait("small.iso complete", |m| {
        m.storage
            .as_ref()
            .is_some_and(|s| s.uploading.is_none() && s.images.get("small.iso").is_some_and(|i| i.complete))
    });
    assert_eq!(upload_check(&m, true, false, "small.iso", 1), Err(UploadProblem::Exists("small.iso".into())));
    assert!(!m.storage.as_ref().unwrap().images["small.iso"].writable, "kvmd never makes an .iso writable");

    for p in [big, small] {
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
    }
    rt.block_on(h.shutdown());
    drop(fake);
}
