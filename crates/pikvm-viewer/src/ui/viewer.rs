//! One viewer: window + pipeline + kvmd session for a profile.

use std::borrow::Cow;
use std::cell::{Cell, Ref, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::time::Duration;

use adw::prelude::*;
use gtk::gdk;
use gtk::{gio, glib};
use kvmd_client::auth::{Credentials, Password};
use kvmd_client::device::{DeviceCall, HidParams, UploadRequest};
use kvmd_client::hid::event::InputEvent;
use kvmd_client::hid::tracker::PressedTracker;
use kvmd_client::proto::kvmd::HidState;
use kvmd_client::session::{SessionConfig, SessionEvent, SessionHandle, SessionStatus, UploadCancel, spawn_session};
use kvmd_client::stream::{LocalSupport, StreamMode};
use kvmd_client::timing::Timing;
use tracing::{debug, error, info, warn};

use crate::profiles::{Profile, ProfileStore};
use crate::secrets::SecretStore;
use crate::ui::device::{DeviceSnapshot, device_error, device_view};
use crate::ui::drive::DriveDialog;
use crate::ui::keys::{Playback, playable_schedule};
use crate::ui::settings::SettingsDialog;
use crate::ui::status::StreamUiState;
use crate::ui::window::ViewerWindow;
use crate::video::{SinkMode, VideoPipeline, local_support};
use crate::webrtc::{WebRtcSignal, on_session_event};

/// Messages delivered to the GTK main thread.
enum UiMsg {
    /// An event from the session of the given generation.
    Session(u64, SessionEvent),
    /// Local WebRTC signalling (answer, candidates) for the session of the given generation.
    WebRtc(u64, WebRtcSignal),
    PipelineError(String),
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

/// What runs on the GTK thread once a device call has answered.
type DeviceThen = Box<dyn FnOnce(&Rc<Viewer>, Result<(), kvmd_client::Error>)>;

/// What runs whenever the device state is shown afresh (`Viewer::on_device_changed`).
type DeviceListener = Box<dyn Fn(&Viewer)>;

/// The bar's activity while text sent to kvmd's typer hasn't been accepted yet (the remote may go on typing after).
const TYPING: &str = "Typing…";
/// How long a notice (`Viewer::show_notice`) stays in the bar's activity slot.
const NOTICE_FOR: Duration = Duration::from_secs(5);

/// What the bar's activity slot shows: a passing notice, else the playing macro (with Stop), else this app's upload
/// (with Stop), else "Typing…". A newer activity (a macro starting, an upload starting, more text to type) replaces
/// the notice; an activity ending, or an upload's progress, doesn't. The upload outlives the Mass storage dialog
/// (spec decision 13) and sits below a macro: a macro is short and its Stop must stay reachable, while the upload's
/// progress also shows in the dialog.
#[derive(Default, Debug)]
pub(crate) struct Activity {
    /// "Playing <name>…" while a macro plays.
    playing: Option<String>,
    /// The image name and percentage while this app uploads.
    uploading: Option<(String, u8)>,
    /// How many `print_text` calls have not reported back yet.
    typing: u32,
    /// The notice showing, with its id.
    notice: Option<(u64, String)>,
    /// The id of the latest notice.
    last_notice: u64,
}

impl Activity {
    pub fn macro_started(&mut self, name: &str) {
        self.notice = None;
        self.playing = Some(format!("Playing {name}…"));
    }

    pub fn macro_ended(&mut self) {
        self.playing = None;
    }

    pub fn upload_started(&mut self, name: &str) {
        self.notice = None;
        self.uploading = Some((name.to_owned(), 0));
    }

    /// The running upload is at `percent`; nothing without one.
    pub fn upload_progress(&mut self, percent: u8) {
        if let Some((_, p)) = &mut self.uploading {
            *p = percent;
        }
    }

    pub fn upload_ended(&mut self) {
        self.uploading = None;
    }

    pub fn typing_started(&mut self) {
        self.notice = None;
        self.typing += 1;
    }

    pub fn typing_ended(&mut self) {
        self.typing = self.typing.saturating_sub(1);
    }

    /// Whether text sent to kvmd's typer hasn't been accepted (or refused) yet.
    pub fn typing(&self) -> bool {
        self.typing > 0
    }

    /// Shows `text` in place of any other activity until `notice_ended` with the returned id, or until a newer
    /// activity or notice replaces it.
    pub fn notice(&mut self, text: String) -> u64 {
        self.last_notice += 1;
        self.notice = Some((self.last_notice, text));
        self.last_notice
    }

    /// The time of notice `id` is up. Returns whether it was still showing; if it was replaced meanwhile, nothing
    /// changes.
    pub fn notice_ended(&mut self, id: u64) -> bool {
        if self.notice.as_ref().is_some_and(|(n, _)| *n == id) {
            self.notice = None;
            return true;
        }
        false
    }

    pub fn has_notice(&self) -> bool {
        self.notice.is_some()
    }

    /// The text to show, and whether it gets a Stop button.
    pub fn shown(&self) -> Option<(Cow<'_, str>, bool)> {
        if let Some((_, text)) = &self.notice {
            return Some((text.into(), false));
        }
        if let Some(playing) = &self.playing {
            return Some((playing.into(), true));
        }
        if let Some((name, percent)) = &self.uploading {
            return Some((format!("Uploading {name}… {percent}%").into(), true));
        }
        self.typing().then_some((TYPING.into(), false))
    }

    /// What the Stop button shown with `shown()` stops, if it shows one.
    pub fn stop_target(&self) -> Option<StopTarget> {
        if self.notice.is_some() {
            None
        } else if self.playing.is_some() {
            Some(StopTarget::Macro)
        } else if self.uploading.is_some() {
            Some(StopTarget::Upload)
        } else {
            None
        }
    }
}

/// What the bar's Stop button stops.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StopTarget {
    Macro,
    Upload,
}

/// This app's running upload. The upload's own connection outlives `/api/ws` reconnects and new logins, so its
/// messages carry `id`, not the session's generation.
struct RunningUpload {
    id: u64,
    name: String,
    /// The latest progress: bytes sent and the file's size.
    sent: u64,
    total: u64,
    /// Dropping it cancels the upload.
    cancel: UploadCancel,
}

/// What to do once the session reports `LoginSucceeded` (set by the login dialog).
pub(crate) struct PendingLogin {
    pub user: String,
    pub password: Password,
    pub totp_used: bool,
    pub remember: bool,
}

/// Whether the command bar is in use: the pointer is over it, or one of its popovers or dialogs is open. While it
/// is, pointer input is not forwarded, and while a popover is open keys go to the popover.
#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub struct BarUse {
    pub pointer_on_bar: bool,
    pub menu_open: bool,
}

