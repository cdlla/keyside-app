//! The swappable video leg of a session: one leg at a time, its timers and the Auto policy.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use bytes::Bytes;
use tokio::sync::Notify;
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};
use tokio::task::JoinHandle;
use tokio::time::{Instant, timeout};

use super::{LegId, OnEvent, SessionEvent, backoff_delay};
use crate::Error;
use crate::auth::AuthToken;
use crate::janus::{WebRtcCtl, WebRtcEvent, run_webrtc};
use crate::media::{FrameSink, MediaCtl, run_media};
use crate::mjpeg::run_mjpeg;
use crate::stream::{FrameKind, PolicyStep, StreamKind, StreamMode, StreamPolicy};
use crate::timing::Timing;
use crate::tls::{Endpoint, Fingerprint};

/// How long a stopped WebRTC leg gets to tear its Janus session down before it is aborted.
const WEBRTC_STOP: Duration = Duration::from_secs(2);

#[derive(Default)]
struct FrameFlag {
    /// Id of the leg of the latest unconsumed report; 0 when there is none (leg ids start at 1).
    seen: AtomicU64,
    notify: Notify,
}

/// Tells the session that a video frame reached the viewer's video sink. This is the only liveness
/// signal of every leg. Cheap enough to call for every buffer: calls between two session wake-ups
/// collapse into one.
#[derive(Clone)]
pub struct FrameReporter(Arc<FrameFlag>);

impl FrameReporter {
    /// A frame of `leg` (from its `StreamStarting`) was shown. Reports for a leg that is no longer current
    /// are ignored by the session.
    pub fn seen(&self, leg: LegId) {
        let flag = &self.0;
        if flag.seen.load(Ordering::Relaxed) != leg.0 && flag.seen.swap(leg.0, Ordering::AcqRel) != leg.0 {
            flag.notify.notify_one();
        }
    }
}

/// The session's side of the frame flag.
#[derive(Clone, Default)]
pub(super) struct Frames(Arc<FrameFlag>);

impl Frames {
    pub fn reporter(&self) -> FrameReporter {
        FrameReporter(self.0.clone())
    }

    /// Resolves with the leg of a frame reported since the last call.
    pub async fn wait(&self) -> LegId {
        loop {
            let id = self.0.seen.swap(0, Ordering::AcqRel);
            if id != 0 {
                return LegId(id);
            }
            self.0.notify.notified().await;
        }
    }
}

/// The caller's sink, shared by the legs (only one of which runs at a time).
#[derive(Clone)]
pub(super) struct SharedSink(Arc<Mutex<Box<dyn FrameSink>>>);

impl SharedSink {
    pub fn new(sink: Box<dyn FrameSink>) -> Self {
        Self(Arc::new(Mutex::new(sink)))
    }
}

impl FrameSink for SharedSink {
    fn begin_leg(&mut self, kind: StreamKind, leg: LegId) {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).begin_leg(kind, leg);
    }

    fn frame(&mut self, kind: FrameKind, data: Bytes) {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).frame(kind, data);
    }
}

/// What a leg needs from the connection it runs on.
pub(super) struct LegEnv {
    pub ep: Endpoint,
    pub pin: Fingerprint,
    pub token: Option<AuthToken>,
    pub timing: Timing,
    pub audio: bool,
}

enum LegCtl {
    Direct(UnboundedSender<MediaCtl>),
    WebRtc(UnboundedSender<WebRtcCtl>),
    Mjpeg,
}

/// One running leg: a spawned task plus its timers.
struct Leg {
    id: LegId,
    kind: StreamKind,
    ctl: LegCtl,
    task: JoinHandle<Result<(), Error>>,
    /// Cleared on stop, so a stopping WebRTC leg can't emit stale signalling events.
    events_on: Arc<AtomicBool>,
    started: Instant,
    live: bool,
    last_frame: Instant,
    nudged: bool,
}

