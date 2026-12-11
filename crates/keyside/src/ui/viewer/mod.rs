//! One viewer: window + pipeline + kvmd session for a profile.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::{Rc, Weak};
use std::sync::Arc;

use adw::prelude::*;
use gtk::gdk;
use gtk::{gio, glib};
use kvmd_client::auth::{Credentials, Password};
use kvmd_client::device::{DeviceCall, HidParams};
use kvmd_client::hid::event::InputEvent;
use kvmd_client::hid::tracker::PressedTracker;
use kvmd_client::proto::kvmd::HidState;
use kvmd_client::session::{SessionConfig, SessionEvent, SessionHandle, SessionStatus, spawn_session};
use kvmd_client::stream::{LocalSupport, StreamMode};
use kvmd_client::timing::Timing;
use tracing::{debug, error, info, warn};

use crate::audio::{PipelineFault, audio_support};
use crate::profiles::{Profile, ProfileStore};
use crate::secrets::SecretStore;
use crate::ui::device::DeviceSnapshot;
use crate::ui::drive::DriveDialog;
use crate::ui::hidden;
use crate::ui::keys::Playback;
use crate::ui::open_viewers::is_destroyed;
use crate::ui::settings::SettingsDialog;
use crate::ui::status::StreamUiState;
use crate::ui::window::ViewerWindow;
use crate::video::{SinkMode, VideoPipeline, local_support};
use crate::webrtc::{WebRtcSignal, on_session_event};

mod activity;
mod audio;
mod bar_use;
mod device;
mod macros;
mod upload;

pub(crate) use activity::Activity;
pub use activity::StopTarget;
use audio::AudioCtl;
pub use bar_use::BarUse;
pub(crate) use bar_use::status_ends_playback;
pub(crate) use device::report;
use device::{DeviceListener, DeviceThen};
use upload::RunningUpload;

/// Messages delivered to the GTK main thread.
enum UiMsg {
    /// An event from the session of the given generation.
    Session(u64, SessionEvent),
    /// Local WebRTC signalling (answer, candidates) for the session of the given generation.
    WebRtc(u64, WebRtcSignal),
    /// A pipeline fault, sent from a GStreamer thread.
    PipelineError(PipelineFault),
    /// The macOS microphone prompt's answer for the session of the given generation.
    MicAnswer(u64, bool),
    /// The outcome of a `print_text` (Paste clipboard, Type text…).
    Printed(Result<(), kvmd_client::Error>),
    /// The outcome of the `Viewer::device_call` with the given id.
    DeviceDone(u64, Result<(), kvmd_client::Error>),
    /// The outcome of a screenshot save (`ui::screenshot`).
    Screenshot(Result<u64, kvmd_client::Error>),
    /// Progress `(sent, total)` of the upload with the given id.
    UploadProgress(u64, u64, u64),
    /// The outcome of the upload with the given id, and its image name.
    UploadDone(u64, String, Result<(), kvmd_client::Error>),
}

/// What to do once the session reports `LoginSucceeded` (set by the login dialog).
pub(crate) struct PendingLogin {
    pub user: String,
    pub password: Password,
    pub totp_used: bool,
    pub remember: bool,
}

