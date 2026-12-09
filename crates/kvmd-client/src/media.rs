//! Direct H.264 media session over `/api/media/ws`.

use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::time::{MissedTickBehavior, interval, timeout};
use tokio_tungstenite::tungstenite::Message;

use crate::Error;
use crate::auth::AuthToken;
use crate::proto::media::{MediaMsg, PING, REQUEST_KEYFRAME, START_H264, parse_media_binary, parse_media_text};
use crate::session::LegId;
use crate::stream::{FrameKind, StreamKind};
use crate::timing::Timing;
use crate::tls::{EXCHANGE_TIMEOUT, Endpoint, Fingerprint};
use crate::ws::connect_ws;

pub trait FrameSink: Send + 'static {
    /// The session is about to start a leg of `kind`, identified by `leg` (the same as in its `StreamStarting`).
    /// Called synchronously, before the leg can deliver any frame; frames that follow belong to this leg.
    fn begin_leg(&mut self, _kind: StreamKind, _leg: LegId) {}

    /// Leg `leg` has ended: stopped, failed or its task finished, whether or not another leg follows. A sink
    /// releases what it holds only for that leg (a WebRTC branch's sound output and microphone), so a late call
    /// for an old leg leaves a newer one alone.
    fn end_leg(&mut self, _leg: LegId) {}

    fn frame(&mut self, kind: FrameKind, data: Bytes);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaCtl {
    RequestKeyframe,
}

fn lost<E: std::fmt::Display>(e: E) -> Error {
    Error::Unreachable(e.to_string())
}

/// Runs one media session. Returns `Ok(())` only when `ctl` closes.
pub async fn run_media(
    ep: &Endpoint,
    pin: &Fingerprint,
    token: Option<&AuthToken>,
    timing: Timing,
    sink: &mut dyn FrameSink,
    ctl: &mut UnboundedReceiver<MediaCtl>,
) -> Result<(), Error> {
    let mut ws = connect_ws(ep, pin, "/api/media/ws", token).await?;

    let announce = async {
        loop {
            match ws.next().await {
                Some(Ok(Message::Text(t))) => {
                    if let MediaMsg::Media { h264 } =
                        parse_media_text(t.as_str()).map_err(|e| Error::Protocol(e.to_string()))?
                    {
                        return Ok(h264.is_some());
                    }
                }
                Some(Ok(Message::Close(_))) | None => return Err(lost("connection closed")),
                Some(Err(e)) => return Err(lost(e)),
                Some(Ok(_)) => {}
            }
        }
    };
    let has_h264 = timeout(EXCHANGE_TIMEOUT, announce)
        .await
        .map_err(|_| Error::Unreachable("timed out waiting for media announcement".into()))??;
    if !has_h264 {
        return Err(Error::NoH264);
    }
    ws.send(Message::text(START_H264)).await.map_err(lost)?;

    let mut tick = interval(timing.ping_every);
    tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let (mut missed, mut seen_key) = (0u32, false);
    loop {
        tokio::select! {
            _ = tick.tick() => {
                if missed >= timing.media_max_missed {
                    return Err(Error::Unreachable("heartbeat lost".into()));
                }
                ws.send(Message::Binary(Bytes::from_static(PING))).await.map_err(lost)?;
                missed += 1;
            }
            msg = ws.next() => match msg {
                Some(Ok(Message::Binary(b))) => match parse_media_binary(b) {
                    MediaMsg::Pong => missed = 0,
                    MediaMsg::Frame { key, data } => {
                        seen_key |= key;
                        if seen_key {
                            sink.frame(FrameKind::H264 { key }, data);
                        }
                    }
                    _ => {}
                },
                Some(Ok(Message::Close(_))) | None => return Err(lost("connection closed")),
                Some(Err(e)) => return Err(lost(e)),
                Some(Ok(_)) => {}
            },
            c = ctl.recv() => match c {
                Some(MediaCtl::RequestKeyframe) => {
                    ws.send(Message::Binary(Bytes::from_static(REQUEST_KEYFRAME))).await.map_err(lost)?;
                }
                None => {
                    let _ = ws.send(Message::Close(None)).await;
                    return Ok(());
                }
            },
        }
    }
}