impl BarUse {
    pub fn in_use(self) -> bool {
        self.pointer_on_bar || self.menu_open
    }

    /// Whether going from `prev` to `next` starts a use of the bar that needs held input released: the pointer
    /// arrives on it, or one of its popovers opens (keys still reach the remote with the pointer on the bar, so a
    /// popover opening then must release them too). A flag falling releases nothing.
    pub fn entering_use(prev: BarUse, next: BarUse) -> bool {
        (!prev.pointer_on_bar && next.pointer_on_bar) || (!prev.menu_open && next.menu_open)
    }
}

/// Whether a session in `status` can no longer deliver a playing macro, so playback stops (and releases what it
/// pressed) instead of carrying on into a reconnect.
pub(crate) fn status_ends_playback(status: &SessionStatus) -> bool {
    matches!(
        status,
        SessionStatus::Reconnecting { .. }
            | SessionStatus::CertificateChanged { .. }
            | SessionStatus::LoginRefused
            | SessionStatus::Failed(_)
            | SessionStatus::Closed
    )
}

pub struct Viewer {
    /// The saved profile. `stream` below is what this run uses, which a `--stream` override can change.
    pub(crate) profile: RefCell<Profile>,
    stream: RefCell<StreamUiState>,
    /// The current session's latest status; `None` without a session.
    status: RefCell<Option<SessionStatus>>,
    /// What this machine's GStreamer can play.
    local: LocalSupport,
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
    /// The open Device settings dialog, refreshed with the device state; dead while it is closed.
    pub(crate) settings_dialog: RefCell<Weak<SettingsDialog>>,
    /// The open Mass storage dialog, refreshed with the device state; dead while it is closed.
    pub(crate) drive_dialog: RefCell<Weak<DriveDialog>>,
    /// Held keys and buttons; shared with the input controllers.
    pub(crate) tracker: Rc<RefCell<PressedTracker>>,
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
            match VideoPipeline::new_gtk(std::env::var("PIKVM_VIEWER_DECODER").ok().as_deref(), SinkMode::from_env()) {
                Ok((p, paintable)) => (Some(p), paintable, None),
                Err(e) => {
                    error!("video pipeline: {e:#}");
                    (None, gdk::Paintable::new_empty(0, 0), Some(format!("Video is unavailable: {e}")))
                }
            };
        let local = local_support();
        let stream = stream_override.unwrap_or(profile.stream);
        let win = ViewerWindow::new(app, &profile.name, &paintable, local, stream);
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
            p.on_error(move |text| {
                let _ = tx.send_blocking(UiMsg::PipelineError(text));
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
            settings_dialog: RefCell::new(Weak::new()),
            drive_dialog: RefCell::new(Weak::new()),
            tracker: Rc::new(RefCell::new(PressedTracker::new())),
            bar_use: Cell::new(BarUse::default()),
            playback: RefCell::default(),
            macro_timer: RefCell::new(None),
            activity: RefCell::default(),
            notice_timer: RefCell::new(None),
            upload: RefCell::new(None),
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
            UiMsg::Session(_, SessionEvent::Gpio(gpio)) => {
                self.device.borrow_mut().gpio = Some(gpio);
                self.refresh_device();
            }
            UiMsg::Session(_, SessionEvent::StreamerSettings(settings)) => {
                self.device.borrow_mut().streamer = Some(settings);
                self.refresh_device();
            }
            UiMsg::Session(_, SessionEvent::LoginSucceeded) => self.login_succeeded(),
            UiMsg::Session(_, SessionEvent::StreamStarting { kind, leg }) => {
                // The pipeline already switched its branch, on the session's thread, before this event.
                info!("starting {} ({leg:?})", kind.label());
                self.stream.borrow_mut().on_starting(kind);
                self.refresh_stream_ui();
            }
            UiMsg::Session(_, SessionEvent::StreamActive(kind)) => {
                self.stream.borrow_mut().on_active(kind);
                self.refresh_stream_ui();
            }
            UiMsg::Session(_, SessionEvent::StreamFailed { kind, reason, offer_auto }) => {
                self.stream.borrow_mut().on_failed(kind, &reason, offer_auto);
                self.refresh_stream_ui();
            }
            UiMsg::Session(
                generation,
                ev @ (SessionEvent::WebRtcOffer { .. } | SessionEvent::WebRtcCandidate { .. }),
            ) => {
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
            UiMsg::PipelineError(text) => {
                error!("pipeline error: {text}");
                if let Some(s) = self.session.borrow().as_ref() {
                    s.request_keyframe();
                }
            }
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
        if *profile != before
            && let Err(e) = self.store.upsert(&profile)
        {
            warn!("saving the profile: {e:#}");
        }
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
            audio: false,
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
        if let Some(old) = self.session.borrow_mut().take() {
            self.rt.spawn(old.shutdown());
        }
    }

    pub fn send(&self, ev: InputEvent) {
        if let Some(s) = self.session.borrow().as_ref() {
            s.send(ev);
        }
    }

    /// Releases every key and button held on the remote machine.
    pub fn release_held(&self) {
        let events = self.tracker.borrow_mut().release_all();
        for ev in events {
            self.send(ev);
        }
    }

    /// Rebuilds the bar's Keys menu from the profile; call after any edit to its shortcuts or macros. A playing
    /// macro that the edit deleted or renamed is stopped.
    pub fn rebuild_keys_menu(&self) {
        let released = self.playback.borrow_mut().stop_if_removed(&self.profile.borrow().macros);
        if let Some(released) = released {
            self.end_playback(released);
        }
        let menu = crate::ui::keys::keys_menu(&self.profile.borrow());
        self.win.bar().set_keys_menu(menu.upcast_ref());
    }

    /// Plays the profile's macro at `index`, stopping (and releasing) any macro already playing first. A macro that
    /// can't be played (unknown key, over the event limit) is ignored.
    /// While "Typing…" shows (kvmd hasn't yet accepted text sent to its typer), macros don't play. kvmd queues HID
    /// events in order, so this mainly keeps the bar's activity simple: it doesn't stop a macro's keys from following
    /// text that kvmd accepted but is still typing.
    pub fn play_macro(self: &Rc<Self>, index: usize) {
        if self.activity.borrow().typing() {
            debug!("not playing macro {index}: text is being sent to the typer");
            return;
        }
        let Some(saved) = self.profile.borrow().macros.get(index).cloned() else { return };
        let Some(schedule) = playable_schedule(&saved) else { return };
        debug!("playing macro {index} ({} steps)", schedule.len());
        self.cancel_macro_timer();
        let released = self.playback.borrow_mut().start(&saved, schedule);
        for ev in released {
            self.send(ev);
        }
        self.activity.borrow_mut().macro_started(&saved.name);
        self.refresh_activity();
        self.schedule_macro_step();
    }

    /// Stops the playing macro, if any: releases what it holds and clears the bar's activity.
    pub fn stop_macro(&self) {
        let released = self.playback.borrow_mut().stop();
        if let Some(released) = released {
            self.end_playback(released);
        }
    }

    pub fn macro_playing(&self) -> bool {
        self.playback.borrow().is_playing()
    }

    /// After playback has stopped: cancels its timer, sends `released` and takes "Playing…" off the bar.
    fn end_playback(&self, released: Vec<InputEvent>) {
        self.cancel_macro_timer();
        for ev in released {
            self.send(ev);
        }
        self.activity.borrow_mut().macro_ended();
        self.refresh_activity();
    }

    /// Shows the current activity in the bar, and keeps the bar revealed while a notice shows.
    fn refresh_activity(&self) {
        // Copied out, so no borrow is held while GTK runs.
        let (shown, notice) = {
            let activity = self.activity.borrow();
            (activity.shown().map(|(t, stop)| (t.into_owned(), stop)), activity.has_notice())
        };
        self.win.bar().set_activity(shown.as_ref().map(|(t, _)| t.as_str()), shown.as_ref().is_some_and(|(_, s)| *s));
        self.win.reveal_bar_for_notice(notice);
    }

    /// Shows the one-line `text` in the bar's activity slot for 5 s, without a Stop button, in place of any other
    /// activity. In unpinned full screen the bar is revealed meanwhile. A newer activity replaces it.
    pub(crate) fn show_notice(self: &Rc<Self>, text: &str) {
        if let Some(id) = self.notice_timer.borrow_mut().take() {
            id.remove();
        }
        let id = self.activity.borrow_mut().notice(text.to_owned());
        self.refresh_activity();
        let weak = Rc::downgrade(self);
        let source = glib::timeout_add_local_once(NOTICE_FOR, move || {
            let Some(v) = weak.upgrade() else { return };
            // The source is gone once it has fired: forget it without removing it.
            v.notice_timer.borrow_mut().take();
            let ended = v.activity.borrow_mut().notice_ended(id);
            if ended {
                v.refresh_activity();
            }
        });
        *self.notice_timer.borrow_mut() = Some(source);
    }

    /// Types `text` on the remote machine with kvmd's typer. A playing macro is stopped first (its releases go out
    /// before the text). The bar shows "Typing…" until kvmd accepts the text, which can be before the remote has
    /// finished typing it; an error shows in the bar's activity slot for 5 s.
    pub fn type_text(self: &Rc<Self>, text: String) {
        self.stop_macro();
        debug!("typing {} characters", text.chars().count());
        let session = self.session.borrow();
        let Some(s) = session.as_ref() else {
            self.show_notice(&type_error(&kvmd_client::Error::Unreachable("not connected".into())));
            return;
        };
        self.activity.borrow_mut().typing_started();
        self.refresh_activity();
        let tx = self.tx.clone();
        s.print_text(
            text,
            Box::new(move |result| {
                let _ = tx.send_blocking(UiMsg::Printed(result));
            }),
        );
    }

    /// A `print_text` has reported back: kvmd accepted the text (it may still be typing it) or refused it.
    fn printed(self: &Rc<Self>, result: Result<(), kvmd_client::Error>) {
        self.activity.borrow_mut().typing_ended();
        match result {
            Ok(()) => {
                debug!("text accepted by the typer");
                self.refresh_activity();
            }
            Err(e) => {
                warn!("typing text: {e}");
                self.show_notice(&type_error(&e));
            }
        }
    }

    fn cancel_macro_timer(&self) {
        if let Some(id) = self.macro_timer.borrow_mut().take() {
            id.remove();
        }
    }

    /// Waits for the next step of the playing macro, or ends playback after the last one.
    fn schedule_macro_step(self: &Rc<Self>) {
        let Some(delay) = self.playback.borrow().next_delay() else {
            self.stop_macro();
            return;
        };
        let weak = Rc::downgrade(self);
        let id = glib::timeout_add_local_once(delay, move || {
            let Some(v) = weak.upgrade() else { return };
            // The source is gone once it has fired: forget it without removing it.
            v.macro_timer.borrow_mut().take();
            let ev = v.playback.borrow_mut().next_event();
            if let Some(ev) = ev {
                v.send(ev);
            }
            v.schedule_macro_step();
        });
        *self.macro_timer.borrow_mut() = Some(id);
    }

    /// System → Reconnect. A playing macro is stopped first, so its releases are queued while the connection that
    /// received its presses is still up (the status only goes to `Connecting`, which doesn't end playback).
    pub fn reconnect(&self) {
        self.stop_macro();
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

    pub fn bar_use(&self) -> BarUse {
        self.bar_use.get()
    }

    pub fn hid(&self) -> Option<HidState> {
        self.device.borrow().hid.clone()
    }

    /// What the PiKVM offers, as last reported. Don't hold the borrow across a call back into the viewer.
    pub(crate) fn device(&self) -> Ref<'_, DeviceSnapshot> {
        self.device.borrow()
    }

    /// Shows the device state: the bar's Power, Drive and GPIO menus and System → Device settings….
    fn refresh_device(&self) {
        let view = device_view(&self.device.borrow());
        self.device_settings.set_enabled(view.settings);
        self.win.bar().set_device_items(&view);
        for f in self.device_listeners.borrow().iter() {
            f(self);
        }
        let dialog = self.settings_dialog.borrow().upgrade();
        if let Some(d) = dialog {
            d.refresh(self);
        }
        let dialog = self.drive_dialog.borrow().upgrade();
        if let Some(d) = dialog {
            d.refresh(self);
        }
    }

    /// Calls `f` whenever the device state may have changed (any device event, the connection going up or down, a
    /// new session). `f` must not register another listener.
    pub(crate) fn on_device_changed(&self, f: impl Fn(&Viewer) + 'static) {
        self.device_listeners.borrow_mut().push(Box::new(f));
    }

    /// Performs `call` on the PiKVM; `then` runs on the GTK thread exactly once with the outcome, at once with
    /// `Error::Unreachable` without a session. `Viewer::report` is the usual `then`.
    pub(crate) fn device_call(
        self: &Rc<Self>,
        call: DeviceCall,
        then: impl FnOnce(&Rc<Viewer>, Result<(), kvmd_client::Error>) + 'static,
    ) {
        debug!("device call {}", call.path());
        let session = self.session.borrow();
        let Some(s) = session.as_ref() else {
            drop(session);
            then(self, Err(kvmd_client::Error::Unreachable("not connected".into())));
            return;
        };
        let id = self.last_device_call.get() + 1;
        self.last_device_call.set(id);
        self.device_calls.borrow_mut().insert(id, Box::new(then));
        let tx = self.tx.clone();
        s.device_call(
            call,
            Box::new(move |result| {
                let _ = tx.send_blocking(UiMsg::DeviceDone(id, result));
            }),
        );
    }

    /// Saves the current frame to `dest`; the outcome shows as a bar notice. Without a session it does so at once.
    pub(crate) fn save_snapshot(&self, dest: std::path::PathBuf) {
        let tx = self.tx.clone();
        let done: kvmd_client::session::SnapshotDone = Box::new(move |result| {
            let _ = tx.send_blocking(UiMsg::Screenshot(result));
        });
        let session = self.session.borrow();
        match session.as_ref() {
            Some(s) => s.save_snapshot(dest, done),
            None => done(Err(kvmd_client::Error::Unreachable("not connected".into()))),
        }
    }

    /// Whether this app is uploading an image.
    pub(crate) fn uploading(&self) -> bool {
        self.upload.borrow().is_some()
    }

    /// The running upload's image name and progress `(sent, total)`.
    pub(crate) fn upload_state(&self) -> Option<(String, u64, u64)> {
        self.upload.borrow().as_ref().map(|u| (u.name.clone(), u.sent, u.total))
    }

    /// Uploads the local file `path` (of `size` bytes, as last seen) as the image `name` (already checked with
    /// `upload_check`). Progress shows in the bar's activity slot and the Mass storage dialog; the outcome as a bar
    /// notice. Without a session it fails at once, as a notice.
    pub(crate) fn start_upload(self: &Rc<Self>, path: PathBuf, name: String, size: u64) {
        if self.uploading() {
            debug!("not uploading {name}: an upload is running");
            return;
        }
        let id = self.last_upload.get() + 1;
        self.last_upload.set(id);
        let progress_tx = self.tx.clone();
        let progress: kvmd_client::device::UploadProgress = Arc::new(move |sent, total| {
            let _ = progress_tx.try_send(UiMsg::UploadProgress(id, sent, total));
        });
        let done_tx = self.tx.clone();
        let done_name = name.clone();
        let done: kvmd_client::session::DeviceDone = Box::new(move |result| {
            let _ = done_tx.try_send(UiMsg::UploadDone(id, done_name, result));
        });
        let req = UploadRequest { path, name: name.clone() };
        let cancel = {
            let session = self.session.borrow();
            let Some(s) = session.as_ref() else {
                drop(session);
                done(Err(kvmd_client::Error::Unreachable("not connected".into())));
                return;
            };
            s.upload_image(req, progress, done)
        };
        info!("upload started ({size} bytes)");
        debug!("uploading {name}");
        *self.upload.borrow_mut() = Some(RunningUpload { id, name: name.clone(), sent: 0, total: size, cancel });
        self.activity.borrow_mut().upload_started(&name);
        self.refresh_activity();
        self.refresh_device();
    }

    /// Cancels the running upload, if any. It is forgotten at once (so closing the window isn't blocked again); the
    /// connection drops, kvmd removes the partial image, and the late `Cancelled` outcome shows "Upload cancelled".
    pub(crate) fn cancel_upload(&self) {
        let Some(upload) = self.upload.borrow_mut().take() else { return };
        info!("cancelling the upload");
        debug!("cancelling the upload of {}", upload.name);
        upload.cancel.cancel();
        self.activity.borrow_mut().upload_ended();
        self.refresh_activity();
        self.refresh_device();
    }

    fn upload_progressed(&self, id: u64, sent: u64, total: u64) {
        let percent = {
            let mut upload = self.upload.borrow_mut();
            let Some(u) = upload.as_mut().filter(|u| u.id == id) else { return };
            (u.sent, u.total) = (sent, total);
            crate::ui::device::percent(sent, total)
        };
        self.activity.borrow_mut().upload_progress(percent);
        self.refresh_activity();
        let dialog = self.drive_dialog.borrow().upgrade();
        if let Some(d) = dialog {
            d.show_upload(self);
        }
    }

    /// The upload `id` has ended. A cancelled one was already forgotten by `cancel_upload`: only its notice shows.
    fn upload_done(self: &Rc<Self>, id: u64, name: &str, result: Result<(), kvmd_client::Error>) {
        match &result {
            Ok(()) => info!("upload finished"),
            Err(kvmd_client::Error::Cancelled) => debug!("upload cancelled"),
            Err(e) => warn!("upload failed: {e}"),
        }
        debug!("upload of {name} ended");
        let current = self.upload.borrow().as_ref().is_some_and(|u| u.id == id);
        if current {
            // Finished: dropping its `UploadCancel` now cancels nothing.
            self.upload.borrow_mut().take();
            self.activity.borrow_mut().upload_ended();
            self.refresh_device();
        }
        self.show_notice(&upload_notice(name, &result));
    }

    /// Asks whether to cancel the running upload and close the window ("Cancel upload and close" closes it).
    fn ask_close_while_uploading(self: &Rc<Self>) {
        let Some((name, _, _)) = self.upload_state() else { return };
        if self.close_prompt_open.replace(true) {
            return;
        }
        let (heading, body) = close_upload_copy(&name);
        let dialog = adw::AlertDialog::new(Some(heading), Some(&body));
        dialog.add_responses(&[("keep", "Keep uploading"), ("close", "Cancel upload and close")]);
        dialog.set_response_appearance("close", adw::ResponseAppearance::Destructive);
        dialog.set_default_response(Some("keep"));
        dialog.set_close_response("keep");
        self.win.track_bar_dialog(&dialog);
        let this = self.clone();
        glib::spawn_future_local(async move {
            let response = dialog.choose_future(Some(this.win.window())).await;
            this.close_prompt_open.set(false);
            if response == "close" {
                this.cancel_upload();
                // `upload` is empty now, so this close passes.
                this.win.window().close();
            }
        });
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

/// The usual `then` of `Viewer::device_call`: an error shows as the bar notice "Couldn't <what>: <error>". kvmd
/// answering 401 shows as "authentication required", like a failed `print_text`: a device call never logs in again.
pub(crate) fn report(what: &str) -> impl FnOnce(&Rc<Viewer>, Result<(), kvmd_client::Error>) + 'static {
    let what = what.to_owned();
    move |v, result| {
        if let Err(e) = result {
            warn!("device call ({what}): {e}");
            v.show_notice(&device_error(&what, &e));
        }
    }
}

/// The bar's notice once an upload of the image `name` has ended.
fn upload_notice(name: &str, result: &Result<(), kvmd_client::Error>) -> String {
    match result {
        Ok(()) => format!("Uploaded {name}"),
        Err(kvmd_client::Error::Cancelled) => "Upload cancelled".into(),
        Err(kvmd_client::Error::Stalled) => format!("Upload of {name} stalled: the PiKVM stopped taking data"),
        Err(e) => format!("Couldn't upload {name}: {e}"),
    }
}

/// The question asked when the window closes during an upload: heading and body.
fn close_upload_copy(name: &str) -> (&'static str, String) {
    (
        "Cancel the upload?",
        format!("Closing the window stops uploading {name}. The partial image is removed from the PiKVM."),
    )
}

/// The bar's notice for a failed `print_text`.
fn type_error(e: &kvmd_client::Error) -> String {
    format!("Couldn't type the text: {e}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn type_error_is_one_line() {
        let e = kvmd_client::Error::Unreachable("not connected".into());
        assert_eq!(type_error(&e), "Couldn't type the text: unreachable: not connected");
    }

    fn shown(a: &Activity) -> Option<(String, bool)> {
        a.shown().map(|(t, stop)| (t.into_owned(), stop))
    }

    fn text(t: &str, stoppable: bool) -> Option<(String, bool)> {
        Some((t.to_owned(), stoppable))
    }

    #[test]
    fn notice_shows_until_its_time_is_up() {
        let mut a = Activity::default();
        assert_eq!(shown(&a), None);
        let id = a.notice("Couldn't type the text: x".into());
        assert!(a.has_notice());
        assert_eq!(shown(&a), text("Couldn't type the text: x", false));
        assert!(a.notice_ended(id));
        assert!(!a.has_notice());
        assert_eq!(shown(&a), None);
    }

    #[test]
    fn newer_activity_replaces_the_notice_and_its_timer_leaves_it_alone() {
        let mut a = Activity::default();
        let id = a.notice("Couldn't type the text: x".into());
        a.macro_started("Login");
        assert!(!a.has_notice());
        assert_eq!(shown(&a), text("Playing Login…", true));
        assert!(!a.notice_ended(id), "the old notice's timer must not clear the macro");
        assert_eq!(shown(&a), text("Playing Login…", true));
        a.macro_ended();

        let id = a.notice("Couldn't type the text: x".into());
        a.typing_started();
        assert_eq!(shown(&a), text(TYPING, false));
        assert!(!a.notice_ended(id));
        assert_eq!(shown(&a), text(TYPING, false));
    }

    #[test]
    fn a_newer_notice_outlives_the_older_ones_timer() {
        let mut a = Activity::default();
        let old = a.notice("first".into());
        let new = a.notice("second".into());
        assert!(!a.notice_ended(old));
        assert_eq!(shown(&a), text("second", false));
        assert!(a.notice_ended(new));
        assert_eq!(shown(&a), None);
    }

    #[test]
    fn typing_that_ends_during_a_notice_leaves_it_and_other_typing_returns_after() {
        let mut a = Activity::default();
        a.typing_started();
        a.typing_started();
        // The first print fails: its error covers "Typing…" for the second.
        a.typing_ended();
        let id = a.notice("Couldn't type the text: x".into());
        assert!(a.typing());
        assert_eq!(shown(&a), text("Couldn't type the text: x", false));
        assert!(a.notice_ended(id));
        assert_eq!(shown(&a), text(TYPING, false));
        a.typing_ended();
        assert!(!a.typing());
        assert_eq!(shown(&a), None);
        a.typing_ended();
        assert!(!a.typing(), "never below zero");
    }

    #[test]
    fn activity_upload_is_stoppable_and_below_macro() {
        let mut a = Activity::default();
        a.upload_started("a.iso");
        assert_eq!(shown(&a), text("Uploading a.iso… 0%", true));
        a.upload_progress(42);
        assert_eq!(shown(&a), text("Uploading a.iso… 42%", true));
        assert_eq!(a.stop_target(), Some(StopTarget::Upload));

        a.typing_started();
        assert_eq!(shown(&a), text("Uploading a.iso… 42%", true), "typing shows below the upload");
        a.typing_ended();

        a.macro_started("Login");
        assert_eq!(shown(&a), text("Playing Login…", true));
        assert_eq!(a.stop_target(), Some(StopTarget::Macro));

        let id = a.notice("Couldn't remove x".into());
        assert_eq!(shown(&a), text("Couldn't remove x", false));
        assert_eq!(a.stop_target(), None);
        a.upload_progress(43);
        assert!(a.has_notice(), "progress doesn't replace a notice");
        assert!(a.notice_ended(id));

        a.macro_ended();
        assert_eq!(shown(&a), text("Uploading a.iso… 43%", true));
        a.upload_ended();
        assert_eq!(shown(&a), None);
        assert_eq!(a.stop_target(), None);
        a.upload_progress(50);
        assert_eq!(shown(&a), None, "progress after the end shows nothing");
    }

    #[test]
    fn upload_start_replaces_the_notice() {
        let mut a = Activity::default();
        let id = a.notice("Upload cancelled".into());
        a.upload_started("b.img");
        assert!(!a.has_notice());
        assert!(!a.notice_ended(id));
        assert_eq!(shown(&a), text("Uploading b.img… 0%", true));
    }

    #[test]
    fn upload_notices() {
        assert_eq!(upload_notice("a.iso", &Ok(())), "Uploaded a.iso");
        assert_eq!(upload_notice("a.iso", &Err(kvmd_client::Error::Cancelled)), "Upload cancelled");
        let e = kvmd_client::Error::LocalFile("the file changed while uploading".into());
        assert_eq!(upload_notice("a.iso", &Err(e)), "Couldn't upload a.iso: the file changed while uploading");
        assert_eq!(
            upload_notice("a.iso", &Err(kvmd_client::Error::Stalled)),
            "Upload of a.iso stalled: the PiKVM stopped taking data"
        );
    }

    #[test]
    fn close_prompt_copy() {
        let (heading, body) = close_upload_copy("a.iso");
        assert_eq!(heading, "Cancel the upload?");
        assert_eq!(body, "Closing the window stops uploading a.iso. The partial image is removed from the PiKVM.");
    }

    const ON_BAR: BarUse = BarUse { pointer_on_bar: true, menu_open: false };
    const MENU: BarUse = BarUse { pointer_on_bar: false, menu_open: true };
    const BOTH: BarUse = BarUse { pointer_on_bar: true, menu_open: true };

    #[test]
    fn bar_use_entering_releases() {
        assert!(BarUse::entering_use(BarUse::default(), ON_BAR));
        assert!(BarUse::entering_use(ON_BAR, BOTH));
        assert!(!BarUse::entering_use(BOTH, MENU));
        assert!(!BarUse::entering_use(BarUse::default(), BarUse::default()));
        assert!(BarUse::entering_use(MENU, BOTH));
        assert!(BarUse::entering_use(BarUse::default(), MENU));
    }

    #[test]
    fn losing_the_session_ends_playback() {
        use std::time::Duration;
        assert!(status_ends_playback(&SessionStatus::Reconnecting { attempt: 1, delay: Duration::from_secs(1) }));
        assert!(status_ends_playback(&SessionStatus::Closed));
        assert!(status_ends_playback(&SessionStatus::Failed("x".into())));
        assert!(status_ends_playback(&SessionStatus::LoginRefused));
        assert!(!status_ends_playback(&SessionStatus::Live));
        assert!(!status_ends_playback(&SessionStatus::NoSignal));
        assert!(!status_ends_playback(&SessionStatus::Connecting));
    }

    #[test]
    fn bar_use_in_use() {
        assert!(!BarUse::default().in_use());
        assert!(ON_BAR.in_use());
        assert!(MENU.in_use());
        assert!(BOTH.in_use());
    }
}
