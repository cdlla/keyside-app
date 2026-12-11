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
use crate::janus::{AvRequest, WebRtcCtl, WebRtcEvent, run_webrtc, stun_for};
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
    /// The same for the reports of `FrameReporter::behind`.
    behind: AtomicU64,
    notify: Notify,
}

/// Tells the session that a video frame reached the viewer's video sink, which is the only liveness
/// signal of every leg, and when the viewer needs a keyframe. Cheap enough to call for every buffer: calls
/// between two session wake-ups collapse into one.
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

    /// The viewer fell behind on `leg` and shows nothing until a keyframe comes, so the session asks for one.
    /// Ignored for a leg that is no longer current.
    pub fn behind(&self, leg: LegId) {
        let flag = &self.0;
        if flag.behind.swap(leg.0, Ordering::AcqRel) != leg.0 {
            flag.notify.notify_one();
        }
    }
}

/// What a `FrameReporter` reported.
pub(super) enum Report {
    /// A frame of this leg was shown.
    Shown(LegId),
    /// The viewer waits for a keyframe of this leg.
    Behind(LegId),
}

/// The session's side of the frame flag.
#[derive(Clone, Default)]
pub(super) struct Frames(Arc<FrameFlag>);

impl Frames {
    pub fn reporter(&self) -> FrameReporter {
        FrameReporter(self.0.clone())
    }

