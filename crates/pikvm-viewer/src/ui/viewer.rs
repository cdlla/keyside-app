//! One viewer: window + pipeline + kvmd session for a profile.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;

use adw::prelude::*;
use gtk::gdk;
use gtk::glib;
use kvmd_client::auth::Credentials;
use kvmd_client::hid::event::InputEvent;
use kvmd_client::proto::kvmd::HidState;
use kvmd_client::session::{SessionConfig, SessionEvent, SessionHandle, spawn_session};
use kvmd_client::timing::Timing;
use tracing::{error, info};

use crate::profiles::{Profile, ProfileStore};
use crate::secrets::SecretStore;
use crate::ui::status::status_text;
use crate::ui::window::ViewerWindow;
use crate::video::{SinkMode, VideoPipeline};

/// Messages delivered to the GTK main thread.
enum UiMsg {
    Session(SessionEvent),
    PipelineError(String),
}

pub struct Viewer {
    profile: Profile,
    // Used by the login and certificate dialogs (next task).
    #[allow(dead_code)]
    store: ProfileStore,
    #[allow(dead_code)]
    secrets: Arc<dyn SecretStore>,
    rt: tokio::runtime::Handle,
    win: Rc<ViewerWindow>,
    pipeline: Option<VideoPipeline>,
    session: RefCell<Option<SessionHandle>>,
    hid: RefCell<Option<HidState>>,
    tx: async_channel::Sender<UiMsg>,
}

impl Viewer {
    pub fn new(
        app: &adw::Application,
        profile: Profile,
        store: ProfileStore,
        secrets: Arc<dyn SecretStore>,
        rt: tokio::runtime::Handle,
    ) -> Rc<Viewer> {
        let (pipeline, paintable, startup_error) = match VideoPipeline::new_gtk(
            std::env::var("PIKVM_VIEWER_DECODER").ok().as_deref(),
            SinkMode::from_env(),
        ) {
            Ok((p, paintable)) => (Some(p), paintable, None),
            Err(e) => {
                error!("video pipeline: {e:#}");
                (None, gdk::Paintable::new_empty(0, 0), Some(format!("Video is unavailable: {e}")))
            }
        };
        let win = ViewerWindow::new(app, &profile.name, &paintable);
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
            profile,
            store,
            secrets,
            rt,
            win,
            pipeline,
            session: RefCell::new(None),
            hid: RefCell::new(None),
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

        let reconnect = gtk::gio::SimpleAction::new("reconnect", None);
        let weak = Rc::downgrade(&viewer);
        reconnect.connect_activate(move |_, _| {
            if let Some(v) = weak.upgrade() {
                v.reconnect();
            }
        });
        viewer.win.window().add_action(&reconnect);

        let weak = Rc::downgrade(&viewer);
        viewer.win.window().connect_close_request(move |_| {
            if let Some(v) = weak.upgrade() {
                v.shutdown();
            }
            glib::Propagation::Proceed
        });

        viewer.win.window().present();
        viewer
    }

    fn handle(&self, msg: UiMsg) {
        match msg {
            UiMsg::Session(SessionEvent::Status(status)) => {
                info!("status {status:?}");
                self.win.show_status(status_text(&status, &self.profile.name).as_deref());
            }
            UiMsg::Session(SessionEvent::Hid(hid)) => *self.hid.borrow_mut() = Some(hid),
            UiMsg::Session(SessionEvent::LoginSucceeded) => {}
            UiMsg::PipelineError(text) => {
                error!("pipeline error: {text}");
                if let Some(s) = self.session.borrow().as_ref() {
                    s.request_keyframe();
                }
            }
        }
    }

    /// Shows `text` on the status card (`None` hides it).
    pub fn show_status(&self, text: Option<&str>) {
        self.win.show_status(text);
    }

    pub fn window(&self) -> &ViewerWindow {
        &self.win
    }

    /// Starts a session with `creds`, using the profile's pinned certificate.
    pub fn connect(self: &Rc<Self>, creds: Credentials) {
        let pin = match (self.profile.pin(), &self.profile.fingerprint) {
            (Some(pin), _) => pin,
            (None, Some(_)) => {
                self.win.show_status(Some("The stored certificate fingerprint for this profile is invalid."));
                return;
            }
            (None, None) => {
                self.win.show_status(Some("This profile has no pinned certificate yet."));
                return;
            }
        };
        let Some(pipeline) = &self.pipeline else { return };
        if let Some(old) = self.session.borrow_mut().take() {
            self.rt.spawn(old.shutdown());
        }
        let cfg = SessionConfig { endpoint: self.profile.endpoint(), pin, credentials: creds, timing: Timing::default() };
        let tx = self.tx.clone();
        let handle = spawn_session(
            &self.rt,
            cfg,
            Box::new(pipeline.frame_pusher()),
            Box::new(move |ev| {
                let _ = tx.send_blocking(UiMsg::Session(ev));
            }),
        );
        *self.session.borrow_mut() = Some(handle);
    }

    pub fn send(&self, ev: InputEvent) {
        if let Some(s) = self.session.borrow().as_ref() {
            s.send(ev);
        }
    }

    pub fn reconnect(&self) {
        if let Some(s) = self.session.borrow().as_ref() {
            s.reconnect_now();
        }
    }

    pub fn hid(&self) -> Option<HidState> {
        self.hid.borrow().clone()
    }

    pub fn profile(&self) -> Profile {
        self.profile.clone()
    }

    fn shutdown(&self) {
        if let Some(s) = self.session.borrow_mut().take() {
            self.rt.spawn(s.shutdown());
        }
        if let Some(p) = &self.pipeline {
            p.stop();
        }
    }
}
