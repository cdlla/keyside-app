//! Streamed MSD image uploads through a running session, against the fake.

mod common;

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::{ReportingSink, admin, ms, secs, wait_until};
use fake_kvmd::{FakeKvmd, FakeOptions};
use kvmd_client::Error;
use kvmd_client::device::{DeviceCall, MsdParams, UploadProgress, UploadRequest};
use kvmd_client::session::{SessionConfig, SessionEvent, SessionHandle, SessionStatus, UploadCancel, spawn_session};
use kvmd_client::stream::{LocalSupport, StreamMode};
use kvmd_client::timing::Timing;
use kvmd_client::tls::{Endpoint, Fingerprint};
use sha2::{Digest, Sha256};
use tokio::runtime::Handle;
use tokio::sync::oneshot;

const MIB: u64 = 1024 * 1024;

#[derive(Clone, Default)]
struct Recorder(Arc<Mutex<Vec<SessionEvent>>>);

impl Recorder {
    async fn wait_for(&self, pred: impl Fn(&SessionEvent) -> bool, timeout: Duration) {
        let start = std::time::Instant::now();
        while !self.0.lock().unwrap().iter().any(&pred) {
            if start.elapsed() > timeout {
                panic!("no matching event within {timeout:?}");
            }
            tokio::time::sleep(ms(10)).await;
        }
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

/// A file of `len` bytes (sparse zeros) in its own scratch directory.
fn sparse_file(tag: &str, len: u64) -> PathBuf {
    static N: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "pikvm-upload-{tag}-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::SeqCst)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("image.img");
    std::fs::File::create(&path).unwrap().set_len(len).unwrap();
    path
}

fn remove_scratch(path: &std::path::Path) {
    if let Some(dir) = path.parent() {
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// Every progress callback, in order.
#[derive(Clone, Default)]
struct Progress(Arc<Mutex<Vec<(u64, u64)>>>);

impl Progress {
    fn callback(&self) -> UploadProgress {
        let calls = self.0.clone();
        Arc::new(move |sent, total| calls.lock().unwrap().push((sent, total)))
    }

    fn calls(&self) -> Vec<(u64, u64)> {
        self.0.lock().unwrap().clone()
    }

    async fn wait_first(&self) {
        wait_until(|| !self.0.lock().unwrap().is_empty(), secs(5)).await;
    }
}

fn upload(
    h: &SessionHandle,
    path: PathBuf,
    name: &str,
    progress: &Progress,
) -> (UploadCancel, oneshot::Receiver<Result<(), Error>>) {
    let (tx, rx) = oneshot::channel();
    let req = UploadRequest { path, name: name.into() };
    let cancel = h.upload_image(
        req,
        progress.callback(),
        Box::new(move |r| {
            let _ = tx.send(r);
        }),
    );
    (cancel, rx)
}

async fn outcome(rx: oneshot::Receiver<Result<(), Error>>, limit: Duration) -> Result<(), Error> {
    tokio::time::timeout(limit, rx).await.expect("done in time").expect("done called")
}

fn zeros_sha256(len: u64) -> [u8; 32] {
    let step = vec![0u8; MIB as usize];
    let mut h = Sha256::new();
    let mut left = len;
    while left > 0 {
        let n = left.min(MIB);
        h.update(&step[..n as usize]);
        left -= n;
    }
    h.finalize().into()
}

#[tokio::test(flavor = "multi_thread")]
async fn upload_large_sparse_file_streams_intact() {
    const SIZE: u64 = 64 * MIB;
    let (fake, h, rec) = start(Default::default()).await;
    let path = sparse_file("large", SIZE);
    let progress = Progress::default();
    // SHA-256 is slow in debug builds; the reference hash runs beside the upload.
    let want = tokio::task::spawn_blocking(|| zeros_sha256(SIZE));
    let started = std::time::Instant::now();
    let (_cancel, rx) = upload(&h, path.clone(), "big.img", &progress);
    let r = outcome(rx, secs(60)).await;
    let took = started.elapsed();
    remove_scratch(&path);
    r.expect("uploaded");
    eprintln!("64 MiB upload took {took:?}");

    let up = &fake.uploads()[0];
    assert_eq!((up.name.as_str(), up.size, up.written), ("big.img", SIZE, SIZE));
    assert!(up.complete && !up.removed, "{up:?}");
    assert_eq!(up.sha256, want.await.unwrap());

    let calls = progress.calls();
    assert!(calls.iter().any(|&(_, total)| total == SIZE), "{calls:?}");
    assert_eq!(calls.last(), Some(&(SIZE, SIZE)));
    assert_eq!(calls.iter().filter(|&&c| c == (SIZE, SIZE)).count(), 1, "{calls:?}");
    assert!(calls.iter().all(|&(sent, total)| sent <= total), "{calls:?}");

    // `activate=1` selected it.
    rec.wait_for(
        |e| {
            matches!(e, SessionEvent::Msd(m)
                if m.drive.as_ref().and_then(|d| d.image.as_ref()).is_some_and(|i| i.name == "big.img" && i.complete))
        },
        secs(2),
    )
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn upload_cancel_removes_partial_image() {
    // Ruling R9: 16 MiB at 20 ms per chunk runs well past the first progress tick.
    let (fake, h, _rec) = start(FakeOptions { msd_write_delay: ms(20), ..Default::default() }).await;
    let path = sparse_file("cancel", 16 * MIB);
    let progress = Progress::default();
    let (cancel, rx) = upload(&h, path.clone(), "partial.iso", &progress);
    progress.wait_first().await;
    cancel.cancel();
    let r = outcome(rx, secs(5)).await;
    assert!(matches!(r, Err(Error::Cancelled)), "{r:?}");
    wait_until(|| fake.uploads().first().is_some_and(|u| u.removed), secs(5)).await;
    let up = &fake.uploads()[0];
    assert!(!up.complete && up.written < up.size, "{up:?}");
    assert!(!fake.msd_images().contains(&"partial.iso".to_string()));
    remove_scratch(&path);
}

#[tokio::test(flavor = "multi_thread")]
async fn upload_existing_name_is_refused() {
    let (_fake, h, _rec) = start(Default::default()).await;
    // Ruling R10: a tiny file, so the whole body is written before the refusal arrives.
    let path = sparse_file("exists", 16);
    let (_cancel, rx) = upload(&h, path.clone(), "debian.iso", &Progress::default());
    let r = outcome(rx, secs(5)).await;
    remove_scratch(&path);
    assert!(matches!(&r, Err(Error::Refused(m)) if m == "This image is already exists"), "{r:?}");
}

async fn call_ok(h: &SessionHandle, c: DeviceCall) {
    let (tx, rx) = oneshot::channel();
    h.device_call(
        c,
        Box::new(move |r| {
            let _ = tx.send(r);
        }),
    );
    tokio::time::timeout(secs(5), rx).await.unwrap().unwrap().expect("call succeeds");
}

#[tokio::test(flavor = "multi_thread")]
async fn upload_while_drive_connected_is_refused() {
    let (_fake, h, _rec) = start(Default::default()).await;
    let select = MsdParams { image: Some("static.img".into()), ..Default::default() };
    call_ok(&h, DeviceCall::MsdSetParams(select)).await;
    call_ok(&h, DeviceCall::MsdSetConnected(true)).await;
    let path = sparse_file("connected", 16);
    let (_cancel, rx) = upload(&h, path.clone(), "new.img", &Progress::default());
    let r = outcome(rx, secs(5)).await;
    remove_scratch(&path);
    assert!(matches!(&r, Err(Error::Refused(m)) if m.contains("connected")), "{r:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn upload_file_shrinking_fails() {
    // Ruling R9: 16 MiB at 20 ms per chunk.
    let (fake, h, _rec) = start(FakeOptions { msd_write_delay: ms(20), ..Default::default() }).await;
    let path = sparse_file("shrink", 16 * MIB);
    let progress = Progress::default();
    let (_cancel, rx) = upload(&h, path.clone(), "shrinking.img", &progress);
    progress.wait_first().await;
    std::fs::OpenOptions::new().write(true).open(&path).unwrap().set_len(MIB).unwrap();
    let r = outcome(rx, secs(10)).await;
    assert!(matches!(&r, Err(Error::LocalFile(m)) if m == "the file changed while uploading"), "{r:?}");
    wait_until(|| fake.uploads().first().is_some_and(|u| u.removed), secs(5)).await;
    assert!(!fake.msd_images().contains(&"shrinking.img".to_string()));
    remove_scratch(&path);
}

#[tokio::test(flavor = "multi_thread")]
async fn upload_unreadable_file_reports_the_read_error() {
    let (_fake, h, _rec) = start(Default::default()).await;
    // A directory opens, has a size, and fails every read.
    let path = sparse_file("unreadable", 16);
    let dir = path.parent().unwrap().to_path_buf();
    let (_cancel, rx) = upload(&h, dir.clone(), "dir.img", &Progress::default());
    let r = outcome(rx, secs(5)).await;
    remove_scratch(&path);
    assert!(matches!(&r, Err(Error::LocalFile(m)) if !m.is_empty()), "{r:?}");

    let (_cancel, rx) = upload(&h, dir.join("missing.img"), "missing.img", &Progress::default());
    let r = outcome(rx, secs(5)).await;
    assert!(matches!(&r, Err(Error::LocalFile(_))), "{r:?}");
}

fn closed_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

#[tokio::test(flavor = "multi_thread")]
async fn upload_when_disconnected_fails_at_once() {
    let ep = Endpoint::new("127.0.0.1", closed_port());
    let config = SessionConfig {
        timing: Timing { backoff_unit: secs(30), ..common::fast() },
        ..cfg(&ep, &Fingerprint([0; 32]))
    };
    let (h, rec) = spawn(config);
    rec.wait_for(|e| matches!(e, SessionEvent::Status(SessionStatus::Reconnecting { .. })), secs(3)).await;
    let path = sparse_file("offline", 16);
    let progress = Progress::default();
    let (_cancel, rx) = upload(&h, path.clone(), "x.img", &progress);
    let r = outcome(rx, ms(100)).await;
    assert!(matches!(r, Err(Error::Unreachable(_))), "{r:?}");
    assert!(progress.calls().is_empty());

    // An upload queued just before shutdown is answered exactly once.
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = calls.clone();
    let _cancel = h.upload_image(
        UploadRequest { path: path.clone(), name: "y.img".into() },
        progress.callback(),
        Box::new(move |_| {
            counted.fetch_add(1, Ordering::SeqCst);
        }),
    );
    h.shutdown().await;
    tokio::time::sleep(ms(100)).await;
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    remove_scratch(&path);
}