    /// Resolves with something reported since the last call.
    pub async fn wait(&self) -> Report {
        loop {
            let id = self.0.behind.swap(0, Ordering::AcqRel);
            if id != 0 {
                return Report::Behind(LegId(id));
            }
            let id = self.0.seen.swap(0, Ordering::AcqRel);
            if id != 0 {
                return Report::Shown(LegId(id));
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

    fn end_leg(&mut self, leg: LegId) {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).end_leg(leg);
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
    /// When the start timeout began: at spawn, or for WebRTC when the answer went to the device (signalling
    /// before it has its own bounds). `None` until then.
    started: Option<Instant>,
    /// WebRTC: when the offer went to the viewer. Until the answer arrives the start timeout runs from here, so
    /// a viewer that never answers can't leave the leg blank forever.
    offered: Arc<Mutex<Option<Instant>>>,
    /// WebRTC: when to ask for a keyframe again while waiting for the first frame.
    next_key: Option<Instant>,
    live: bool,
    /// Started by the end of a pause, so the picture before it is still on the screen.
    resumed: bool,
    last_frame: Instant,
    nudged: bool,
}

impl Leg {
    /// When the start timeout of this leg expires: from the spawn (or the answer for WebRTC), or for WebRTC
    /// before its answer from the offer. `None` while signalling has not produced an offer yet.
    fn start_deadline(&self, timing: &Timing) -> Option<Instant> {
        let from = self.started.or_else(|| *self.offered.lock().unwrap_or_else(PoisonError::into_inner))?;
        Some(from + start_timeout(timing, self.kind))
    }

    /// `mic`: send the microphone (WebRTC only).
    fn spawn(
        id: LegId,
        kind: StreamKind,
        env: &LegEnv,
        mic: bool,
        sink: &SharedSink,
        emit: &OnEvent,
        wake: &Arc<Notify>,
    ) -> Leg {
        let (ep, pin, token, timing) = (env.ep.clone(), env.pin, env.token.clone(), env.timing);
        let want = AvRequest { audio: env.audio, mic };
        let events_on = Arc::new(AtomicBool::new(true));
        let offered = Arc::new(Mutex::new(None));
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
                let (emit, on, host) = (emit.clone(), events_on.clone(), env.ep.host.clone());
                let (offered, wake) = (offered.clone(), wake.clone());
                let task = tokio::spawn(async move {
                    let mut on_event = move |ev: WebRtcEvent| {
                        if !on.load(Ordering::Acquire) {
                            return;
                        }
                        match ev {
                            WebRtcEvent::Offer { sdp, stun, features, sent } => {
                                tracing::debug!("webrtc offer (features {features:?}, sent {sent:?}): {sdp}");
                                *offered.lock().unwrap_or_else(PoisonError::into_inner) = Some(Instant::now());
                                wake.notify_one();
                                emit(SessionEvent::WebRtcOffer {
                                    leg: id,
                                    sdp,
                                    stun: stun_for(&host, stun),
                                    features,
                                    sent,
                                });
                            }
                            WebRtcEvent::Candidate { mline, candidate } => {
                                emit(SessionEvent::WebRtcCandidate { leg: id, mline, candidate });
                            }
                            WebRtcEvent::Started => tracing::debug!("webrtc started"),
                        }
                    };
                    run_webrtc(&ep, &pin, token.as_ref(), timing, want, &mut rx, &mut on_event).await
                });
                (LegCtl::WebRtc(tx), task)
            }
        };
        let now = Instant::now();
        let started = (kind != StreamKind::WebRtc).then_some(now);
        Leg {
            id,
            kind,
            ctl,
            task,
            events_on,
            started,
            offered,
            next_key: None,
            live: false,
            resumed: false,
            last_frame: now,
            nudged: false,
        }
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
    /// Nobody can see the picture: no leg runs but WebRTC, which may be playing sound.
    paused: bool,
    /// The kind to start when the pause ends.
    parked: Option<StreamKind>,
    /// Send the microphone on the WebRTC leg. Only `set_mic` sets it; every leg start except `restart` clears it.
    mic: bool,
    sink: SharedSink,
    emit: OnEvent,
    timing: Timing,
    /// Woken when a WebRTC offer is emitted, so the session loop re-reads `deadline`.
    offer_wake: Arc<Notify>,
}

impl Video {
    pub fn new(policy: StreamPolicy, sink: SharedSink, emit: OnEvent, timing: Timing) -> Self {
        Video {
            policy,
            leg: None,
            retry: None,
            failures: 0,
            paused: false,
            parked: None,
            mic: false,
            sink,
            emit,
            timing,
            offer_wake: Arc::default(),
        }
    }

    /// Changes the mode while no connection runs; it takes effect on the next connection.
    pub fn set_mode(&mut self, mode: StreamMode) {
        self.policy.set_mode(mode);
        self.failures = 0;
        self.mic = false;
    }

    /// Pauses or resumes while no connection runs; it applies to the next one.
    pub fn note_paused(&mut self, on: bool) {
        self.paused = on;
    }

    /// Pauses: stops the running leg, and lets none start but WebRTC. Or resumes: starts the leg that was stopped
    /// or held back. A pause is not a failure, and the picture before it counts as live (see `live`).
    pub async fn set_paused(&mut self, on: bool, env: &LegEnv) {
        if self.paused == on {
            return;
        }
        self.paused = on;
        tracing::info!("video {}", if on { "paused" } else { "resumed" });
        if on {
            if let Some(kind) = self.leg.as_ref().map(|l| l.kind).filter(|k| *k != StreamKind::WebRtc) {
                self.stop().await;
                self.parked = Some(kind);
            }
        } else if let Some(kind) = self.parked.take() {
            self.start(kind, env);
            if let Some(leg) = &mut self.leg {
                leg.resumed = true;
            }
        }
    }

    /// A new connection starts: failures of the previous one don't count (Auto keeps its sticky kind).
    pub fn on_connect(&mut self) {
        self.failures = 0;
        self.policy.reset_failures();
        self.mic = false;
    }

    fn on_webrtc(&self) -> bool {
        self.leg.as_ref().is_some_and(|l| l.kind == StreamKind::WebRtc)
    }

    /// Replaces a running WebRTC leg with a new one (new `LegId`) that asks for `env.audio` and `self.mic`. Not a
    /// failure: no `StreamFailed`, the failure count and the policy are untouched. Does nothing on other kinds.
    pub async fn restart(&mut self, env: &LegEnv) {
        if self.on_webrtc() {
            self.stop().await;
            self.start_with_mic(StreamKind::WebRtc, env);
        }
    }

    /// Stops the running leg for a streamer reset and starts the same kind again after `delay`, through the
    /// retry slot (so `on_timer` starts it, with the mic off and the sound setting of that moment). Invariants:
    /// - the kind is read before `stop()`, which clears a pending retry: the running leg's kind, else the pending
    ///   retry's kind, else the kind a pause holds back;
    /// - not a failure: the failure count and the policy's are zeroed, no `StreamFailed` is emitted, and Auto
    ///   keeps its kind;
    /// - the sink's `end_leg` is called exactly once for the stopped leg, through `stop()`;
    /// - with none of these it does nothing.
    pub async fn restart_after(&mut self, delay: Duration) {
        let running = self.leg.as_ref().map(|l| l.kind);
        let Some(kind) = running.or(self.retry.map(|(_, k)| k)).or(self.parked) else { return };
        self.stop().await;
        self.failures = 0;
        self.policy.reset_failures();
        tracing::info!("stream {} restarts after a streamer reset", kind.label());
        self.retry = Some((Instant::now() + delay, kind));
    }

    /// The sound setting in `env` changed: a running WebRTC leg restarts to ask for it (keeping the mic). Other
    /// kinds carry no sound; the next WebRTC leg picks it up from `env`.
    pub async fn on_audio_change(&mut self, env: &LegEnv) {
        self.restart(env).await;
    }

    /// Turns the microphone on or off by restarting the running WebRTC leg; ignored on other kinds, and when the
    /// mic is already `on` (no restart, so no blink).
    pub async fn set_mic(&mut self, on: bool, env: &LegEnv) {
        if !self.on_webrtc() {
            tracing::debug!("mic ignored: not WebRTC");
            return;
        }
        if self.mic == on {
            tracing::debug!("mic unchanged");
            return;
        }
        self.mic = on;
        self.restart(env).await;
    }

    pub fn set_device_h264(&mut self, h264: Option<bool>) {
        self.policy.set_device_h264(h264);
    }

    /// Notified whenever a WebRTC offer is emitted (the start timeout then begins).
    pub fn offer_wake(&self) -> Arc<Notify> {
        self.offer_wake.clone()
    }

    /// Whether there is a picture: the leg delivers frames, or it is paused, or it starts again after a pause.
    pub fn live(&self) -> bool {
        self.parked.is_some() || self.leg.as_ref().is_some_and(|l| l.live || l.resumed)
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

    /// Starts a leg with the mic off. Every leg start goes through here (a new connection, a stream switch, an
    /// Auto move, a retry) except `restart`, so the mic never comes back without `set_mic`.
    fn start(&mut self, kind: StreamKind, env: &LegEnv) {
        self.mic = false;
        self.start_with_mic(kind, env);
    }

    /// Starts a leg that keeps the current mic flag, or holds it back until a pause ends.
    fn start_with_mic(&mut self, kind: StreamKind, env: &LegEnv) {
        if self.paused && kind != StreamKind::WebRtc {
            self.parked = Some(kind);
            return;
        }
        let id = LegId::next();
        self.sink.begin_leg(kind, id);
        (self.emit)(SessionEvent::StreamStarting { kind, leg: id, mic: self.mic });
        self.leg = Some(Leg::spawn(id, kind, env, self.mic, &self.sink, &self.emit, &self.offer_wake));
    }

    /// Stops the running leg and cancels a pending retry or one held back by a pause. The sink is told the leg ended
    /// (`end_leg`), so what it holds for the leg goes now, not when a next leg starts (there may be none: a
    /// reconnect, a retry wait).
    pub async fn stop(&mut self) {
        self.retry = None;
        self.parked = None;
        if let Some(leg) = self.leg.take() {
            self.sink.end_leg(leg.id);
            leg.stop().await;
        }
    }

    /// Resolves when the running leg's task ends; pending while no leg runs. The leg is gone afterwards, and the
    /// sink is told so (`end_leg`).
    pub async fn done(&mut self) -> (StreamKind, Result<(), Error>) {
        let Some(leg) = &mut self.leg else { return std::future::pending().await };
        let r = (&mut leg.task).await;
        let (kind, id) = (leg.kind, leg.id);
        self.leg = None;
        self.sink.end_leg(id);
        (kind, r.unwrap_or_else(|e| Err(Error::Unreachable(e.to_string()))))
    }

    /// A frame of leg `id` was reported.
    pub fn on_frame(&mut self, id: LegId) {
        let Some(leg) = self.leg.as_mut().filter(|l| l.id == id) else { return };
        leg.last_frame = Instant::now();
        leg.nudged = false;
        if leg.live {
            return;
        }
        leg.live = true;
        leg.next_key = None;
        let kind = leg.kind;
        self.policy.on_live();
        self.failures = 0;
        tracing::info!("stream {}", kind.label());
        (self.emit)(SessionEvent::StreamActive(kind));
    }

    /// The viewer waits for a keyframe of leg `id`.
    pub fn on_behind(&self, id: LegId) {
        if let Some(leg) = self.leg.as_ref().filter(|l| l.id == id) {
            leg.keyframe();
        }
    }

    /// The video source came back: a leg still waiting for its first frame gets a fresh start timeout.
    pub fn signal_back(&mut self) {
        if let Some(leg) = self.leg.as_mut().filter(|l| !l.live && l.started.is_some()) {
            leg.started = Some(Instant::now());
        }
    }

    /// When `on_timer` has something to do next. The start timeout is off while there is no signal.
    pub fn deadline(&self, no_signal: bool) -> Option<Instant> {
        if let Some((at, _)) = self.retry {
            return Some(at);
        }
        let leg = self.leg.as_ref()?;
        if leg.live {
            return (!leg.nudged).then(|| leg.last_frame + self.timing.live_nudge_after);
        }
        let start = leg.start_deadline(&self.timing).filter(|_| !no_signal);
        [start, leg.next_key].into_iter().flatten().min()
    }

    /// `ws_alive`: `/api/ws` answered pings lately (see `fail_or_retry`).
    pub async fn on_timer(&mut self, no_signal: bool, ws_alive: bool, env: &LegEnv) {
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
            return;
        }
        if leg.next_key.is_some_and(|t| now >= t) {
            // A static screen may send no frame at all until the device gets a keyframe request that arrives
            // after the media path is up.
            leg.next_key = Some(now + timing.webrtc_key_every);
            leg.keyframe();
        }
        if !no_signal && leg.start_deadline(&timing).is_some_and(|t| now >= t) {
            let reason = match kind {
                StreamKind::WebRtc => "WebRTC couldn't connect (network)",
                StreamKind::Direct | StreamKind::Mjpeg => "no video received",
            };
            self.fail_or_retry(kind, reason.into(), ws_alive, env).await;
        }
    }

    pub fn keyframe(&self) {
        if let Some(leg) = &self.leg {
            leg.keyframe();
        }
    }

    /// Forwards `msg` to the WebRTC leg `id`; dropped when `id` isn't the current leg. Forwarding the answer
    /// starts the leg's start timeout and its keyframe requests.
    pub fn webrtc(&mut self, id: LegId, msg: WebRtcCtl) {
        let every = self.timing.webrtc_key_every;
        let Some(leg) = self.leg.as_mut().filter(|l| l.id == id) else { return };
        let LegCtl::WebRtc(tx) = &leg.ctl else { return };
        let answer = matches!(msg, WebRtcCtl::Answer(_));
        if tx.send(msg).is_ok() && answer && leg.started.is_none() {
            let now = Instant::now();
            leg.started = Some(now);
            leg.next_key = Some(now + every);
        }
    }

    /// The viewer's `webrtcbin` gave up (ICE/DTLS).
    /// Ignored unless `id` is the current leg and it is WebRTC.
    pub async fn webrtc_failed(&mut self, id: LegId, reason: String, ws_alive: bool, env: &LegEnv) {
        if self.leg.as_ref().is_some_and(|l| l.id == id && l.kind == StreamKind::WebRtc) {
            self.fail_or_retry(StreamKind::WebRtc, reason, ws_alive, env).await;
        }
    }

    /// A leg of `kind` failed. While `/api/ws` is silent too (`!ws_alive`) the network is the likely cause, not
    /// the stream: the attempt doesn't count, the same kind runs again after the back-off and `/api/ws` decides
    /// whether the connection is gone.
    pub async fn fail_or_retry(&mut self, kind: StreamKind, reason: String, ws_alive: bool, env: &LegEnv) {
        if ws_alive {
            return self.fail(kind, reason, env).await;
        }
        self.stop().await;
        tracing::info!("stream lost {}: {reason} (/api/ws silent too, retrying)", kind.label());
        self.failures += 1;
        let delay = backoff_delay(self.failures, self.timing.backoff_unit);
        self.retry = Some((Instant::now() + delay, kind));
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