pub struct Viewer {
    /// The saved profile. `stream` below is what this run uses, which a `--stream` override can change.
    pub(crate) profile: RefCell<Profile>,
    stream: RefCell<StreamUiState>,
    /// The current session's latest status; `None` without a session.
    status: RefCell<Option<SessionStatus>>,
    /// What this machine's GStreamer can play.
    local: LocalSupport,
    /// Whether this machine's GStreamer can play the device's sound and send the microphone (Opus).
    audio_ok: bool,
    /// The speaker and microphone toggles' state.
    audio: AudioCtl,
    pub(crate) store: ProfileStore,
    pub(crate) secrets: Arc<dyn SecretStore>,
    pub(crate) rt: tokio::runtime::Handle,
    pub(crate) win: Rc<ViewerWindow>,
    pipeline: Option<VideoPipeline>,
    session: RefCell<Option<SessionHandle>>,
    /// Incremented whenever a session is started or stopped; events of older sessions are ignored.
    generation: Cell<u64>,
    /// The credentials of the latest connect, reused when the certificate is re-trusted.
    pub(crate) creds: RefCell<Option<Credentials>>,
    pub(crate) pending: RefCell<Option<PendingLogin>>,
    /// What the PiKVM offers (ATX, MSD, GPIO, streamer and HID settings), kept across reconnects.
    device: RefCell<DeviceSnapshot>,
    /// The continuations of device calls that haven't answered yet, by id.
    device_calls: RefCell<HashMap<u64, DeviceThen>>,
    /// The id of the latest device call.
    last_device_call: Cell<u64>,
    /// Run by `refresh_device`, after the bar's menus.
    device_listeners: RefCell<Vec<DeviceListener>>,
    /// System → Device settings…, enabled while there are settings to show.
    device_settings: gio::SimpleAction,
    /// System → Reset video stream, enabled while `/api/ws` is up.
    reset_stream: gio::SimpleAction,
    /// The open Device settings dialog, refreshed with the device state; dead while it is closed.
    pub(crate) settings_dialog: RefCell<Weak<SettingsDialog>>,
    /// The open Mass storage dialog, refreshed with the device state; dead while it is closed.
    pub(crate) drive_dialog: RefCell<Weak<DriveDialog>>,
    /// Held keys and buttons; shared with the input controllers.
    pub(crate) tracker: Rc<RefCell<PressedTracker>>,
    /// Where the remote pointer was last sent, in kvmd's absolute range; the middle of the screen before that. The
    /// PiKVM can't tell where it is, so another client may have moved it since.
    pointer: Cell<(i16, i16)>,
    bar_use: Cell<BarUse>,
    /// The macro playing, if any.
    playback: RefCell<Playback>,
    /// The pending timeout of the playing macro's next step.
    macro_timer: RefCell<Option<glib::SourceId>>,
    /// What the bar's activity slot shows.
    activity: RefCell<Activity>,
    /// Ends the notice in the bar's activity slot.
    notice_timer: RefCell<Option<glib::SourceId>>,
    /// This app's upload, while it runs. Taken at once by `cancel_upload`.
    upload: RefCell<Option<RunningUpload>>,
    /// Whether the video is paused, because nobody can see the window.
    video_paused: Cell<bool>,
    /// The id of the latest upload.
    last_upload: Cell<u64>,
    /// Whether the "Cancel the upload?" question is open, so closing again doesn't ask twice.
    close_prompt_open: Cell<bool>,
    tx: async_channel::Sender<UiMsg>,
}

