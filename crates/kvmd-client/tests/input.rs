mod common;

use std::sync::{Arc, Mutex};

use common::{ms, secs, wait_until};
use fake_kvmd::FakeOptions;
use kvmd_client::Error;
use kvmd_client::hid::event::{InputEvent, MouseButton, encode};
use kvmd_client::input::{InputEnd, InputMsg, run_input};
use kvmd_client::proto::kvmd::{HidPatch, KvmdEvent, StreamerPatch};
use kvmd_client::tls::{Endpoint, Fingerprint};
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};
use tokio::task::JoinHandle;

type Seen = Arc<Mutex<Vec<KvmdEvent>>>;

async fn spawn_input(
    ep: &Endpoint,
    pin: &Fingerprint,
) -> (UnboundedSender<InputMsg>, Seen, JoinHandle<Result<InputEnd, Error>>) {
    let t = common::token(ep, pin).await;
    let seen: Seen = Default::default();
    let (tx, mut rx) = unbounded_channel();
    let (ep, pin, sink) = (ep.clone(), *pin, seen.clone());
    let task = tokio::spawn(async move {
        let mut on_event = |e| sink.lock().unwrap().push(e);
        run_input(&ep, &pin, Some(&t), common::fast(), &mut rx, &mut on_event).await
    });
    // Input queued before the connection is up is discarded, so wait for the first server event.
    wait_until(|| !seen.lock().unwrap().is_empty(), secs(2)).await;
    (tx, seen, task)
}

fn has_hid_absolute(seen: &Seen, want: bool) -> bool {
    seen.lock()
        .unwrap()
        .iter()
        .any(|e| matches!(e, KvmdEvent::Hid(HidPatch { mouse_absolute: Some(a), .. }) if *a == want))
}

#[tokio::test(flavor = "multi_thread")]
async fn sends_binary_events_in_order() {
    let (f, ep, pin) = common::start(Default::default()).await;
    let (tx, _seen, _task) = spawn_input(&ep, &pin).await;
    let evs = vec![
        InputEvent::Key { code: "KeyA", pressed: true },
        InputEvent::Key { code: "KeyA", pressed: false },
        InputEvent::Button { button: MouseButton::Left, pressed: true },
        InputEvent::Button { button: MouseButton::Left, pressed: false },
        InputEvent::Wheel { dx: 0, dy: -5 },
    ];
    for e in &evs {
        tx.send(InputMsg::Event(e.clone())).unwrap();
    }
    wait_until(|| f.input_messages().len() == 5, secs(2)).await;
    assert_eq!(f.input_messages(), evs.iter().map(encode).collect::<Vec<_>>());
}

#[tokio::test(flavor = "multi_thread")]
async fn coalesces_absolute_moves() {
    let (f, ep, pin) = common::start(Default::default()).await;
    let (tx, _seen, _task) = spawn_input(&ep, &pin).await;
    for i in 0..200 {
        tx.send(InputMsg::Event(InputEvent::MoveAbs { x: i, y: 0 })).unwrap();
    }
    tokio::time::sleep(ms(200)).await;
    let msgs = f.input_messages();
    assert!(msgs.len() < 200);
    assert_eq!(msgs.last().unwrap(), &encode(&InputEvent::MoveAbs { x: 199, y: 0 }));
}

