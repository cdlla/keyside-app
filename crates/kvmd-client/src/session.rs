//! Session supervisor: login, the `/api/ws` control connection for the whole session, one swappable video
//! leg at a time, status reporting and reconnect with back-off.

mod video;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use http::Method;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio::time::{Instant, timeout};

pub use self::video::FrameReporter;
use self::video::{Frames, LegEnv, Report, SharedSink, Video};
use crate::Error;
use crate::auth::{AuthToken, Credentials, login};
use crate::device::{self, DeviceCall, UploadProgress, UploadRequest, query_escape, reply_error};
use crate::hid::event::InputEvent;
use crate::http::https_request;
use crate::input::{InputEnd, InputMsg, run_input};
use crate::janus::{AvFeatures, AvRequest, WebRtcCtl};
use crate::media::FrameSink;
use crate::proto::device::{AtxState, GpioState, MsdState, StreamerSettings};
use crate::proto::kvmd::{HidState, Keymaps, KvmdEvent};
use crate::stream::{LocalSupport, StreamKind, StreamMode, StreamPolicy};
use crate::timing::Timing;
use crate::tls::{Endpoint, Fingerprint};

/// How long shutdown waits for queued input to be flushed to the server.
const SHUTDOWN_FLUSH: Duration = Duration::from_millis(500);
/// How long a `reconnect_now` waits for the input connection to reach its `Drain` marker, for when the socket is
/// stalled and the queued input can't be sent. A healthy reconnect never waits for it: it ends at the marker.
const RECONNECT_STALL: Duration = Duration::from_millis(500);

/// When a leg's task ends, how long `/api/ws` gets to show that the whole connection was closed. If `/api/ws`
/// ends within it, this is a connection drop: the session reconnects and keeps the sticky leg. Otherwise the
/// leg alone failed (or, with `/api/ws` silent too, the network did; see `ConnState::ws_alive`) and the policy
/// picks the next one after applying queued `/api/ws` events. While it runs only `/api/ws` is polled, so
/// commands, frame reports and shutdown wait up to this long.
const LEG_FAIL_GRACE: Duration = Duration::from_millis(250);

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
    /// The user's stream choice.
    pub stream: StreamMode,
    /// What the viewer can play.
    pub local: LocalSupport,
    /// Ask for audio over WebRTC when the device has it.
    pub audio: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum SessionStatus {
    Connecting,
    /// The current video leg delivers frames.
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
    /// A leg of this kind is about to start; build its video branch now and tag its frame reports with `leg`.
    /// `mic` is whether this leg asks the device for the microphone (the session's mic flag it starts with; a
    /// leg started afresh, after a failure, a reconnect, a stream switch or a streamer reset, starts with it off).
    StreamStarting {
        kind: StreamKind,
        leg: LegId,
        mic: bool,
    },
    /// The leg delivered its first frame.
    StreamActive(StreamKind),
    /// An attempt failed. `offer_auto` asks for the fixed-choice banner.
    StreamFailed {
        kind: StreamKind,
        reason: String,
        offer_auto: bool,
    },
    /// The device's WebRTC offer; answer with `SessionHandle::webrtc_answer`. `features` is what the device has;
    /// `sent` is what this leg asked for and the offer carries (sound, and whether this leg takes the microphone).
    WebRtcOffer {
        leg: LegId,
        sdp: String,
        stun: Option<String>,
        features: AvFeatures,
        sent: AvRequest,
    },
    /// A remote ICE candidate.
    WebRtcCandidate {
        leg: LegId,
        mline: u32,
        candidate: String,
    },
    /// `/api/ws` is up (true, after its first `loop` or device-state event) or the connection ended (false).
    /// Device calls are only worth offering while online.
    DeviceOnline(bool),
    /// The device's keyboard layouts, after every `hid_keymaps` event.
    Keymaps(Keymaps),
    /// Merged ATX state, after every `atx` event.
    Atx(AtxState),
    /// Merged mass-storage state, after every `msd` event.
    Msd(MsdState),
    /// Merged GPIO state, after every `gpio` event.
    Gpio(GpioState),
    /// Streamer features, limits and parameters, when they change.
    StreamerSettings(StreamerSettings),
}

