mod common;

use std::sync::{Arc, Mutex};

use bytes::Bytes;
use common::{secs, wait_until};
use fake_kvmd::{FakeKvmd, FakeOptions};
use kvmd_client::Error;
use kvmd_client::auth::AuthToken;
use kvmd_client::media::{FrameSink, MediaCtl, run_media};
use kvmd_client::stream::FrameKind;
use kvmd_client::tls::{Endpoint, Fingerprint};
use kvmd_client::ws::{WsStream, connect_ws};
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};
use tokio::task::JoinHandle;

type Frames = Arc<Mutex<Vec<(bool, Bytes)>>>;

struct Collect(Frames);
impl FrameSink for Collect {
    fn frame(&mut self, kind: FrameKind, data: Bytes) {
        let FrameKind::H264 { key } = kind else { panic!("unexpected jpeg") };
        self.0.lock().unwrap().push((key, data));
    }
}

fn spawn_media(
    ep: &Endpoint,
    pin: &Fingerprint,
    t: &AuthToken,
) -> (Frames, UnboundedSender<MediaCtl>, JoinHandle<Result<(), Error>>) {
    let frames: Frames = Default::default();
    let (tx, mut rx) = unbounded_channel();
    let (ep, pin, t, sink_frames) = (ep.clone(), *pin, t.clone(), frames.clone());
    let task = tokio::spawn(async move {
        run_media(&ep, &pin, Some(&t), common::fast(), &mut Collect(sink_frames), &mut rx).await
    });
    (frames, tx, task)
}

/// Fake, token and a stream-starting input socket.
async fn setup(opts: FakeOptions) -> (FakeKvmd, Endpoint, Fingerprint, AuthToken, WsStream) {
    let (f, ep, pin) = common::start(opts).await;
    let t = common::token(&ep, &pin).await;
    let input = connect_ws(&ep, &pin, "/api/ws", Some(&t)).await.unwrap();
    (f, ep, pin, t, input)
}

#[tokio::test(flavor = "multi_thread")]
async fn keyframe_first_then_stream() {
    let (_f, ep, pin, t, _input) = setup(Default::default()).await;
    let (frames, ctl, task) = spawn_media(&ep, &pin, &t);
    wait_until(|| frames.lock().unwrap().len() >= 20, secs(5)).await;
    drop(ctl);
    assert!(task.await.unwrap().is_ok());
    let clip = fake_kvmd::annexb::split_access_units(&std::fs::read(fake_kvmd::testdata("clip-240p.h264")).unwrap());
    assert_eq!(frames.lock().unwrap()[0], (true, clip[0].data.clone()));
}

#[tokio::test(flavor = "multi_thread")]
async fn no_frames_without_a_stream_client() {
    let (_f, ep, pin) = common::start(Default::default()).await;
    let t = common::token(&ep, &pin).await;
    let (frames, _ctl, _task) = spawn_media(&ep, &pin, &t);
    tokio::time::sleep(secs(1)).await;
    assert_eq!(frames.lock().unwrap().len(), 0);
    let _input = connect_ws(&ep, &pin, "/api/ws", Some(&t)).await.unwrap();
    wait_until(|| !frames.lock().unwrap().is_empty(), secs(2)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn stream_0_input_socket_does_not_start_video() {
    let (_f, ep, pin) = common::start(Default::default()).await;
    let t = common::token(&ep, &pin).await;
    let _input = connect_ws(&ep, &pin, "/api/ws?stream=0", Some(&t)).await.unwrap();
    let (frames, _ctl, _task) = spawn_media(&ep, &pin, &t);
    tokio::time::sleep(secs(1)).await;
    assert_eq!(frames.lock().unwrap().len(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn drops_deltas_before_first_keyframe() {
    let (_f, ep, pin, t, _input) = setup(FakeOptions { start_with_delta: true, ..Default::default() }).await;
    let (frames, _ctl, _task) = spawn_media(&ep, &pin, &t);
    wait_until(|| !frames.lock().unwrap().is_empty(), secs(5)).await;
    assert!(frames.lock().unwrap()[0].0);
}

#[tokio::test(flavor = "multi_thread")]
async fn requests_keyframe_on_demand() {
    let (f, ep, pin, t, _input) = setup(Default::default()).await;
    let (frames, ctl, _task) = spawn_media(&ep, &pin, &t);
    wait_until(|| frames.lock().unwrap().len() >= 5, secs(5)).await;
    let n = frames.lock().unwrap().len();
    ctl.send(MediaCtl::RequestKeyframe).unwrap();
    wait_until(|| f.keyframe_requests() == 1, secs(1)).await;
    // The fake restarts at AU 0 when asked. The natural wrap-around is 2 s away, so AU 0 turning up within a
    // second can only be the answer to the request.
    let clip = fake_kvmd::annexb::split_access_units(&std::fs::read(fake_kvmd::testdata("clip-240p.h264")).unwrap());
    let au0 = (true, clip[0].data.clone());
    wait_until(|| frames.lock().unwrap()[n..].contains(&au0), secs(1)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn reports_missing_h264() {
    let (_f, ep, pin) = common::start(FakeOptions { offer_h264: false, ..Default::default() }).await;
    let t = common::token(&ep, &pin).await;
    let (_tx, mut rx) = unbounded_channel();
    let result = run_media(&ep, &pin, Some(&t), common::fast(), &mut Collect(Default::default()), &mut rx).await;
    assert!(matches!(result, Err(Error::NoH264)));
}

#[tokio::test(flavor = "multi_thread")]
async fn rejects_bad_token() {
    let (_f, ep, pin) = common::start(Default::default()).await;
    let bad = AuthToken::new("0".repeat(64));
    assert!(matches!(connect_ws(&ep, &pin, "/api/media/ws", Some(&bad)).await, Err(Error::AuthRequired)));
}

#[tokio::test(flavor = "multi_thread")]
async fn detects_lost_heartbeat() {
    let (f, ep, pin, t, _input) = setup(Default::default()).await;
    f.set_answer_pings(false);
    let (_tx, mut rx) = unbounded_channel();
    let media =
        async { run_media(&ep, &pin, Some(&t), common::fast(), &mut Collect(Default::default()), &mut rx).await };
    assert!(matches!(tokio::time::timeout(secs(2), media).await.unwrap(), Err(Error::Unreachable(_))));
}