impl Leg {
    fn spawn(id: LegId, kind: StreamKind, env: &LegEnv, sink: &SharedSink, emit: &OnEvent) -> Leg {
        let (ep, pin, token, timing, audio) = (env.ep.clone(), env.pin, env.token.clone(), env.timing, env.audio);
        let events_on = Arc::new(AtomicBool::new(true));
        let mut sink = sink.clone();
        let (ctl, task) = match kind {
            StreamKind::Direct => {
                let (tx, mut rx) = unbounded_channel();
                // Forces a first frame, so the start timeout also holds on a static screen.
                let _ = tx.send(MediaCtl::RequestKeyframe);
                let task =
                    tokio::spawn(async move { run_media(&ep, &pin, token.as_ref(), timing, &mut sink, &mut rx).await });
                (LegCtl::Direct(tx), task)
            }
            StreamKind::Mjpeg => {
                let task = tokio::spawn(async move { run_mjpeg(&ep, &pin, token.as_ref(), &mut sink).await });
                (LegCtl::Mjpeg, task)
            }
            StreamKind::WebRtc => {
                let (tx, mut rx) = unbounded_channel();
                let (emit, on) = (emit.clone(), events_on.clone());
                let task = tokio::spawn(async move {
                    let mut on_event = move |ev: WebRtcEvent| {
                        if !on.load(Ordering::Acquire) {
                            return;
                        }
                        match ev {
                            WebRtcEvent::Offer { sdp, stun, audio_available } => {
                                tracing::debug!("webrtc offer (audio {audio_available}): {sdp}");
                                emit(SessionEvent::WebRtcOffer { leg: id, sdp, stun });
                            }
                            WebRtcEvent::Candidate { mline, candidate } => {
                                emit(SessionEvent::WebRtcCandidate { leg: id, mline, candidate });
                            }
                            WebRtcEvent::Started => tracing::debug!("webrtc started"),
                        }
                    };
                    run_webrtc(&ep, &pin, token.as_ref(), timing, audio, &mut rx, &mut on_event).await
                });
                (LegCtl::WebRtc(tx), task)
            }
        };
        let now = Instant::now();
        Leg { id, kind, ctl, task, events_on, started: now, live: false, last_frame: now, nudged: false }
    }

    fn keyframe(&self) {
        match &self.ctl {
            LegCtl::Direct(tx) => {
                let _ = tx.send(MediaCtl::RequestKeyframe);
            }
            LegCtl::WebRtc(tx) => {
                let _ = tx.send(WebRtcCtl::KeyRequired);
            }
            LegCtl::Mjpeg => {}
        }
    }

    /// Stops the leg. Never waits long: Direct and MJPEG are cancelled at once; WebRTC closes its
    /// control channel and tears Janus down in the background, aborted after `WEBRTC_STOP`.
    async fn stop(self) {
        let Leg { ctl, task, events_on, .. } = self;
        events_on.store(false, Ordering::Release);
        match ctl {
            LegCtl::WebRtc(tx) => {
                drop(tx);
                let mut task = task;
                tokio::spawn(async move {
                    if timeout(WEBRTC_STOP, &mut task).await.is_err() {
                        task.abort();
                    }
                });
            }
            LegCtl::Direct(_) | LegCtl::Mjpeg => {
                // Awaiting the cancelled task guarantees the old leg pushes no frame after this returns.
                task.abort();
                let _ = task.await;
            }
        }
    }
}

/// How long a leg of `kind` gets to deliver its first frame.
fn start_timeout(timing: &Timing, kind: StreamKind) -> Duration {
    match kind {
        StreamKind::WebRtc => timing.webrtc_first_frame_timeout,
        StreamKind::Direct | StreamKind::Mjpeg => timing.first_frame_timeout,
    }
}

fn kind_of(mode: StreamMode) -> StreamKind {
    match mode {
        StreamMode::Auto | StreamMode::Direct => StreamKind::Direct,
        StreamMode::WebRtc => StreamKind::WebRtc,
        StreamMode::Mjpeg => StreamKind::Mjpeg,
    }
}

/// Owns the policy, the running leg and the per-leg timers.
pub(super) struct Video {
    policy: StreamPolicy,
    leg: Option<Leg>,
    /// A back-off retry waiting to start.
    retry: Option<(Instant, StreamKind)>,
    /// Consecutive failed attempts, for the back-off.
    failures: u32,
    /// The id of the last leg started.
    last_id: u64,
    sink: SharedSink,
    emit: OnEvent,
    timing: Timing,
}

impl Video {
    pub fn new(policy: StreamPolicy, sink: SharedSink, emit: OnEvent, timing: Timing) -> Self {
        Video { policy, leg: None, retry: None, failures: 0, last_id: 0, sink, emit, timing }
    }

    /// Changes the mode while no connection runs; it takes effect on the next connection.
    pub fn set_mode(&mut self, mode: StreamMode) {
        self.policy.set_mode(mode);
        self.failures = 0;
    }

    pub fn set_device_h264(&mut self, h264: Option<bool>) {
        self.policy.set_device_h264(h264);
    }

    pub fn live(&self) -> bool {
        self.leg.as_ref().is_some_and(|l| l.live)
    }

    /// Starts the leg the policy picks for a fresh connection (or after a mode change).
    pub async fn begin(&mut self, env: &LegEnv) {
        self.stop().await;
        match self.policy.start_kind() {
            Ok(kind) => self.start(kind, env),
            Err(reason) => {
                let kind = kind_of(self.policy.mode());
                tracing::info!("stream failed {}: {reason}", kind.label());
                (self.emit)(SessionEvent::StreamFailed { kind, reason: reason.into(), offer_auto: true });
            }
        }
    }

    pub async fn set_stream(&mut self, mode: StreamMode, env: &LegEnv) {
        self.stop().await;
        self.set_mode(mode);
        self.begin(env).await;
    }