/// Identifies one started leg. Commands and frame reports carrying a leg that is no longer current are ignored.
/// Unique in the process, not only in a session: a late `end_leg` of a closing session can't touch the next
/// session's leg.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct LegId(u64);

impl LegId {
    /// A fresh id, never handed out before in this process (from 1; 0 means none in `FrameReporter`).
    fn next() -> Self {
        static LAST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        Self(LAST.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1)
    }

    /// A leg id with a chosen number, for tests of sinks and reporters (sessions number legs from 1).
    #[doc(hidden)]
    pub fn for_test(n: u64) -> Self {
        Self(n)
    }
}

type OnEvent = Arc<dyn Fn(SessionEvent) + Send + Sync>;

/// Receives the outcome of `SessionHandle::print_text`, exactly once.
pub type PrintDone = Box<dyn FnOnce(Result<(), Error>) + Send>;

/// Receives the outcome of `SessionHandle::device_call`, exactly once.
pub type DeviceDone = Box<dyn FnOnce(Result<(), Error>) + Send>;

/// Receives the outcome of `SessionHandle::save_snapshot` (the bytes written), exactly once.
pub type SnapshotDone = Box<dyn FnOnce(Result<u64, Error>) + Send>;

/// Cancels an upload started with `SessionHandle::upload_image` when `cancel()`ed or dropped.
#[must_use = "dropping an UploadCancel cancels the upload"]
pub struct UploadCancel(Option<oneshot::Sender<()>>);

impl UploadCancel {
    /// Stops the upload: the connection is dropped, so kvmd removes the partial image, and the upload's `done`
    /// gets `Error::Cancelled` (unless it already finished).
    pub fn cancel(mut self) {
        self.stop();
    }

    fn stop(&mut self) {
        if let Some(tx) = self.0.take() {
            let _ = tx.send(());
        }
    }
}

impl Drop for UploadCancel {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Commands from the handle to the running session.
enum Cmd {
    Keyframe,
    SetStream(StreamMode),
    SetPaused(bool),
    WebRtc(LegId, WebRtcCtl),
    WebRtcFailed(LegId, String),
    SetAudio(bool),
    SetMic(bool),
    PrintText(String, Option<String>, PrintDone),
    Device(DeviceCall, DeviceDone),
    Snapshot(PathBuf, SnapshotDone),
    Upload(UploadRequest, UploadProgress, oneshot::Receiver<()>, DeviceDone),
    ResetStreamer(DeviceDone),
}

/// Answers `cmd` with `e` if it carries a `done`; drops it otherwise.
fn fail(cmd: Cmd, e: Error) {
    match cmd {
        Cmd::PrintText(_, _, done) => done(Err(e)),
        Cmd::Device(_, done) => done(Err(e)),
        Cmd::Snapshot(_, done) => done(Err(e)),
        Cmd::Upload(_, _, _, done) => done(Err(e)),
        Cmd::ResetStreamer(done) => done(Err(e)),
        Cmd::Keyframe
        | Cmd::SetStream(_)
        | Cmd::SetPaused(_)
        | Cmd::WebRtc(..)
        | Cmd::WebRtcFailed(..)
        | Cmd::SetAudio(_)
        | Cmd::SetMic(_) => {}
    }
}

/// Applies a command received while no connection runs: only a stream change, a pause and the sound setting
/// (`audio`, the session's `SessionConfig::audio`) matter then. Keyframe, WebRTC and mic commands are dropped on
/// purpose: they belong to a leg that no longer exists, and the next connection starts with the mic off. Prints,
/// device calls, streamer resets, snapshots and uploads fail at once.
fn absorb(video: &mut Video, audio: &mut bool, cmd: Cmd) {
    match cmd {
        Cmd::SetStream(mode) => video.set_mode(mode),
        Cmd::SetPaused(on) => video.note_paused(on),
        Cmd::SetAudio(on) => {
            tracing::info!("sound {}", if on { "on" } else { "off" });
            *audio = on;
        }
        cmd => fail(cmd, Error::Unreachable("not connected".into())),
    }
}

/// Types `text` on the remote machine through `/api/hid/print`. The text is never logged above debug level.
async fn print_text(
    ep: Endpoint,
    pin: Fingerprint,
    token: Option<AuthToken>,
    text: String,
    keymap: Option<String>,
) -> Result<(), Error> {
    let cookie = token.map(|t| t.cookie_header());
    let mut headers = vec![("Content-Type", "text/plain; charset=utf-8")];
    if let Some(c) = &cookie {
        headers.push(("Cookie", c));
    }
    let path = print_path(keymap.as_deref());
    let reply = https_request(&ep, &pin, Method::POST, &path, &headers, text.into_bytes()).await?;
    match reply.status {
        200 => Ok(()),
        status => Err(reply_error(status, &reply.body)),
    }
}

/// The `/api/hid/print` path: unlimited length, plus the layout when one is chosen.
pub fn print_path(keymap: Option<&str>) -> String {
    match keymap {
        Some(k) => format!("/api/hid/print?limit=0&keymap={}", query_escape(k)),
        None => "/api/hid/print?limit=0".to_owned(),
    }
}

pub struct SessionHandle {
    input: UnboundedSender<InputMsg>,
    cmds: UnboundedSender<Cmd>,
    reconnect: UnboundedSender<()>,
    shutdown: oneshot::Sender<()>,
    task: JoinHandle<()>,
    on_event: OnEvent,
    frames: FrameReporter,
}

impl SessionHandle {
    /// Queues an input event. Events queued while disconnected are discarded.
    pub fn send(&self, ev: InputEvent) {
        let _ = self.input.send(InputMsg::Event(ev));
    }

