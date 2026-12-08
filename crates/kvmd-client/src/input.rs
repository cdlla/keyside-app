//! Input and state session over `/api/ws`.

use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::time::{MissedTickBehavior, interval};
use tokio_tungstenite::tungstenite::Message;

use crate::Error;
use crate::auth::AuthToken;
use crate::hid::coalesce::Coalescer;
use crate::hid::event::{InputEvent, PING, encode};
use crate::proto::kvmd::{KvmdEvent, parse_kvmd_binary, parse_kvmd_text};
use crate::timing::Timing;
use crate::tls::{Endpoint, Fingerprint};
use crate::ws::connect_ws;

fn lost<E: std::fmt::Display>(e: E) -> Error {
    Error::Unreachable(e.to_string())
}

/// Runs one input session. The connection has no query string, so kvmd starts the stream. Every pong is
/// passed to `on_event` too, as the liveness signal of the connection. Returns `Ok(())` only when `events` closes.
pub async fn run_input(
    ep: &Endpoint,
    pin: &Fingerprint,
    token: Option<&AuthToken>,
    timing: Timing,
    events: &mut UnboundedReceiver<InputEvent>,
    on_event: &mut (dyn FnMut(KvmdEvent) + Send),
) -> Result<(), Error> {
    let mut ws = connect_ws(ep, pin, "/api/ws", token).await?;
    // Input queued while connecting is stale: discard it, never replay it.
    while events.try_recv().is_ok() {}
    let mut ping = interval(timing.ping_every);
    ping.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut flush = interval(timing.move_flush_every);
    flush.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut coalescer = Coalescer::new();
    let mut missed = 0u32;
    loop {
        tokio::select! {
            _ = ping.tick() => {
                if missed >= timing.input_max_missed {
                    return Err(Error::Unreachable("heartbeat lost".into()));
                }
                ws.send(Message::Binary(Bytes::from_static(PING))).await.map_err(lost)?;
                missed += 1;
            }
            _ = flush.tick() => {
                if let Some(ev) = coalescer.flush() {
                    ws.send(Message::Binary(encode(&ev).into())).await.map_err(lost)?;
                }
            }
            ev = events.recv() => match ev {
                Some(ev) => {
                    for out in coalescer.push(ev) {
                        ws.send(Message::Binary(encode(&out).into())).await.map_err(lost)?;
                    }
                }
                None => {
                    if let Some(ev) = coalescer.flush() {
                        let _ = ws.send(Message::Binary(encode(&ev).into())).await;
                    }
                    let _ = ws.send(Message::Close(None)).await;
                    return Ok(());
                }
            },
            msg = ws.next() => match msg {
                Some(Ok(Message::Text(t))) => {
                    if let Ok(ev) = parse_kvmd_text(t.as_str()) {
                        on_event(ev);
                    }
                }
                Some(Ok(Message::Binary(b))) => {
                    if parse_kvmd_binary(&b) == KvmdEvent::Pong {
                        missed = 0;
                        on_event(KvmdEvent::Pong);
                    }
                }
                Some(Ok(Message::Close(_))) | None => return Err(lost("connection closed")),
                Some(Err(e)) => return Err(lost(e)),
                Some(Ok(_)) => {}
            },
        }
    }
}