    fn start(&mut self, kind: StreamKind, env: &LegEnv) {
        self.last_id += 1;
        let id = LegId(self.last_id);
        self.sink.begin_leg(kind, id);
        (self.emit)(SessionEvent::StreamStarting { kind, leg: id });
        self.leg = Some(Leg::spawn(id, kind, env, &self.sink, &self.emit));
    }

    /// Stops the running leg and cancels a pending retry.
    pub async fn stop(&mut self) {
        self.retry = None;
        if let Some(leg) = self.leg.take() {
            leg.stop().await;
        }
    }

    /// Resolves when the running leg's task ends; pending while no leg runs. The leg is gone afterwards.
    pub async fn done(&mut self) -> (StreamKind, Result<(), Error>) {
        let Some(leg) = &mut self.leg else { return std::future::pending().await };
        let r = (&mut leg.task).await;
        let kind = leg.kind;
        self.leg = None;
        (kind, r.unwrap_or_else(|e| Err(Error::Unreachable(e.to_string()))))
    }

    /// A frame of leg `id` was reported. Returns true when this made the current leg live.
    pub fn on_frame(&mut self, id: LegId) -> bool {
        let Some(leg) = self.leg.as_mut().filter(|l| l.id == id) else { return false };
        leg.last_frame = Instant::now();
        leg.nudged = false;
        if leg.live {
            return false;
        }
        leg.live = true;
        let kind = leg.kind;
        self.policy.on_live();
        self.failures = 0;
        tracing::info!("stream {}", kind.label());
        (self.emit)(SessionEvent::StreamActive(kind));
        true
    }

    /// The video source came back: a leg still waiting for its first frame gets a fresh start timeout.
    pub fn signal_back(&mut self) {
        if let Some(leg) = self.leg.as_mut().filter(|l| !l.live) {
            leg.started = Instant::now();
        }
    }

    /// When `on_timer` has something to do next. The start timeout is off while there is no signal.
    pub fn deadline(&self, no_signal: bool) -> Option<Instant> {
        if let Some((at, _)) = self.retry {
            return Some(at);
        }
        let leg = self.leg.as_ref()?;
        match (leg.live, leg.nudged) {
            (true, false) => Some(leg.last_frame + self.timing.live_nudge_after),
            (true, true) => None,
            (false, _) if no_signal => None,
            (false, _) => Some(leg.started + start_timeout(&self.timing, leg.kind)),
        }
    }

    pub async fn on_timer(&mut self, no_signal: bool, env: &LegEnv) {
        let now = Instant::now();
        if let Some((at, kind)) = self.retry
            && now >= at
        {
            self.retry = None;
            self.start(kind, env);
            return;
        }
        let timing = self.timing;
        let Some(leg) = self.leg.as_mut() else { return };
        let kind = leg.kind;
        if leg.live {
            if !leg.nudged && now >= leg.last_frame + timing.live_nudge_after {
                // Silence while live is normal on a static screen: ask once for a keyframe, never fail.
                leg.nudged = true;
                leg.keyframe();
            }
        } else if !no_signal && now >= leg.started + start_timeout(&timing, kind) {
            let reason = match kind {
                StreamKind::WebRtc => "WebRTC couldn't connect (network)",
                StreamKind::Direct | StreamKind::Mjpeg => "no video received",
            };
            self.fail(kind, reason.into(), env).await;
        }
    }

    pub fn keyframe(&self) {
        if let Some(leg) = &self.leg {
            leg.keyframe();
        }
    }

    /// Forwards `msg` to the WebRTC leg `id`; dropped when `id` isn't the current leg.
    pub fn webrtc(&self, id: LegId, msg: WebRtcCtl) {
        if let Some(Leg { ctl: LegCtl::WebRtc(tx), .. }) = self.leg.as_ref().filter(|l| l.id == id) {
            let _ = tx.send(msg);
        }
    }

    /// The viewer's `webrtcbin` gave up (ICE/DTLS).
    /// Ignored unless `id` is the current leg and it is WebRTC.
    pub async fn webrtc_failed(&mut self, id: LegId, reason: String, env: &LegEnv) {
        if self.leg.as_ref().is_some_and(|l| l.id == id && l.kind == StreamKind::WebRtc) {
            self.fail(StreamKind::WebRtc, reason, env).await;
        }
    }

    /// Records a failed attempt of `kind` and moves on as the policy says.
    pub async fn fail(&mut self, kind: StreamKind, reason: String, env: &LegEnv) {
        self.stop().await;
        tracing::info!("stream failed {}: {reason}", kind.label());
        self.failures += 1;
        match self.policy.on_failed() {
            PolicyStep::Switch(next) => {
                (self.emit)(SessionEvent::StreamFailed { kind, reason, offer_auto: false });
                self.start(next, env);
            }
            PolicyStep::Retry { kind: next, offer_auto } => {
                (self.emit)(SessionEvent::StreamFailed { kind, reason, offer_auto });
                let delay = backoff_delay(self.failures, self.timing.backoff_unit);
                self.retry = Some((Instant::now() + delay, next));
            }
        }
    }
}