    pub fn request_keyframe(&self) {
        let _ = self.cmds.send(Cmd::Keyframe);
    }

    /// Pauses the video while nobody can see it, until `set_paused(false)`: the Direct or MJPEG leg stops, so the
    /// device has nothing to send and old frames can't pile up, and a fresh one starts afterwards. A WebRTC leg goes
    /// on, since it may be playing sound. Kept across reconnects. The status stays `Live`, and input is not
    /// interrupted.
    pub fn set_paused(&self, on: bool) {
        let _ = self.cmds.send(Cmd::SetPaused(on));
    }

    /// Switches the stream: stops the current leg and starts one for `mode`. Input is not interrupted.
    pub fn set_stream(&self, mode: StreamMode) {
        let _ = self.cmds.send(Cmd::SetStream(mode));
    }

    /// Play sound (`SessionConfig::audio`) for the rest of the session. A running WebRTC leg is restarted to ask
    /// for it (a restart is not a failure, and keeps the mic as it is); otherwise it applies to the next WebRTC leg.
    /// Input is not interrupted.
    pub fn set_audio(&self, on: bool) {
        let _ = self.cmds.send(Cmd::SetAudio(on));
    }

    /// Sends the microphone to the device, or stops it. Only a running WebRTC leg can carry it: that leg is
    /// restarted with the mic on or off (not a failure). Ignored otherwise. The mic is turned off by every other
    /// leg start: a new connection, a reconnect, a stream switch or a retry. Input is not interrupted.
    pub fn set_mic(&self, on: bool) {
        let _ = self.cmds.send(Cmd::SetMic(on));
    }

    /// The reporter the viewer calls for every frame that reaches its video sink.
    pub fn frame_reporter(&self) -> FrameReporter {
        self.frames.clone()
    }

    /// The local SDP answer to leg `leg`'s `WebRtcOffer`. The `webrtc_*` calls are ignored unless `leg` is the
    /// current leg.
    pub fn webrtc_answer(&self, leg: LegId, sdp: String) {
        let _ = self.cmds.send(Cmd::WebRtc(leg, WebRtcCtl::Answer(sdp)));
    }

    pub fn webrtc_candidate(&self, leg: LegId, mline: u32, candidate: String) {
        let _ = self.cmds.send(Cmd::WebRtc(leg, WebRtcCtl::Candidate { mline, candidate }));
    }

    pub fn webrtc_candidates_done(&self, leg: LegId) {
        let _ = self.cmds.send(Cmd::WebRtc(leg, WebRtcCtl::CandidatesDone));
    }

    /// The local WebRTC peer of `leg` gave up (ICE/DTLS failure); that leg fails with `reason`.
    pub fn webrtc_failed(&self, leg: LegId, reason: String) {
        let _ = self.cmds.send(Cmd::WebRtcFailed(leg, reason));
    }