impl Viewer {
    pub fn new(
        app: &adw::Application,
        profile: Profile,
        stream_override: Option<StreamMode>,
        store: ProfileStore,
        secrets: Arc<dyn SecretStore>,
        rt: tokio::runtime::Handle,
    ) -> Rc<Viewer> {
        let (pipeline, paintable, startup_error) =
            match VideoPipeline::new_gtk(crate::env::var("DECODER").as_deref(), SinkMode::from_env()) {
                Ok((p, paintable)) => (Some(p), paintable, None),
                Err(e) => {
                    error!("video pipeline: {e:#}");
                    (None, gdk::Paintable::new_empty(0, 0), Some(format!("Video is unavailable: {e}")))
                }
            };
        let local = local_support();
        let audio_ok = audio_support();
        let stream = stream_override.unwrap_or(profile.stream);
        let win = ViewerWindow::new(app, &profile.name, &paintable, local, stream, profile.play_audio, audio_ok);
        let audio = AudioCtl::new(profile.play_audio && audio_ok);
        let (tx, rx) = async_channel::unbounded::<UiMsg>();

        let last_size = Cell::new((0, 0));
        paintable.connect_invalidate_size(move |p| {
            let size = (p.intrinsic_width(), p.intrinsic_height());
            if size.0 > 0 && size.1 > 0 && last_size.replace(size) != size {
                info!("video size {}x{}", size.0, size.1);
            }
        });

        if let Some(p) = &pipeline {
            let tx = tx.clone();
            // Runs on GStreamer threads, possibly with a branch lock held: only hand the fault to the main loop.
            p.on_error(move |fault| {
                let _ = tx.send_blocking(UiMsg::PipelineError(fault));
            });
            if let Err(e) = p.play() {
                error!("starting pipeline: {e:#}");
            }
        }

        let viewer = Rc::new(Viewer {
            profile: RefCell::new(profile),
            stream: RefCell::new(StreamUiState::new(stream)),
            status: RefCell::new(None),
            local,
            audio_ok,
            audio,
            store,
            secrets,
            rt,
            win,
            pipeline,
            session: RefCell::new(None),
            generation: Cell::new(0),
            creds: RefCell::new(None),
            pending: RefCell::new(None),
            device: RefCell::default(),
            device_calls: RefCell::default(),
            last_device_call: Cell::new(0),
            device_listeners: RefCell::default(),
            device_settings: gio::SimpleAction::new("device-settings", None),
            reset_stream: gio::SimpleAction::new("reset-stream", None),
            settings_dialog: RefCell::new(Weak::new()),
            drive_dialog: RefCell::new(Weak::new()),
            tracker: Rc::new(RefCell::new(PressedTracker::new())),
            pointer: Cell::new((0, 0)),
            bar_use: Cell::new(BarUse::default()),
            playback: RefCell::default(),
            macro_timer: RefCell::new(None),
            activity: RefCell::default(),
            notice_timer: RefCell::new(None),
            upload: RefCell::new(None),
            video_paused: Cell::new(false),
            last_upload: Cell::new(0),
            close_prompt_open: Cell::new(false),
            tx,
        });

        if let Some(text) = startup_error {
            viewer.show_status(Some(&text));
        }

        let weak = Rc::downgrade(&viewer);
        glib::spawn_future_local(async move {
            while let Ok(msg) = rx.recv().await {
                let Some(v) = weak.upgrade() else { break };
                v.handle(msg);
            }
        });

        let weak = Rc::downgrade(&viewer);
        viewer.win.on_stream_chosen(move |mode| {
            if let Some(v) = weak.upgrade() {
                v.choose_stream(mode);
            }
        });
        viewer.win.set_bar_pinned(viewer.profile.borrow().bar_pinned);
        let weak = Rc::downgrade(&viewer);
        viewer.win.bar().on_pin_toggled(move |on| {
            if let Some(v) = weak.upgrade() {
                v.edit_profile(|p| p.bar_pinned = on);
            }
        });
        viewer.win.set_bar_position(viewer.profile.borrow().bar_position);
        let weak = Rc::downgrade(&viewer);
        viewer.win.on_bar_position_chosen(move |pos| {
            if let Some(v) = weak.upgrade() {
                v.edit_profile(|p| p.bar_position = pos);
                v.win.set_bar_position(pos);
            }
        });
        let weak = Rc::downgrade(&viewer);
        viewer.win.on_bar_use_changed(move |u| {
            if let Some(v) = weak.upgrade() {
                v.set_bar_use(u);
            }
        });
        let weak = Rc::downgrade(&viewer);
        viewer.win.on_use_auto(move || {
            if let Some(v) = weak.upgrade() {
                v.choose_stream(StreamMode::Auto);
            }
        });
        let weak = Rc::downgrade(&viewer);
        viewer.win.on_use_absolute(move || {
            if let Some(v) = weak.upgrade() {
                let call =
                    DeviceCall::HidSetParams(HidParams { mouse_output: Some("usb".into()), ..HidParams::default() });
                let failed = report(call.describe());
                v.device_call(call, failed);
            }
        });

        let weak = Rc::downgrade(&viewer);
        hidden::watch(viewer.win.window(), move |hidden| {
            if let Some(v) = weak.upgrade() {
                v.pause_video(hidden);
            }
        });

        let reconnect = gtk::gio::SimpleAction::new("reconnect", None);
        let weak = Rc::downgrade(&viewer);
        reconnect.connect_activate(move |_, _| {
            if let Some(v) = weak.upgrade() {
                v.reconnect();
            }
        });
        viewer.win.window().add_action(&reconnect);

        let trust = gtk::gio::SimpleAction::new("trust-certificate", None);
        let weak = Rc::downgrade(&viewer);
        trust.connect_activate(move |_, _| {
            if let Some(v) = weak.upgrade() {
                glib::spawn_future_local(async move { v.trust_new_certificate().await });
            }
        });
        viewer.win.window().add_action(&trust);

        let weak = Rc::downgrade(&viewer);
        viewer.win.window().connect_close_request(move |_| {
            let Some(v) = weak.upgrade() else { return glib::Propagation::Proceed };
            if v.uploading() {
                v.ask_close_while_uploading();
                return glib::Propagation::Stop;
            }
            v.shutdown();
            glib::Propagation::Proceed
        });
        let weak = Rc::downgrade(&viewer);
        viewer.win.bar().on_stop(move || {
            let Some(v) = weak.upgrade() else { return };
            let target = v.activity.borrow().stop_target();
            match target {
                Some(StopTarget::Macro) => v.stop_macro(),
                Some(StopTarget::Upload) => v.cancel_upload(),
                None => {}
            }
        });

        // Disabled until there are settings to show.
        viewer.device_settings.set_enabled(false);
        let weak = Rc::downgrade(&viewer);
        viewer.device_settings.connect_activate(move |_, _| {
            if let Some(v) = weak.upgrade() {
                crate::ui::settings::open(&v);
            }
        });
        viewer.win.window().add_action(&viewer.device_settings);

        viewer.reset_stream.set_enabled(false);
        let weak = Rc::downgrade(&viewer);
        viewer.reset_stream.connect_activate(move |_, _| {
            if let Some(v) = weak.upgrade() {
                v.reset_stream();
            }
        });
        viewer.win.window().add_action(&viewer.reset_stream);

        let save_screenshot = gio::SimpleAction::new("save-screenshot", None);
        {
            let weak = Rc::downgrade(&viewer);
            save_screenshot.connect_activate(move |_, _| {
                if let Some(v) = weak.upgrade() {
                    crate::ui::screenshot::save(&v);
                }
            });
        }
        viewer.win.window().add_action(&save_screenshot);

        audio::install(&viewer);
        crate::ui::keys::install(&viewer);
        crate::ui::text::install(&viewer);
        crate::ui::power::install(&viewer);
        crate::ui::drive::install(&viewer);
        crate::ui::gpio::install(&viewer);
        crate::ui::input::attach(&viewer, &viewer.win);
        viewer.win.window().present();
        viewer
    }

