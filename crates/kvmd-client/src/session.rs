//! Session supervisor: login, both websockets on one token, status reporting and reconnect with back-off.

use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio::time::Instant;

use crate::Error;
use crate::auth::{AuthToken, Credentials, login};
use crate::hid::event::InputEvent;
use crate::input::run_input;
use crate::media::{FrameSink, MediaCtl, run_media};
use crate::proto::kvmd::{HidState, KvmdEvent};
use crate::stream::FrameKind;
use crate::timing::Timing;
use crate::tls::{Endpoint, Fingerprint};

/// How long shutdown waits for queued input to be flushed to the server.
const SHUTDOWN_FLUSH: Duration = Duration::from_millis(500);

const NO_H264: &str = "This PiKVM offers no H.264 stream. Direct H.264 needs a recent kvmd with H.264 enabled.";

/// Back-off before reconnect `attempt` (1-based): unit × 1, 2, 4, 8, 15, then 15 repeating.
pub fn backoff_delay(attempt: u32, unit: Duration) -> Duration {
    const STEPS: [u32; 5] = [1, 2, 4, 8, 15];
    let i = (attempt.max(1) - 1) as usize;
    unit * STEPS[i.min(STEPS.len() - 1)]
}

#[derive(Clone)]
pub struct SessionConfig {
    pub endpoint: Endpoint,
    pub pin: Fingerprint,
    pub credentials: Credentials,
    pub timing: Timing,
}

#[derive(Clone, Debug, PartialEq)]
pub enum SessionStatus {
    Connecting,
    /// The first frame of the current connection has arrived.
    Live,
    /// `streamer.source.online == false`.
    NoSignal,
    Reconnecting {
        attempt: u32,
        delay: Duration,
    },
    CertificateChanged {
        expected: Fingerprint,
        got: Fingerprint,
    },
    LoginRefused,
    Failed(String),
    Closed,
}

#[derive(Clone, Debug, PartialEq)]
pub enum SessionEvent {
    Status(SessionStatus),
    Hid(HidState),
    LoginSucceeded,
}

type OnEvent = Arc<dyn Fn(SessionEvent) + Send + Sync>;

pub struct SessionHandle {
    input: UnboundedSender<InputEvent>,
    ctl: UnboundedSender<MediaCtl>,
    reconnect: UnboundedSender<()>,
    shutdown: oneshot::Sender<()>,
    task: JoinHandle<()>,
    on_event: OnEvent,
}

impl SessionHandle {
    /// Queues an input event. Events queued while disconnected are discarded.
    pub fn send(&self, ev: InputEvent) {
        let _ = self.input.send(ev);
    }

    pub fn request_keyframe(&self) {
        let _ = self.ctl.send(MediaCtl::RequestKeyframe);
    }

    /// Skips a pending back-off sleep, or tears down the current connection and connects again.
    pub fn reconnect_now(&self) {
        let _ = self.reconnect.send(());
    }

    /// Stops the session and emits `Status(Closed)`. Input already queued (key and button releases) is flushed
    /// to the server first, bounded by `SHUTDOWN_FLUSH`.
    pub async fn shutdown(self) {
        // Closing the input channel lets `run_input` flush what is queued and send a Close frame.
        drop(self.input);
        let _ = self.shutdown.send(());
        let _ = self.task.await;
        (self.on_event)(SessionEvent::Status(SessionStatus::Closed));
    }
}

pub fn spawn_session(
    rt: &tokio::runtime::Handle,
    cfg: SessionConfig,
    sink: Box<dyn FrameSink>,
    on_event: Box<dyn Fn(SessionEvent) + Send + Sync>,
) -> SessionHandle {
    let on_event: OnEvent = Arc::from(on_event);
    let (input_tx, input_rx) = unbounded_channel();
    let (ctl_tx, ctl_rx) = unbounded_channel();
    let (reconnect_tx, reconnect_rx) = unbounded_channel();
    let (shutdown_tx, shutdown_rx) = oneshot::channel();
    let (frame_tx, frame_rx) = unbounded_channel();
    let sup = Supervisor {
        cfg,
        emit: on_event.clone(),
        tap: Tap { inner: sink, first: frame_tx, reported: false },
        frames: frame_rx,
        input: input_rx,
        ctl: ctl_rx,
        reconnect: reconnect_rx,
        shutdown: shutdown_rx,
    };
    let task = rt.spawn(sup.run());
    SessionHandle { input: input_tx, ctl: ctl_tx, reconnect: reconnect_tx, shutdown: shutdown_tx, task, on_event }
}

/// Forwards frames and reports the first frame of each connection.
struct Tap {
    inner: Box<dyn FrameSink>,
    first: UnboundedSender<()>,
    reported: bool,
}

impl FrameSink for Tap {
    fn frame(&mut self, kind: FrameKind, data: Bytes) {
        if !self.reported {
            self.reported = true;
            let _ = self.first.send(());
        }
        self.inner.frame(kind, data);
    }
}

/// Why one connection ended.
enum End {
    Shutdown,
    ReconnectNow,
    Failed(Error),
}