#[tokio::test(flavor = "multi_thread")]
async fn flushes_move_before_button() {
    let (f, ep, pin) = common::start(Default::default()).await;
    let (tx, _seen, _task) = spawn_input(&ep, &pin).await;
    tx.send(InputMsg::Event(InputEvent::MoveAbs { x: 100, y: 100 })).unwrap();
    tx.send(InputMsg::Event(InputEvent::Button { button: MouseButton::Left, pressed: true })).unwrap();
    wait_until(|| f.input_messages().len() >= 2, secs(2)).await;
    tokio::time::sleep(ms(50)).await;
    assert_eq!(
        f.input_messages(),
        vec![
            encode(&InputEvent::MoveAbs { x: 100, y: 100 }),
            encode(&InputEvent::Button { button: MouseButton::Left, pressed: true })
        ]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn input_socket_starts_the_stream() {
    let (f, ep, pin) = common::start(Default::default()).await;
    let (_tx, _seen, _task) = spawn_input(&ep, &pin).await;
    wait_until(|| f.stream_clients() == 1, secs(2)).await;
    assert!(f.ws_queries().iter().all(|q| !q.contains("stream=0")));
}

#[tokio::test(flavor = "multi_thread")]
async fn reports_hid_and_streamer_state() {
    let (f, ep, pin) = common::start(Default::default()).await;
    let (_tx, seen, _task) = spawn_input(&ep, &pin).await;
    wait_until(|| has_hid_absolute(&seen, true), secs(2)).await;
    f.set_mouse_absolute(false);
    wait_until(|| has_hid_absolute(&seen, false), secs(2)).await;
    f.set_source_online(false);
    wait_until(
        || {
            seen.lock().unwrap().iter().any(|e| {
                matches!(e, KvmdEvent::Streamer(StreamerPatch { source_online: Some(false), h264: Some(true), .. }))
            })
        },
        secs(2),
    )
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn detects_lost_heartbeat() {
    let (f, ep, pin) = common::start(Default::default()).await;
    let (_tx, _seen, task) = spawn_input(&ep, &pin).await;
    wait_until(|| f.stream_clients() == 1, secs(2)).await;
    f.set_answer_pings(false);
    let res = tokio::time::timeout(secs(2), task).await.unwrap().unwrap();
    assert!(matches!(res, Err(Error::Unreachable(_))), "{res:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn closes_cleanly_when_sender_dropped() {
    let (f, ep, pin) = common::start(Default::default()).await;
    let (tx, _seen, task) = spawn_input(&ep, &pin).await;
    wait_until(|| f.stream_clients() == 1, secs(2)).await;
    drop(tx);
    let res = tokio::time::timeout(secs(1), task).await.unwrap().unwrap();
    assert!(matches!(res, Ok(InputEnd::Closed)), "{res:?}");
}

fn described(f: &fake_kvmd::FakeKvmd) -> Vec<String> {
    f.input_messages().iter().map(|m| fake_kvmd::describe_input(m)).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn drain_sends_everything_before_the_marker_and_nothing_after() {
    let (f, ep, pin) = common::start(Default::default()).await;
    let (tx, _seen, task) = spawn_input(&ep, &pin).await;
    let key = |code, pressed| InputMsg::Event(InputEvent::Key { code, pressed });
    for m in [key("KeyA", true), key("KeyB", true), key("KeyB", false), InputMsg::Drain, key("KeyC", true)] {
        tx.send(m).unwrap();
    }
    let res = tokio::time::timeout(secs(2), task).await.unwrap().unwrap();
    assert_eq!(res.unwrap(), InputEnd::Drained);
    // Wait for what must arrive; the short sleep afterwards only gives a wrongly sent key a chance to show up.
    wait_until(|| f.input_messages().len() >= 3, secs(10)).await;
    tokio::time::sleep(ms(50)).await;
    assert_eq!(described(&f), vec!["key KeyA down", "key KeyB down", "key KeyB up"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn drain_flushes_a_pending_move() {
    let (f, ep, pin) = common::start(Default::default()).await;
    let (tx, _seen, task) = spawn_input(&ep, &pin).await;
    // Both at once, before the next coalescer flush tick.
    tx.send(InputMsg::Event(InputEvent::MoveAbs { x: 100, y: -100 })).unwrap();
    tx.send(InputMsg::Drain).unwrap();
    let res = tokio::time::timeout(secs(2), task).await.unwrap().unwrap();
    assert_eq!(res.unwrap(), InputEnd::Drained);
    wait_until(|| !f.input_messages().is_empty(), secs(10)).await;
    tokio::time::sleep(ms(50)).await;
    assert_eq!(described(&f), vec!["move 100 -100"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn drain_queued_during_handshake_ends_at_once() {
    let (f, ep, pin) = common::start(FakeOptions { ws_delay: ms(400), ..Default::default() }).await;
    let t = common::token(&ep, &pin).await;
    let (tx, mut rx) = unbounded_channel();
    // Spawned directly, not through `spawn_input`: both messages must be queued while the upgrade is pending.
    let task = tokio::spawn(async move {
        let mut on_event = |_| {};
        run_input(&ep, &pin, Some(&t), common::fast(), &mut rx, &mut on_event).await
    });
    tx.send(InputMsg::Event(InputEvent::Key { code: "KeyA", pressed: true })).unwrap();
    tx.send(InputMsg::Drain).unwrap();
    let res = tokio::time::timeout(secs(2), task).await.unwrap().unwrap();
    assert_eq!(res.unwrap(), InputEnd::Drained);
    tokio::time::sleep(ms(50)).await;
    assert!(f.input_messages().is_empty(), "replayed: {:?}", described(&f));
}
