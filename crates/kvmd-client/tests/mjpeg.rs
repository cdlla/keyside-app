mod common;

use std::sync::{Arc, Mutex};

use bytes::Bytes;
use common::{secs, wait_until};
use fake_kvmd::FakeOptions;
use kvmd_client::Error;
use kvmd_client::media::FrameSink;
use kvmd_client::mjpeg::run_mjpeg;
use kvmd_client::stream::FrameKind;
use kvmd_client::tls::Fingerprint;

type Frames = Arc<Mutex<Vec<Bytes>>>;

struct Collect(Frames);
impl FrameSink for Collect {
    fn frame(&mut self, kind: FrameKind, data: Bytes) {
        assert_eq!(kind, FrameKind::Jpeg);
        self.0.lock().unwrap().push(data);
    }
}

async fn frames_arrive(opts: FakeOptions) {
    let (f, ep, pin) = common::start(opts).await;
    let t = common::token(&ep, &pin).await;
    let frames: Frames = Default::default();
    let task = {
        let frames = frames.clone();
        tokio::spawn(async move { run_mjpeg(&ep, &pin, Some(&t), &mut Collect(frames)).await })
    };
    wait_until(|| frames.lock().unwrap().len() >= 12, secs(5)).await;
    for fr in frames.lock().unwrap().iter() {
        assert_eq!(fr[..2], [0xFF, 0xD8]);
        assert_eq!(fr[fr.len() - 2..], [0xFF, 0xD9]);
    }
    // The loop wraps around the 10 files, so frame 0 comes again.
    let first = std::fs::read(fake_kvmd::testdata("mjpeg/frame-00.jpg")).unwrap();
    assert_eq!(frames.lock().unwrap()[0].as_ref(), first.as_slice());
    assert_eq!(frames.lock().unwrap()[10].as_ref(), first.as_slice());
    task.abort();
    drop(f);
}

#[tokio::test(flavor = "multi_thread")]
async fn mjpeg_frames_arrive() {
    frames_arrive(FakeOptions { fps: 30, ..Default::default() }).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn mjpeg_without_content_length() {
    frames_arrive(FakeOptions { fps: 30, mjpeg_content_length: false, ..Default::default() }).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn mjpeg_401_is_auth_required() {
    let (f, ep, pin) = common::start(Default::default()).await;
    let t = common::token(&ep, &pin).await;
    f.revoke_tokens();
    let r = run_mjpeg(&ep, &pin, Some(&t), &mut Collect(Default::default())).await;
    assert!(matches!(r, Err(Error::AuthRequired)), "{r:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn mjpeg_wrong_pin_fails() {
    let (_f, ep, _pin) = common::start(Default::default()).await;
    let r = run_mjpeg(&ep, &Fingerprint([7; 32]), None, &mut Collect(Default::default())).await;
    assert!(matches!(r, Err(Error::CertificateChanged { .. })), "{r:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn mjpeg_client_count_drops_on_cancel() {
    let (f, ep, pin) = common::start(FakeOptions { fps: 30, ..Default::default() }).await;
    let t = common::token(&ep, &pin).await;
    let frames: Frames = Default::default();
    let task = {
        let frames = frames.clone();
        tokio::spawn(async move { run_mjpeg(&ep, &pin, Some(&t), &mut Collect(frames)).await })
    };
    wait_until(|| f.mjpeg_clients() == 1 && !frames.lock().unwrap().is_empty(), secs(5)).await;
    task.abort();
    let _ = task.await;
    wait_until(|| f.mjpeg_clients() == 0, secs(5)).await;
}