    /// Types `text` on the remote machine. `done` is called exactly once: with the outcome while connected, or
    /// at once with `Error::Unreachable` when the session is not connected. Never blocks input or video. kvmd
    /// answers once it has accepted the text, which can be before the remote machine has finished typing it.
    /// `keymap` is the layout name to type with; `None` uses the device's default.
    pub fn print_text(&self, text: String, keymap: Option<String>, done: PrintDone) {
        if let Err(e) = self.cmds.send(Cmd::PrintText(text, keymap, done)) {
            fail(e.0, Error::Unreachable("session closed".into()));
        }
    }

    /// Performs a device action. `done` is called exactly once: with the outcome while connected, or at once with
    /// `Error::Unreachable` when the session is not connected. Never blocks input or video.
    pub fn device_call(&self, call: DeviceCall, done: DeviceDone) {
        if let Err(e) = self.cmds.send(Cmd::Device(call, done)) {
            fail(e.0, Error::Unreachable("session closed".into()));
        }
    }

    /// Resets the device's video streamer (ustreamer), the usual fix for a black or frozen picture. The running
    /// leg stops first and the same kind starts again after `Timing::streamer_reset_settle`; the drop is not a
    /// failure, so Auto keeps its kind and no `StreamFailed` is emitted. The mic is off on the new leg, as on every
    /// leg start but a restart. `done` is called exactly once: with the POST's outcome while connected (the leg
    /// restarts either way), or at once with `Error::Unreachable` when the session is not connected. Never blocks
    /// input.
    pub fn reset_streamer(&self, done: DeviceDone) {
        if let Err(e) = self.cmds.send(Cmd::ResetStreamer(done)) {
            fail(e.0, Error::Unreachable("session closed".into()));
        }
    }

    /// Saves kvmd's current frame to `dest` (through `dest` + `.part`, renamed when complete). `done` is called
    /// exactly once with the byte count or the error; at once with `Error::Unreachable` when not connected.
    pub fn save_snapshot(&self, dest: PathBuf, done: SnapshotDone) {
        if let Err(e) = self.cmds.send(Cmd::Snapshot(dest, done)) {
            fail(e.0, Error::Unreachable("session closed".into()));
        }
    }

    /// Uploads an image file to kvmd's mass storage (see `device::upload`), on its own connection that outlives
    /// `/api/ws` reconnects. `progress` reports the bytes sent; `done` is called exactly once with the outcome, at
    /// once with `Error::Unreachable` when the session is not connected. Dropping or `cancel()`ing the returned
    /// `UploadCancel` cancels the upload, and kvmd removes the partial image.
    pub fn upload_image(&self, req: UploadRequest, progress: UploadProgress, done: DeviceDone) -> UploadCancel {
        let (tx, rx) = oneshot::channel();
        if let Err(e) = self.cmds.send(Cmd::Upload(req, progress, rx, done)) {
            fail(e.0, Error::Unreachable("session closed".into()));
        }
        UploadCancel(Some(tx))
    }