    fn handle(self: &Rc<Self>, msg: UiMsg) {
        match msg {
            UiMsg::Session(generation, _) if generation != self.generation.get() => {}
            UiMsg::Session(_, SessionEvent::Status(status)) => {
                info!("status {status:?}");
                self.on_audio_event(&SessionEvent::Status(status.clone()));
                if status_ends_playback(&status) {
                    self.stop_macro();
                }
                self.stream.borrow_mut().on_status(&status);
                *self.status.borrow_mut() = Some(status.clone());
                self.refresh_stream_ui();
                if status == SessionStatus::LoginRefused {
                    self.stop_session();
                    let this = self.clone();
                    glib::spawn_future_local(async move { this.login_refused().await });
                }
            }
            UiMsg::Session(_, SessionEvent::Hid(hid)) => {
                let can_switch = hid.mouse_outputs.available.iter().any(|o| o == "usb");
                self.win.set_relative_mouse_banner(!hid.mouse_absolute, can_switch);
                self.device.borrow_mut().hid = Some(hid);
                self.refresh_device();
                self.win.keyboard().keys_changed();
            }
            UiMsg::Session(_, SessionEvent::DeviceOnline(online)) => {
                self.device.borrow_mut().online = online;
                self.refresh_device();
            }
            UiMsg::Session(_, SessionEvent::Atx(atx)) => {
                self.device.borrow_mut().atx = Some(atx);
                self.refresh_device();
            }
            UiMsg::Session(_, SessionEvent::Msd(msd)) => {
                self.device.borrow_mut().msd = Some(msd);
                self.refresh_device();
            }
            UiMsg::Session(_, SessionEvent::Keymaps(keymaps)) => {
                self.device.borrow_mut().keymaps = Some(keymaps);
                self.refresh_device();
            }
            UiMsg::Session(_, SessionEvent::Gpio(gpio)) => {
                self.device.borrow_mut().gpio = Some(gpio);
                self.refresh_device();
            }
            UiMsg::Session(_, SessionEvent::StreamerSettings(settings)) => {
                self.device.borrow_mut().streamer = Some(settings);
                self.refresh_device();
            }
            UiMsg::Session(_, SessionEvent::LoginSucceeded) => self.login_succeeded(),
            UiMsg::Session(_, SessionEvent::StreamStarting { kind, leg, mic }) => {
                // The pipeline already switched its branch, on the session's thread, before this event.
                info!("starting {} ({leg:?})", kind.label());
                self.stream.borrow_mut().on_starting(kind);
                self.refresh_stream_ui();
                self.on_audio_event(&SessionEvent::StreamStarting { kind, leg, mic });
            }
            UiMsg::Session(_, SessionEvent::StreamActive(kind)) => {
                self.stream.borrow_mut().on_active(kind);
                self.refresh_stream_ui();
                self.on_audio_event(&SessionEvent::StreamActive(kind));
            }
            UiMsg::Session(_, ev @ SessionEvent::StreamFailed { .. }) => {
                if let SessionEvent::StreamFailed { kind, reason, offer_auto } = &ev {
                    self.stream.borrow_mut().on_failed(*kind, reason, *offer_auto);
                }
                self.refresh_stream_ui();
                self.on_audio_event(&ev);
            }
            UiMsg::Session(
                generation,
                ev @ (SessionEvent::WebRtcOffer { .. } | SessionEvent::WebRtcCandidate { .. }),
            ) => {
                self.on_audio_event(&ev);
                if let Some(pipeline) = &self.pipeline {
                    let tx = self.tx.clone();
                    on_session_event(pipeline, &ev, move |signal| {
                        let _ = tx.send_blocking(UiMsg::WebRtc(generation, signal));
                    });
                }
            }
            UiMsg::WebRtc(generation, _) if generation != self.generation.get() => {}
            UiMsg::WebRtc(_, signal) => {
                if let Some(s) = self.session.borrow().as_ref() {
                    signal.apply(s);
                }
            }
            UiMsg::Printed(result) => self.printed(result),
            UiMsg::DeviceDone(id, result) => {
                // Taken out first, so `then` may start another call.
                let then = self.device_calls.borrow_mut().remove(&id);
                if let Some(then) = then {
                    then(self, result);
                }
            }
            UiMsg::Screenshot(result) => {
                debug!("screenshot: {result:?}");
                self.show_notice(&crate::ui::device::screenshot_notice(&result));
            }
            UiMsg::UploadProgress(id, sent, total) => self.upload_progressed(id, sent, total),
            UiMsg::UploadDone(id, name, result) => self.upload_done(id, &name, result),
            UiMsg::PipelineError(fault) => self.on_fault(fault),
            UiMsg::MicAnswer(generation, granted) => self.mic_answered(generation, granted),
        }
    }

