mod common;

use std::sync::{Arc, Mutex};

use common::{secs, wait_until};
use fake_kvmd::{FakeKvmd, FakeOptions, JanusOptions};
use kvmd_client::Error;
use kvmd_client::auth::AuthToken;
use kvmd_client::janus::{AvFeatures, AvRequest, WebRtcCtl, WebRtcEvent, run_webrtc};
use kvmd_client::tls::{Endpoint, Fingerprint};
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};
use tokio::task::JoinHandle;

const AUDIO: AvRequest = AvRequest { audio: true, mic: false };

type Events = Arc<Mutex<Vec<WebRtcEvent>>>;

fn spawn_webrtc(
    ep: &Endpoint,
    pin: &Fingerprint,
    token: Option<AuthToken>,
    want: AvRequest,
) -> (Events, UnboundedSender<WebRtcCtl>, JoinHandle<Result<(), Error>>) {
    let events: Events = Default::default();
    let (tx, mut rx) = unbounded_channel();
    let (ep, pin, sink) = (ep.clone(), *pin, events.clone());
    let task = tokio::spawn(async move {
        let mut on_event = move |e| sink.lock().unwrap().push(e);
        run_webrtc(&ep, &pin, token.as_ref(), common::fast(), want, &mut rx, &mut on_event).await
    });
    (events, tx, task)
}

async fn setup(opts: FakeOptions) -> (FakeKvmd, Endpoint, Fingerprint, AuthToken) {
    let (f, ep, pin) = common::start(opts).await;
    let t = common::token(&ep, &pin).await;
    (f, ep, pin, t)
}

fn offer(events: &Events) -> Option<(String, Option<String>, AvFeatures, AvRequest)> {
    events.lock().unwrap().iter().find_map(|e| match e {
        WebRtcEvent::Offer { sdp, stun, features, sent } => Some((sdp.clone(), stun.clone(), *features, *sent)),
        _ => None,
    })
}

fn has(events: &Events, f: impl Fn(&WebRtcEvent) -> bool) -> bool {
    events.lock().unwrap().iter().any(f)
}

fn requests_of(f: &FakeKvmd, kind: &str) -> Vec<serde_json::Value> {
    f.janus_requests().into_iter().filter(|r| r["janus"] == kind).collect()
}

fn body_requests(f: &FakeKvmd, name: &str) -> Vec<serde_json::Value> {
    f.janus_requests().into_iter().filter(|r| r["body"]["request"] == name).collect()
}