    /// Skips a pending back-off sleep, or tears down the current connection and connects again. Input already
    /// queued (key and button releases) is sent on the current connection first, in order; a stalled socket is
    /// given up after `RECONNECT_STALL`.
    pub fn reconnect_now(&self) {
        // Marker first: when the supervisor wakes, the marker is already behind every earlier event.
        let _ = self.input.send(InputMsg::Drain);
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
    let (cmd_tx, cmd_rx) = unbounded_channel();
    let (reconnect_tx, reconnect_rx) = unbounded_channel();
    let (shutdown_tx, shutdown_rx) = oneshot::channel();
    let frames = Frames::default();
    let reporter = frames.reporter();
    let policy = StreamPolicy::new(cfg.stream, cfg.local);
    let video = Video::new(policy, SharedSink::new(sink), on_event.clone(), cfg.timing);
    let sup = Supervisor {
        cfg,
        emit: on_event.clone(),
        video,
        frames,
        input: input_rx,
        cmds: cmd_rx,
        reconnect: reconnect_rx,
        shutdown: shutdown_rx,
    };
    let task = rt.spawn(sup.run());
    SessionHandle {
        input: input_tx,
        cmds: cmd_tx,
        reconnect: reconnect_tx,
        shutdown: shutdown_tx,
        task,
        on_event,
        frames: reporter,
    }
}

/// Why one connection ended.
#[derive(Debug)]
enum End {
    Shutdown,
    ReconnectNow,
    Failed(Error),
}

struct Supervisor {
    cfg: SessionConfig,
    emit: OnEvent,
    video: Video,
    frames: Frames,
    input: UnboundedReceiver<InputMsg>,
    cmds: UnboundedReceiver<Cmd>,
    reconnect: UnboundedReceiver<()>,
    shutdown: oneshot::Receiver<()>,
}

fn input_end(r: Result<InputEnd, Error>) -> End {
    match r {
        Ok(InputEnd::Closed) => End::Shutdown,
        Ok(InputEnd::Drained) => End::ReconnectNow,
        Err(e) => End::Failed(e),
    }
}

/// Waits for `input` to reach the reconnect marker, at most `limit`. Whatever happens, the connection ends
/// with `End::ReconnectNow`: the user asked for it.
async fn drain_for_reconnect<F>(input: F, limit: Duration) -> End
where
    F: Future<Output = Result<InputEnd, Error>>,
{
    let _ = timeout(limit, input).await;
    End::ReconnectNow
}

fn drain<T>(rx: &mut UnboundedReceiver<T>) {
    while rx.try_recv().is_ok() {}
}

async fn sleep_until(at: Option<Instant>) {
    match at {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending().await,
    }
}

/// Splits a leg's end into a connection-ending error or the reason the leg alone failed.
fn leg_end(r: Result<(), Error>) -> Result<String, Error> {
    match r {
        Err(e @ (Error::CertificateChanged { .. } | Error::LoginRefused | Error::AuthRequired)) => Err(e),
        Err(Error::NoH264) => Ok("not offered by this PiKVM".into()),
        Err(e) => {
            tracing::debug!("stream leg ended: {e}");
            Ok("connection failed".into())
        }
        Ok(()) => Ok("connection failed".into()),
    }
}

/// `/api/ws` state of the current connection.
struct ConnState {
    hid: HidState,
    atx: AtxState,
    msd: MsdState,
    gpio: GpioState,
    /// `None` until the first `streamer` event with settings.
    streamer: Option<StreamerSettings>,
    /// Whether `DeviceOnline(true)` was emitted for this connection.
    online: bool,
    no_signal: bool,
    /// When `/api/ws` last answered a ping (initially: when the connection started).
    last_pong: Instant,
}

impl ConnState {
    fn new() -> Self {
        ConnState {
            hid: HidState::default(),
            atx: AtxState::default(),
            msd: MsdState::default(),
            gpio: GpioState::default(),
            streamer: None,
            online: false,
            no_signal: false,
            last_pong: Instant::now(),
        }
    }

    /// Whether `/api/ws` answered a ping within the last two ping intervals (at least 500 ms, so fast test timings
    /// don't flap). A leg that fails while it is
    /// silent most likely lost the network with it, which is no reason to give up on the stream.
    fn ws_alive(&self, ping_every: Duration) -> bool {
        self.last_pong.elapsed() <= (ping_every * 2).max(Duration::from_millis(500))
    }