    /// Shows the stream state's subtitle and banner, and the status card of the current session.
    fn refresh_stream_ui(&self) {
        let s = self.stream.borrow();
        self.win.set_stream_status(&s.subtitle(), s.dot_state());
        self.win.show_stream_banner(s.banner());
        if let Some(status) = self.status.borrow().as_ref() {
            let name = self.profile.borrow().name.clone();
            self.win.show_status(s.status_text(status, &name).as_deref());
        }
    }

    /// The user picked `mode` (menu or "Use Auto"): switch the running session, remember it in the profile.
    fn choose_stream(&self, mode: StreamMode) {
        self.stream.borrow_mut().on_choose(mode);
        self.win.set_stream_state(mode);
        self.refresh_stream_ui();
        if let Some(s) = self.session.borrow().as_ref() {
            s.set_stream(mode);
        }
        self.edit_profile(|p| p.stream = mode);
    }

    /// Applies `f` to the saved profile and saves it if anything changed.
    pub fn edit_profile(&self, f: impl FnOnce(&mut Profile)) {
        let mut profile = self.profile.borrow_mut();
        let before = profile.clone();
        f(&mut profile);
        if *profile != before {
            self.save_profile(&profile);
        }
    }

    /// Saves `profile` to the store while this viewer's window is open; see `save_while_open`.
    pub(crate) fn save_profile(&self, profile: &Profile) {
        if let Err(e) = save_while_open(&self.store, self.win.window(), profile) {
            warn!("saving the profile: {e:#}");
        }
    }

    /// Whether this viewer's window is closed. A future that outlives it (a certificate or login prompt) must then
    /// neither save the profile nor start a session.
    pub(crate) fn closed(&self) -> bool {
        is_destroyed(self.win.window())
    }

