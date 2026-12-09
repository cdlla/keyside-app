//! Input and state session over `/api/ws`.

use std::time::Duration;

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
use crate::ws::{WsStream, connect_ws};

/// What the input channel carries.
pub enum InputMsg {
    Event(InputEvent),
    /// Send everything queued before this, then end the connection (`InputEnd::Drained`).
    Drain,
}

/// Why `run_input` ended without an error.
#[derive(Debug, PartialEq, Eq)]
pub enum InputEnd {
    /// The sender was dropped (session shutdown).
    Closed,
    /// A `Drain` marker was reached; everything queued before it was sent.
    Drained,
}

/// How long [`close`] waits for the server to end the connection.
const CLOSE_WAIT: Duration = Duration::from_secs(1);

/// Closes after input was sent: sends a close frame, then reads (and drops) what the server still sends until it
/// ends the connection, for at most [`CLOSE_WAIT`]. Dropping the socket with server messages still unread makes
/// Linux reset the connection instead of closing it, and the reset can discard input the server hasn't read yet.
async fn close(ws: &mut WsStream) {
    let _ = ws.send(Message::Close(None)).await;
    let _ = tokio::time::timeout(CLOSE_WAIT, async { while let Some(Ok(_)) = ws.next().await {} }).await;
}

fn lost<E: std::fmt::Display>(e: E) -> Error {
    Error::Unreachable(e.to_string())
}

/// Runs one input session. The connection has no query string, so kvmd starts the stream. Every pong is
/// passed to `on_event` too, as the liveness signal of the connection. Returns `Ok(Closed)` when `events` closes,
/// `Ok(Drained)` at a `Drain` marker.
pub async fn run_input(
    ep: &Endpoint,
    pin: &Fingerprint,
    token: Option<&AuthToken>,
    timing: Timing,
    events: &mut UnboundedReceiver<InputMsg>,
    on_event: &mut (dyn FnMut(KvmdEvent) + Send),
) -> Result<InputEnd, Error> {
    let mut ws = connect_ws(ep, pin, "/api/ws", token).await?;
    // Input queued while connecting is stale: discard it, never replay it. A discarded `Drain` means a reconnect
    // was asked for while this connection was opening: honour it at once, with nothing sent.
    let mut drain_asked = false;
    while let Ok(m) = events.try_recv() {
        drain_asked |= matches!(m, InputMsg::Drain);
    }
    if drain_asked {
        let _ = ws.send(Message::Close(None)).await;
        return Ok(InputEnd::Drained);
    }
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
                Some(InputMsg::Event(ev)) => {
                    for out in coalescer.push(ev) {
                        ws.send(Message::Binary(encode(&out).into())).await.map_err(lost)?;
                    }
                }
                Some(InputMsg::Drain) => {
                    if let Some(ev) = coalescer.flush() {
                        ws.send(Message::Binary(encode(&ev).into())).await.map_err(lost)?;
                    }
                    close(&mut ws).await;
                    return Ok(InputEnd::Drained);
                }
                None => {
                    if let Some(ev) = coalescer.flush() {
                        let _ = ws.send(Message::Binary(encode(&ev).into())).await;
                    }
                    close(&mut ws).await;
                    return Ok(InputEnd::Closed);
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