    /// Applies an event `/api/ws` received `at`.
    fn apply(&mut self, (at, ev): (Instant, KvmdEvent), video: &mut Video, emit: &OnEvent) {
        if !self.online && marks_online(&ev) {
            self.online = true;
            emit(SessionEvent::DeviceOnline(true));
        }
        match ev {
            KvmdEvent::Pong => self.last_pong = self.last_pong.max(at),
            KvmdEvent::Loop { .. } => {}
            KvmdEvent::Atx(v) => {
                self.atx.apply(&v);
                emit(SessionEvent::Atx(self.atx.clone()));
            }
            KvmdEvent::Msd(v) => {
                self.msd.apply(&v);
                emit(SessionEvent::Msd(self.msd.clone()));
            }
            KvmdEvent::Gpio(v) => {
                self.gpio.apply(&v);
                emit(SessionEvent::Gpio(self.gpio.clone()));
            }
            KvmdEvent::Hid(p) => {
                self.hid.apply(&p);
                emit(SessionEvent::Hid(self.hid.clone()));
            }
            KvmdEvent::Streamer(p) => {
                if let Some(online) = p.source_online {
                    if self.no_signal && online {
                        video.signal_back();
                    }
                    self.no_signal = !online;
                }
                if p.h264.is_some() {
                    video.set_device_h264(p.h264);
                }
                if let Some(v) = &p.settings {
                    let first = self.streamer.is_none();
                    let settings = self.streamer.get_or_insert_with(StreamerSettings::default);
                    if settings.apply(v) || first {
                        emit(SessionEvent::StreamerSettings(settings.clone()));
                    }
                }
            }
            KvmdEvent::HidKeymaps(k) => emit(SessionEvent::Keymaps(k)),
            KvmdEvent::Unknown => {}
        }
    }
}

/// Whether `ev` shows the device is online: kvmd's `loop`, or any device state. kvmd sends `loop` on every
/// connection, but a kvmd-compatible device may not, and its state events prove the same thing. A pong only shows
/// the socket is up, and an unknown event isn't the device's state.
fn marks_online(ev: &KvmdEvent) -> bool {
    !matches!(ev, KvmdEvent::Pong | KvmdEvent::Unknown)
}

impl Supervisor {
    fn status(&self, s: SessionStatus) {
        (self.emit)(SessionEvent::Status(s));
    }

    /// Applies commands queued while no connection runs.
    fn absorb_commands(&mut self) {
        while let Ok(cmd) = self.cmds.try_recv() {
            absorb(&mut self.video, &mut self.cfg.audio, cmd);
        }
    }

    /// Ends the session's command intake: queued prints and device calls are answered, so every `done` is
    /// called once.
    fn finish(&mut self) {
        self.cmds.close();
        while let Ok(cmd) = self.cmds.try_recv() {
            fail(cmd, Error::Unreachable("session closed".into()));
        }
    }

    async fn run(mut self) {
        self.run_loop().await;
        self.finish();
    }