    /// Shows `text` on the status card (`None` hides it).
    pub fn show_status(&self, text: Option<&str>) {
        self.win.show_status(text);
    }

    pub fn window(&self) -> &ViewerWindow {
        &self.win
    }

    /// Starts a session with `creds`, using the profile's pinned certificate. Any previous session is
    /// shut down first and its late events are ignored.
    pub(crate) fn connect(self: &Rc<Self>, creds: Credentials, pending: Option<PendingLogin>) {
        if self.closed() {
            return;
        }
        *self.pending.borrow_mut() = pending;
        let profile = self.profile.borrow().clone();
        let pin = match (profile.pin(), &profile.fingerprint) {
            (Some(pin), _) => pin,
            (None, Some(_)) => {
                self.win.show_status(Some("The stored certificate fingerprint for this profile is invalid."));
                return;
            }
            (None, None) => {
                self.win.show_status(Some("No certificate is pinned for this profile."));
                return;
            }
        };
        let Some(pipeline) = &self.pipeline else { return };
        // Release whatever is still held on the old connection before it goes away, then forget it.
        self.release_held();
        self.stop_session();
        // A new session reports everything afresh.
        *self.device.borrow_mut() = DeviceSnapshot::default();
        self.refresh_device();
        self.tracker.borrow_mut().clear();
        self.win.keyboard().keys_changed();
        self.win.set_relative_mouse_banner(false, false);
        let generation = self.generation.get();
        *self.creds.borrow_mut() = Some(creds.clone());
        let cfg = SessionConfig {
            endpoint: profile.endpoint(),
            pin,
            credentials: creds,
            timing: Timing::default(),
            stream: self.stream.borrow().mode,
            local: self.local,
            audio: self.session_audio(),
        };
        let tx = self.tx.clone();
        let handle = spawn_session(
            &self.rt,
            cfg,
            Box::new(pipeline.frame_pusher()),
            Box::new(move |ev| {
                let _ = tx.send_blocking(UiMsg::Session(generation, ev));
            }),
        );
        // The pipeline's branches report frames, each tagged with the leg it was built for.
        pipeline.set_frame_reporter(handle.frame_reporter());
        handle.set_paused(self.video_paused.get());
        *self.session.borrow_mut() = Some(handle);
    }

    /// Shuts the current session down and invalidates its pending events. A playing macro is stopped first, so its
    /// releases go out on the session that received its presses.
    pub(crate) fn stop_session(&self) {
        self.stop_macro();
        self.generation.set(self.generation.get() + 1);
        self.stream.borrow_mut().on_connect();
        *self.status.borrow_mut() = None;
        self.refresh_stream_ui();
        // The old session's `DeviceOnline(false)` will be ignored: the device menus go insensitive now.
        self.device.borrow_mut().online = false;
        self.refresh_device();
        self.reset_audio();
        if let Some(old) = self.session.borrow_mut().take() {
            self.rt.spawn(old.shutdown());
        }
    }

    pub fn send(&self, ev: InputEvent) {
        // Whoever presses something wants to see the remote machine, whatever the system says about the window. A
        // release or the mouse moving can still come in after the window was left.
        if matches!(ev, InputEvent::Key { pressed: true, .. } | InputEvent::Button { pressed: true, .. }) {
            self.pause_video(false);
        }
        if matches!(ev, InputEvent::Key { .. }) {
            self.win.keyboard().keys_changed();
        }
        if let Some(s) = self.session.borrow().as_ref() {
            if let InputEvent::MoveAbs { x, y } = ev {
                self.pointer.set((x, y));
            }
            s.send(ev);
        }
    }

    /// Pauses the video while nobody can see the window, and resumes it. At once, since macOS may all but stop an app
    /// whose window is hidden. Without a pause the PiKVM would go on sending, and all of it would have to be worked
    /// through before the picture is up to date again.
    fn pause_video(&self, on: bool) {
        if self.video_paused.replace(on) == on {
            return;
        }
        if let Some(s) = self.session.borrow().as_ref() {
            s.set_paused(on);
        }
    }

    /// Releases every key and button held on the remote machine.
    pub fn release_held(&self) {
        let events = self.tracker.borrow_mut().release_all();
        for ev in events {
            self.send(ev);
        }
    }