async fn answer_and_start(events: &Events, ctl: &UnboundedSender<WebRtcCtl>) {
    wait_until(|| offer(events).is_some(), secs(5)).await;
    ctl.send(WebRtcCtl::Answer("v=0\r\nanswer".into())).unwrap();
    wait_until(|| has(events, |e| matches!(e, WebRtcEvent::Started)), secs(5)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn offer_arrives_with_stun() {
    let (_f, ep, pin, t) = setup(Default::default()).await;
    let (events, ctl, task) = spawn_webrtc(&ep, &pin, Some(t), AvRequest::default());
    wait_until(|| offer(&events).is_some(), secs(5)).await;
    let (sdp, stun, _, sent) = offer(&events).unwrap();
    assert!(sdp.contains("H264/90000"));
    assert_eq!(stun.as_deref(), Some("stun:stun.l.google.com:19302"));
    assert!(!sent.audio);
    drop(ctl);
    assert!(task.await.unwrap().is_ok());
}

#[tokio::test(flavor = "multi_thread")]
async fn answer_and_candidates_reach_server() {
    let (f, ep, pin, t) = setup(Default::default()).await;
    let (events, ctl, task) = spawn_webrtc(&ep, &pin, Some(t), AvRequest::default());
    answer_and_start(&events, &ctl).await;
    ctl.send(WebRtcCtl::Candidate { mline: 0, candidate: "candidate:1 1 udp 1 10.0.0.1 9 typ host".into() }).unwrap();
    ctl.send(WebRtcCtl::CandidatesDone).unwrap();
    wait_until(|| requests_of(&f, "trickle").len() >= 2, secs(5)).await;
    let start = body_requests(&f, "start");
    assert_eq!(start.len(), 1);
    assert_eq!(start[0]["jsep"]["type"], "answer");
    assert_eq!(start[0]["jsep"]["sdp"], "v=0\r\nanswer");
    let tr = requests_of(&f, "trickle");
    assert_eq!(tr[0]["candidate"]["candidate"], "candidate:1 1 udp 1 10.0.0.1 9 typ host");
    assert_eq!(tr[0]["candidate"]["sdpMLineIndex"], 0);
    assert_eq!(tr[1]["candidate"]["completed"], true);
    let watch = body_requests(&f, "watch");
    assert_eq!(watch[0]["body"]["params"]["audio"], false);
    drop(ctl);
    assert!(task.await.unwrap().is_ok());
}

#[tokio::test(flavor = "multi_thread")]
async fn server_candidate_becomes_event() {
    let (_f, ep, pin, t) = setup(Default::default()).await;
    let (events, ctl, task) = spawn_webrtc(&ep, &pin, Some(t), AvRequest::default());
    answer_and_start(&events, &ctl).await;
    wait_until(|| has(&events, |e| matches!(e, WebRtcEvent::Candidate { .. })), secs(5)).await;
    {
        let evs = events.lock().unwrap();
        let cands: Vec<_> = evs.iter().filter(|e| matches!(e, WebRtcEvent::Candidate { .. })).collect();
        assert_eq!(cands.len(), 1, "completed must not become an event");
        assert!(matches!(cands[0], WebRtcEvent::Candidate { mline: 0, candidate } if candidate.contains("typ host")));
    }
    drop(ctl);
    assert!(task.await.unwrap().is_ok());
}

#[tokio::test(flavor = "multi_thread")]
async fn key_required_after_start() {
    let (f, ep, pin, t) = setup(Default::default()).await;
    let (events, ctl, task) = spawn_webrtc(&ep, &pin, Some(t), AvRequest::default());
    answer_and_start(&events, &ctl).await;
    // `started` and `webrtcup` each ask once.
    wait_until(|| f.janus_key_requests() == 2, secs(5)).await;
    ctl.send(WebRtcCtl::KeyRequired).unwrap();
    wait_until(|| f.janus_key_requests() == 3, secs(5)).await;
    drop(ctl);
    assert!(task.await.unwrap().is_ok());
}

#[tokio::test(flavor = "multi_thread")]
async fn keepalive_sent() {
    let (f, ep, pin, t) = setup(Default::default()).await;
    let (_events, ctl, task) = spawn_webrtc(&ep, &pin, Some(t), AvRequest::default());
    wait_until(|| requests_of(&f, "keepalive").len() >= 2, secs(5)).await;
    drop(ctl);
    assert!(task.await.unwrap().is_ok());
}

#[tokio::test(flavor = "multi_thread")]
async fn audio_flag_follows_features() {
    let opts = FakeOptions { janus: JanusOptions { audio: true, ..Default::default() }, ..Default::default() };
    let (f, ep, pin, t) = setup(opts).await;
    let (events, ctl, task) = spawn_webrtc(&ep, &pin, Some(t.clone()), AUDIO);
    wait_until(|| offer(&events).is_some(), secs(5)).await;
    assert!(offer(&events).unwrap().3.audio);
    assert_eq!(body_requests(&f, "watch")[0]["body"]["params"]["audio"], true);
    drop(ctl);
    task.await.unwrap().unwrap();

    // Not asked for: audio stays off even though the device has it.
    let (_e, ctl, task) = spawn_webrtc(&ep, &pin, Some(t), AvRequest::default());
    wait_until(|| body_requests(&f, "watch").len() == 2, secs(5)).await;
    assert_eq!(body_requests(&f, "watch")[1]["body"]["params"]["audio"], false);
    drop(ctl);
    task.await.unwrap().unwrap();

    // Asked for but the device has none.
    let (f, ep, pin, t) = setup(Default::default()).await;
    let (events, ctl, task) = spawn_webrtc(&ep, &pin, Some(t), AUDIO);
    wait_until(|| offer(&events).is_some(), secs(5)).await;
    assert!(!offer(&events).unwrap().3.audio);
    assert_eq!(body_requests(&f, "watch")[0]["body"]["params"]["audio"], false);
    drop(ctl);
    task.await.unwrap().unwrap();
}

fn audio_section(sdp: &str) -> Option<&str> {
    sdp.find("m=audio").map(|i| &sdp[i..])
}

#[tokio::test(flavor = "multi_thread")]
async fn mic_flag_follows_features() {
    let want = AvRequest { audio: false, mic: true };
    let opts = FakeOptions { janus: JanusOptions { mic: true, ..Default::default() }, ..Default::default() };
    let (f, ep, pin, t) = setup(opts).await;
    let (events, ctl, task) = spawn_webrtc(&ep, &pin, Some(t), want);
    wait_until(|| offer(&events).is_some(), secs(5)).await;
    let params = &body_requests(&f, "watch")[0]["body"]["params"];
    assert_eq!((params["audio"].as_bool(), params["mic"].as_bool()), (Some(false), Some(true)));
    let (sdp, _, _, sent) = offer(&events).unwrap();
    let audio = audio_section(&sdp).unwrap_or_else(|| panic!("no m=audio: {sdp}"));
    assert!(audio.contains("a=recvonly"), "{sdp}");
    assert_eq!(sent, want);
    drop(ctl);
    task.await.unwrap().unwrap();

    // The device has no mic: nothing asked for, nothing sent.
    let (f, ep, pin, t) = setup(Default::default()).await;
    let (events, ctl, task) = spawn_webrtc(&ep, &pin, Some(t), want);
    wait_until(|| offer(&events).is_some(), secs(5)).await;
    assert_eq!(body_requests(&f, "watch")[0]["body"]["params"]["mic"], false);
    let (sdp, _, _, sent) = offer(&events).unwrap();
    assert!(!sdp.contains("m=audio"), "{sdp}");
    assert_eq!(sent, AvRequest::default());
    drop(ctl);
    task.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn offer_reports_features_and_sent() {
    let opts =
        FakeOptions { janus: JanusOptions { audio: true, mic: true, ..Default::default() }, ..Default::default() };
    let (_f, ep, pin, t) = setup(opts).await;
    let (events, ctl, task) = spawn_webrtc(&ep, &pin, Some(t), AvRequest::default());
    wait_until(|| offer(&events).is_some(), secs(5)).await;
    let (sdp, _, features, sent) = offer(&events).unwrap();
    assert_eq!(features, AvFeatures { audio: true, mic: true });
    assert_eq!(sent, AvRequest::default());
    assert!(!sdp.contains("m=audio"), "{sdp}");
    drop(ctl);
    task.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn attach_failure_is_connection_failed() {
    let opts = FakeOptions { janus: JanusOptions { fail_attach: true, ..Default::default() }, ..Default::default() };
    let (_f, ep, pin, t) = setup(opts).await;
    let (_events, _ctl, task) = spawn_webrtc(&ep, &pin, Some(t), AvRequest::default());
    match task.await.unwrap() {
        Err(Error::Unreachable(m)) => assert_eq!(m, "connection failed"),
        other => panic!("unexpected {other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn janus_401_is_auth_required() {
    let (_f, ep, pin, _t) = setup(Default::default()).await;
    let (_events, _ctl, task) = spawn_webrtc(&ep, &pin, None, AvRequest::default());
    assert!(matches!(task.await.unwrap(), Err(Error::AuthRequired)));
}

#[tokio::test(flavor = "multi_thread")]
async fn failed_ctl_ends_with_error() {
    let (f, ep, pin, t) = setup(Default::default()).await;
    let (events, ctl, task) = spawn_webrtc(&ep, &pin, Some(t), AvRequest::default());
    wait_until(|| offer(&events).is_some(), secs(5)).await;
    ctl.send(WebRtcCtl::Failed("webrtcbin said no".into())).unwrap();
    match task.await.unwrap() {
        Err(Error::Unreachable(m)) => assert_eq!(m, "webrtcbin said no"),
        other => panic!("unexpected {other:?}"),
    }
    wait_until(|| f.janus_sessions() == 0, secs(5)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn closing_ctl_tears_down() {
    let (f, ep, pin, t) = setup(Default::default()).await;
    let (events, ctl, task) = spawn_webrtc(&ep, &pin, Some(t), AvRequest::default());
    answer_and_start(&events, &ctl).await;
    assert_eq!(f.janus_sessions(), 1);
    drop(ctl);
    assert!(task.await.unwrap().is_ok());
    wait_until(|| f.janus_sessions() == 0, secs(5)).await;
    assert_eq!(body_requests(&f, "stop").len(), 1);
    for kind in ["hangup", "detach", "destroy"] {
        assert_eq!(requests_of(&f, kind).len(), 1, "{kind}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn closing_ctl_during_stalled_setup_returns_promptly() {
    let opts = FakeOptions { janus: JanusOptions { stall_watch: true, ..Default::default() }, ..Default::default() };
    let (f, ep, pin, t) = setup(opts).await;
    let (_events, ctl, task) = spawn_webrtc(&ep, &pin, Some(t), AvRequest::default());
    wait_until(|| body_requests(&f, "watch").len() == 1, secs(5)).await;
    let started = std::time::Instant::now();
    drop(ctl);
    assert!(task.await.unwrap().is_ok());
    assert!(started.elapsed() < common::ms(1500), "took {:?}", started.elapsed());
    wait_until(|| f.janus_sessions() == 0, secs(5)).await;
    assert_eq!(requests_of(&f, "destroy").len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn failed_ctl_during_stalled_setup_ends_with_error() {
    let opts = FakeOptions { janus: JanusOptions { stall_watch: true, ..Default::default() }, ..Default::default() };
    let (f, ep, pin, t) = setup(opts).await;
    let (_events, ctl, task) = spawn_webrtc(&ep, &pin, Some(t), AvRequest::default());
    wait_until(|| body_requests(&f, "watch").len() == 1, secs(5)).await;
    ctl.send(WebRtcCtl::Failed("gave up".into())).unwrap();
    assert!(matches!(task.await.unwrap(), Err(Error::Unreachable(m)) if m == "gave up"));
    wait_until(|| f.janus_sessions() == 0, secs(5)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn missing_subprotocol_is_protocol_error() {
    let opts = FakeOptions { janus: JanusOptions { no_subprotocol: true, ..Default::default() }, ..Default::default() };
    let (_f, ep, pin, t) = setup(opts).await;
    let (_events, _ctl, task) = spawn_webrtc(&ep, &pin, Some(t), AvRequest::default());
    assert!(matches!(task.await.unwrap(), Err(Error::Protocol(_))));
}

#[tokio::test(flavor = "multi_thread")]
async fn key_required_on_webrtcup() {
    let (f, ep, pin, t) = setup(Default::default()).await;
    let (events, ctl, task) = spawn_webrtc(&ep, &pin, Some(t), AvRequest::default());
    answer_and_start(&events, &ctl).await;
    // One for `started`, one for the `webrtcup` the fake sends right after it.
    wait_until(|| f.janus_key_requests() == 2, secs(5)).await;
    drop(ctl);
    assert!(task.await.unwrap().is_ok());
}

#[tokio::test(flavor = "multi_thread")]
async fn server_hangup_is_connection_failed() {
    let (f, ep, pin, t) = setup(Default::default()).await;
    let (events, ctl, task) = spawn_webrtc(&ep, &pin, Some(t), AvRequest::default());
    answer_and_start(&events, &ctl).await;
    f.janus_hangup();
    let r = tokio::time::timeout(secs(5), task).await.expect("run_webrtc ends").unwrap();
    assert!(matches!(&r, Err(Error::Unreachable(m)) if m == "connection failed"), "{r:?}");
    drop(ctl);
}
