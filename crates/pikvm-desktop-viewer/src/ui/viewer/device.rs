//! Device calls and the device state shown by the bar.

use std::cell::Ref;
use std::rc::Rc;

use kvmd_client::device::DeviceCall;
use tracing::{debug, warn};

use super::{UiMsg, Viewer};
use crate::ui::device::{DeviceSnapshot, device_error, device_view};

/// What runs on the GTK thread once a device call has answered.
pub(super) type DeviceThen = Box<dyn FnOnce(&Rc<Viewer>, Result<(), kvmd_client::Error>)>;

/// What runs whenever the device state is shown afresh (`Viewer::on_device_changed`).
pub(super) type DeviceListener = Box<dyn Fn(&Viewer)>;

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

impl Viewer {
    /// What the PiKVM offers, as last reported. Don't hold the borrow across a call back into the viewer.
    pub(crate) fn device(&self) -> Ref<'_, DeviceSnapshot> {
        self.device.borrow()
    }

    /// Shows the device state: the bar's Power, Drive and GPIO menus and System → Device settings….
    pub(super) fn refresh_device(&self) {
        let view = device_view(&self.device.borrow());
        self.device_settings.set_enabled(view.settings);
        self.reset_stream.set_enabled(self.device.borrow().online);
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
        self.session_call(then, |s, done| s.device_call(call, done));
    }

    /// Restarts the PiKVM's video streamer (System → Reset video stream); a failure shows as a bar notice.
    pub(crate) fn reset_stream(self: &Rc<Self>) {
        if !self.device().online {
            return;
        }
        debug!("reset the video stream");
        self.session_call(report("reset the video stream"), |s, done| s.reset_streamer(done));
    }

    /// Starts `start` on the session with a completion that runs `then` on the GTK thread exactly once, or runs
    /// `then` at once with `Error::Unreachable` without a session.
    fn session_call(
        self: &Rc<Self>,
        then: impl FnOnce(&Rc<Viewer>, Result<(), kvmd_client::Error>) + 'static,
        start: impl FnOnce(&kvmd_client::session::SessionHandle, kvmd_client::session::DeviceDone),
    ) {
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
        start(
            s,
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
}