    /// System → Reconnect. A playing macro is stopped first, so its releases are queued while the connection that
    /// received its presses is still up (the status only goes to `Connecting`, which doesn't end playback). Sound
    /// that a fault turned off for this session is turned back on.
    pub fn reconnect(&self) {
        self.stop_macro();
        self.rearm_sound();
        if let Some(s) = self.session.borrow().as_ref() {
            s.reconnect_now();
        }
    }

    /// Records whether the bar is in use. When the pointer arrives on it or one of its popovers opens, everything
    /// held on the remote machine is released, since the presses and releases that follow go to the bar.
    pub fn set_bar_use(&self, u: BarUse) {
        if BarUse::entering_use(self.bar_use.replace(u), u) {
            self.release_held();
        }
    }

    /// Where the remote pointer was last sent, in kvmd's absolute range.
    pub(crate) fn pointer(&self) -> (i16, i16) {
        self.pointer.get()
    }

    pub fn bar_use(&self) -> BarUse {
        self.bar_use.get()
    }

    pub fn hid(&self) -> Option<HidState> {
        self.device.borrow().hid.clone()
    }

    pub fn profile(&self) -> Profile {
        self.profile.borrow().clone()
    }

    fn shutdown(&self) {
        // Release held keys on the live session first; its shutdown flushes queued input before closing.
        self.release_held();
        self.stop_session();
        if let Some(p) = &self.pipeline {
            p.stop();
        }
    }
}

/// Saves `profile` to `store` unless its viewer `window` is closed, and says whether it did. Once the window is
/// closed the PiKVMs window may edit or remove the profile, and a late save from the closed viewer (a certificate
/// trusted, a login learnt) would undo that edit or bring the removed profile back.
pub(crate) fn save_while_open(
    store: &ProfileStore,
    window: &impl IsA<gtk::Window>,
    profile: &Profile,
) -> anyhow::Result<bool> {
    if is_destroyed(window) {
        debug!("not saving profile {:?}: its window is closed", profile.name);
        return Ok(false);
    }
    store.upsert(profile)?;
    Ok(true)
}

/// Checks run by `tests/gtk_widgets.rs` on the main thread. They use a window that is never shown and a scratch
/// profile file.
#[doc(hidden)]
pub mod widget_checks {
    use super::*;

    fn profile(name: &str) -> Profile {
        Profile {
            name: name.into(),
            host: "pikvm.local".into(),
            port: 443,
            user: "admin".into(),
            fingerprint: None,
            uses_2fa: false,
            swap_cmd_ctrl: false,
            stream: Default::default(),
            bar_pinned: false,
            bar_position: Default::default(),
            shortcuts: vec![],
            macros: vec![],
            play_audio: false,
            touchpad: false,
            paste_keymap: None,
        }
    }

    pub fn viewer_saves_nothing_once_its_window_closed() {
        let dir = std::env::temp_dir().join(format!("pikvm-widget-checks-{}-late-save", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("scratch directory");
        let store = ProfileStore::new(dir.join("profiles.toml"));
        let office = profile("office-pikvm");
        store.upsert(&office).expect("scratch store");
        let pinned = Profile { fingerprint: Some("ab".repeat(32)), ..office.clone() };

        // While the window is open, a trusted certificate is saved.
        let window = gtk::Window::new();
        assert!(save_while_open(&store, &window, &pinned).expect("save"));
        assert_eq!(store.get("office-pikvm").expect("read"), Some(pinned.clone()));

        // The window closes; the PiKVMs window then edits one profile and removes the other.
        let lab = profile("lab-pikvm");
        store.upsert(&lab).expect("scratch store");
        let lab_window = gtk::Window::new();
        window.destroy();
        lab_window.destroy();
        let edited = Profile { host: "pikvm-2.local".into(), fingerprint: None, ..office.clone() };
        store.upsert(&edited).expect("edit");
        store.remove("lab-pikvm").expect("remove");

        // The closed viewers' late saves change nothing: the edit stays, and the removed profile stays removed.
        assert!(!save_while_open(&store, &window, &pinned).expect("late save"));
        let lab_pinned = Profile { fingerprint: Some("cd".repeat(32)), ..lab };
        assert!(!save_while_open(&store, &lab_window, &lab_pinned).expect("late save"));
        assert_eq!(store.list().expect("read"), vec![edited]);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