struct Supervisor {
    cfg: SessionConfig,
    emit: OnEvent,
    tap: Tap,
    frames: UnboundedReceiver<()>,
    input: UnboundedReceiver<InputEvent>,
    ctl: UnboundedReceiver<MediaCtl>,
    reconnect: UnboundedReceiver<()>,
    shutdown: oneshot::Receiver<()>,
}

fn drain<T>(rx: &mut UnboundedReceiver<T>) {
    while rx.try_recv().is_ok() {}
}

impl Supervisor {
    fn status(&self, s: SessionStatus) {
        (self.emit)(SessionEvent::Status(s));
    }

    async fn run(mut self) {
        self.status(SessionStatus::Connecting);
        // `None`: not logged in. `Some(None)`: the server has authentication disabled.
        let mut token: Option<Option<AuthToken>> = None;
        let mut attempt = 0u32;
        let mut relogin_used = false;
        loop {
            drain(&mut self.input);
            drain(&mut self.ctl);
            drain(&mut self.reconnect);

            let end = match &token {
                Some(t) => {
                    let t = t.clone();
                    let (end, live_for) = self.connect(t.as_ref()).await;
                    if let Some(d) = live_for {
                        relogin_used = false;
                        if d >= self.cfg.timing.stable_after {
                            attempt = 0;
                        }
                    }
                    end
                }
                None => {
                    let cfg = &self.cfg;
                    tokio::select! {
                        r = login(&cfg.endpoint, &cfg.pin, &cfg.credentials) => match r {
                            Ok(t) => {
                                token = Some(t);
                                (self.emit)(SessionEvent::LoginSucceeded);
                                continue;
                            }
                            Err(e) => End::Failed(e),
                        },
                        _ = &mut self.shutdown => End::Shutdown,
                    }
                }
            };

            match end {
                End::Shutdown => return,
                End::ReconnectNow => {
                    self.status(SessionStatus::Connecting);
                    continue;
                }
                End::Failed(Error::CertificateChanged { expected, got }) => {
                    return self.status(SessionStatus::CertificateChanged { expected, got });
                }
                End::Failed(Error::LoginRefused) => return self.status(SessionStatus::LoginRefused),
                End::Failed(Error::NoH264) => return self.status(SessionStatus::Failed(NO_H264.into())),
                End::Failed(Error::AuthRequired) => {
                    token = None;
                    if !relogin_used {
                        relogin_used = true;
                        continue;
                    }
                }
                End::Failed(e) => tracing::info!("session lost: {e}"),
            }

            attempt += 1;
            let delay = backoff_delay(attempt, self.cfg.timing.backoff_unit);
            self.status(SessionStatus::Reconnecting { attempt, delay });
            tokio::select! {
                _ = tokio::time::sleep(delay) => {}
                _ = self.reconnect.recv() => {}
                _ = &mut self.shutdown => return,
            }
            self.status(SessionStatus::Connecting);
        }
    }

    /// Runs both websockets until either ends. Also returns how long the connection was live, if it was.
    async fn connect(&mut self, token: Option<&AuthToken>) -> (End, Option<Duration>) {
        drain(&mut self.frames);
        self.tap.reported = false;
        let (kvmd_tx, mut kvmd_rx) = unbounded_channel();
        let mut on_kvmd = move |ev: KvmdEvent| {
            let _ = kvmd_tx.send(ev);
        };
        let (ep, pin, timing) = (&self.cfg.endpoint, &self.cfg.pin, self.cfg.timing);
        let input = run_input(ep, pin, token, timing, &mut self.input, &mut on_kvmd);
        let media = run_media(ep, pin, token, timing, &mut self.tap, &mut self.ctl);
        tokio::pin!(input, media);

        let emit = &self.emit;
        let mut hid = HidState::default();
        let (mut live_since, mut no_signal, mut shown) = (None::<Instant>, false, None::<SessionStatus>);
        let end = loop {
            tokio::select! {
                r = &mut input => break r.map_or_else(End::Failed, |()| End::Shutdown),
                r = &mut media => break r.map_or_else(End::Failed, |()| End::Shutdown),
                _ = &mut self.shutdown => {
                    let _ = tokio::time::timeout(SHUTDOWN_FLUSH, &mut input).await;
                    break End::Shutdown;
                }
                Some(()) = self.reconnect.recv() => break End::ReconnectNow,
                Some(()) = self.frames.recv() => {
                    live_since.get_or_insert_with(Instant::now);
                }
                Some(ev) = kvmd_rx.recv() => match ev {
                    KvmdEvent::Hid(p) => {
                        hid.apply(&p);
                        emit(SessionEvent::Hid(hid.clone()));
                    }
                    KvmdEvent::Streamer(p) => {
                        if let Some(online) = p.source_online {
                            no_signal = !online;
                        }
                    }
                    _ => {}
                },
            }
            let want = if no_signal {
                Some(SessionStatus::NoSignal)
            } else if live_since.is_some() {
                Some(SessionStatus::Live)
            } else {
                None
            };
            if let Some(s) = want.filter(|w| shown.as_ref() != Some(w)) {
                emit(SessionEvent::Status(s.clone()));
                shown = Some(s);
            }
        };
        (end, live_since.map(|t| t.elapsed()))
    }
}
