//! Image uploads to the PiKVM's mass storage.

use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use adw::prelude::*;
use gtk::glib;
use kvmd_client::device::UploadRequest;
use kvmd_client::session::UploadCancel;
use tracing::{debug, info, warn};

use super::{UiMsg, Viewer};

/// This app's running upload. The upload's own connection outlives `/api/ws` reconnects and new logins, so its
/// messages carry `id`, not the session's generation.
pub(super) struct RunningUpload {
    id: u64,
    name: String,
    /// The latest progress: bytes sent and the file's size.
    sent: u64,
    total: u64,
    /// Dropping it cancels the upload.
    cancel: UploadCancel,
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

impl Viewer {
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

    pub(super) fn upload_progressed(&self, id: u64, sent: u64, total: u64) {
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
    pub(super) fn upload_done(self: &Rc<Self>, id: u64, name: &str, result: Result<(), kvmd_client::Error>) {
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
    pub(super) fn ask_close_while_uploading(self: &Rc<Self>) {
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
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