    async fn run_loop(&mut self) {
        self.status(SessionStatus::Connecting);
        // `None`: not logged in. `Some(None)`: the server has authentication disabled.
        let mut token: Option<Option<AuthToken>> = None;
        let mut attempt = 0u32;
        let mut relogin_used = false;
        loop {
            drain(&mut self.input);
            drain(&mut self.reconnect);
            self.absorb_commands();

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
                    // Field borrows, so `absorb` can store the sound setting meanwhile.
                    let attempt_login = login(&self.cfg.endpoint, &self.cfg.pin, &self.cfg.credentials);
                    tokio::pin!(attempt_login);
                    let r = loop {
                        tokio::select! {
                            r = &mut attempt_login => break Some(r),
                            _ = &mut self.shutdown => break None,
                            Some(cmd) = self.cmds.recv() => absorb(&mut self.video, &mut self.cfg.audio, cmd),
                        }
                    };
                    match r {
                        Some(Ok(t)) => {
                            token = Some(t);
                            (self.emit)(SessionEvent::LoginSucceeded);
                            continue;
                        }
                        Some(Err(e)) => End::Failed(e),
                        None => End::Shutdown,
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
            let nap = tokio::time::sleep(delay);
            tokio::pin!(nap);
            loop {
                tokio::select! {
                    _ = &mut nap => break,
                    _ = self.reconnect.recv() => break,
                    _ = &mut self.shutdown => return,
                    Some(cmd) = self.cmds.recv() => absorb(&mut self.video, &mut self.cfg.audio, cmd),
                }
            }
            self.status(SessionStatus::Connecting);
        }
    }

    /// Runs `/api/ws` for the whole connection and one video leg at a time beside it, until `/api/ws` ends or a
    /// leg hits a connection-ending error. Also returns how long the connection was live, if it was.
    async fn connect(&mut self, token: Option<&AuthToken>) -> (End, Option<Duration>) {
        let (kvmd_tx, mut kvmd_rx) = unbounded_channel();
        let mut on_kvmd = move |ev: KvmdEvent| {
            let _ = kvmd_tx.send((Instant::now(), ev));
        };
        let (ep, pin, timing) = (&self.cfg.endpoint, &self.cfg.pin, self.cfg.timing);
        let mut env = LegEnv { ep: ep.clone(), pin: *pin, token: token.cloned(), timing, audio: self.cfg.audio };
        let input = run_input(ep, pin, token, timing, &mut self.input, &mut on_kvmd);
        tokio::pin!(input);

        let (emit, video, frames) = (&self.emit, &mut self.video, &self.frames);
        video.on_connect();
        video.begin(&env).await;
        let offer_wake = video.offer_wake();
        let mut st = ConnState::new();
        let (mut live_since, mut shown) = (None::<Instant>, None::<SessionStatus>);
        let end = loop {
            tokio::select! {
                r = &mut input => break input_end(r),
                _ = &mut self.shutdown => {
                    let _ = tokio::time::timeout(SHUTDOWN_FLUSH, &mut input).await;
                    break End::Shutdown;
                }
                Some(()) = self.reconnect.recv() => break drain_for_reconnect(&mut input, RECONNECT_STALL).await,
                Some(cmd) = self.cmds.recv() => match cmd {
                    Cmd::Keyframe => video.keyframe(),
                    Cmd::SetStream(mode) => video.set_stream(mode, &env).await,
                    Cmd::SetPaused(on) => video.set_paused(on, &env).await,
                    Cmd::WebRtc(leg, msg) => video.webrtc(leg, msg),
                    // Same value: no restart, so no blink.
                    Cmd::SetAudio(on) if on == env.audio => tracing::debug!("sound unchanged"),
                    Cmd::SetAudio(on) => {
                        tracing::info!("sound {}", if on { "on" } else { "off" });
                        self.cfg.audio = on;
                        env.audio = on;
                        video.on_audio_change(&env).await;
                    }
                    Cmd::SetMic(on) => {
                        tracing::info!("mic {}", if on { "on" } else { "off" });
                        video.set_mic(on, &env).await;
                    }
                    Cmd::PrintText(text, keymap, done) => {
                        let (ep, pin, token) = (ep.clone(), *pin, token.cloned());
                        tokio::spawn(async move { done(print_text(ep, pin, token, text, keymap).await) });
                    }
                    Cmd::Device(call, done) => {
                        let (ep, pin, token) = (ep.clone(), *pin, token.cloned());
                        tokio::spawn(async move { done(device::call(&ep, &pin, token.as_ref(), &call).await) });
                    }
                    Cmd::ResetStreamer(done) => {
                        // Like the web UI: our leg stops before the POST, so the ustreamer restart isn't a failure.
                        video.restart_after(timing.streamer_reset_settle).await;
                        let (ep, pin, token) = (ep.clone(), *pin, token.cloned());
                        tokio::spawn(async move {
                            done(device::call(&ep, &pin, token.as_ref(), &DeviceCall::StreamerReset).await)
                        });
                    }
                    Cmd::Snapshot(dest, done) => {
                        let (ep, pin, token) = (ep.clone(), *pin, token.cloned());
                        tokio::spawn(async move {
                            done(device::snapshot_to_file(&ep, &pin, token.as_ref(), &dest).await)
                        });
                    }
                    Cmd::Upload(req, progress, cancel, done) => {
                        let (ep, pin, token) = (ep.clone(), *pin, token.cloned());
                        tokio::spawn(async move {
                            done(device::upload(&ep, &pin, token.as_ref(), &req, progress, cancel).await)
                        });
                    }
                    Cmd::WebRtcFailed(leg, reason) => {
                        let alive = st.ws_alive(timing.ping_every);
                        video.webrtc_failed(leg, reason, alive, &env).await;
                    }
                },
                report = frames.wait() => match report {
                    Report::Shown(leg) => video.on_frame(leg),
                    Report::Behind(leg) => video.on_behind(leg),
                },
                () = offer_wake.notified() => {}
                () = sleep_until(video.deadline(st.no_signal)) => {
                    // Pongs already queued count: the timer may fire while they wait in the channel.
                    while let Ok(ev) = kvmd_rx.try_recv() {
                        st.apply(ev, video, emit);
                    }
                    video.on_timer(st.no_signal, st.ws_alive(timing.ping_every), &env).await;
                }
                (kind, r) = video.done() => match leg_end(r) {
                    Err(e) => break End::Failed(e),
                    Ok(reason) => {
                        if let Ok(r) = timeout(LEG_FAIL_GRACE, &mut input).await {
                            break input_end(r);
                        }
                        // The policy's next pick depends on what `/api/ws` said meanwhile (`features.h264`).
                        while let Ok(ev) = kvmd_rx.try_recv() {
                            st.apply(ev, video, emit);
                        }
                        video.fail_or_retry(kind, reason, st.ws_alive(timing.ping_every), &env).await;
                    }
                },
                Some(ev) = kvmd_rx.recv() => st.apply(ev, video, emit),
            }
            if video.live() {
                live_since.get_or_insert_with(Instant::now);
            }
            let want = if st.no_signal {
                Some(SessionStatus::NoSignal)
            } else if video.live() {
                Some(SessionStatus::Live)
            } else if matches!(shown, Some(SessionStatus::Live | SessionStatus::NoSignal)) {
                Some(SessionStatus::Connecting)
            } else {
                None
            };
            if let Some(s) = want.filter(|w| shown.as_ref() != Some(w)) {
                emit(SessionEvent::Status(s.clone()));
                shown = Some(s);
            }
        };
        if st.online {
            emit(SessionEvent::DeviceOnline(false));
        }
        video.stop().await;
        (end, live_since.map(|t| t.elapsed()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::kvmd::parse_kvmd_text;

    #[test]
    fn print_path_adds_escaped_keymap() {
        assert_eq!(print_path(None), "/api/hid/print?limit=0");
        assert_eq!(print_path(Some("de")), "/api/hid/print?limit=0&keymap=de");
        assert_eq!(print_path(Some("en us")), "/api/hid/print?limit=0&keymap=en%20us");
    }

    #[test]
    fn online_on_loop_or_any_device_state() {
        let ev = |t: &str| parse_kvmd_text(t).unwrap();
        assert!(marks_online(&ev(r#"{"event_type":"loop","event":{"version":{"major":4,"minor":242}}}"#)));
        assert!(marks_online(&ev(r#"{"event_type":"hid","event":{"online":true}}"#)));
        assert!(marks_online(&ev(r#"{"event_type":"streamer","event":{"params":{"quality":80}}}"#)));
        assert!(marks_online(&ev(r#"{"event_type":"atx","event":{"enabled":true}}"#)));
        assert!(!marks_online(&KvmdEvent::Pong));
        assert!(!marks_online(&ev(r#"{"event_type":"something_new","event":{}}"#)));
    }

    #[tokio::test(start_paused = true)]
    async fn drain_for_reconnect_ends_at_the_marker() {
        let start = Instant::now();
        let end = drain_for_reconnect(async { Ok(InputEnd::Drained) }, RECONNECT_STALL).await;
        assert!(matches!(end, End::ReconnectNow), "{end:?}");
        assert_eq!(start.elapsed(), Duration::ZERO);
    }

    #[tokio::test(start_paused = true)]
    async fn drain_for_reconnect_gives_up_on_a_stalled_socket() {
        let start = Instant::now();
        let end = drain_for_reconnect(std::future::pending(), RECONNECT_STALL).await;
        assert!(matches!(end, End::ReconnectNow), "{end:?}");
        assert_eq!(start.elapsed(), RECONNECT_STALL);
    }

    #[tokio::test(start_paused = true)]
    async fn drain_for_reconnect_after_an_input_error_still_reconnects() {
        let end = drain_for_reconnect(async { Err(Error::Unreachable("x".into())) }, RECONNECT_STALL).await;
        assert!(matches!(end, End::ReconnectNow), "{end:?}");
    }

    #[test]
    fn input_end_maps_every_outcome() {
        assert!(matches!(input_end(Ok(InputEnd::Closed)), End::Shutdown));
        assert!(matches!(input_end(Ok(InputEnd::Drained)), End::ReconnectNow));
        assert!(matches!(input_end(Err(Error::Unreachable("x".into()))), End::Failed(Error::Unreachable(_))));
    }
}
