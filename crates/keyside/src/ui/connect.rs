//! Connection flow: certificate pinning, login prompts, keyring and "Trust new certificate…".

use std::rc::Rc;

use adw::prelude::*;
use kvmd_client::auth::{Credentials, Password};
use kvmd_client::tls::{Fingerprint, fetch_fingerprint};
use tracing::warn;

use crate::ui::dialogs::{LOGIN_REFUSED_TEXT, confirm_certificate, login_dialog};
use crate::ui::viewer::{PendingLogin, Viewer};

impl Viewer {
    /// Pins the certificate if needed, obtains credentials and connects.
    pub async fn start(self: &Rc<Self>, stdin_password: Option<Password>) {
        let profile = self.profile();
        match (profile.pin(), &profile.fingerprint) {
            (Some(_), _) => {}
            (None, Some(_)) => {
                self.show_status(Some("The stored certificate fingerprint for this profile is invalid."));
                return;
            }
            (None, None) => match self.pin_new_certificate(None, false).await {
                PinOutcome::Trusted => {}
                PinOutcome::Cancelled => {
                    self.show_status(Some("Disconnected"));
                    return;
                }
                PinOutcome::Unreachable(text) => {
                    self.show_status(Some(&text));
                    return;
                }
            },
        }

        let profile = self.profile();
        if let Some(password) = stdin_password {
            self.connect(Credentials { user: profile.user, password, totp: None }, None);
            return;
        }
        if !profile.uses_2fa {
            match self.secrets.get(&profile.keyring_account()) {
                Ok(Some(password)) => {
                    self.connect(
                        Credentials { user: profile.user, password: Password::new(password), totp: None },
                        None,
                    );
                    return;
                }
                Ok(None) => {}
                Err(e) => warn!("keyring: {e:#}"),
            }
        }
        let prefill = self.keyring_password();
        self.prompt_login_and_connect(&profile.user, prefill.as_deref(), None).await;
    }

    fn keyring_password(&self) -> Option<String> {
        match self.secrets.get(&self.profile().keyring_account()) {
            Ok(p) => p,
            Err(e) => {
                warn!("keyring: {e:#}");
                None
            }
        }
    }

    /// Fetches the presented fingerprint and asks the user. Saves the pin when trusted. Touches no overlay.
    /// `from_bar`: asked from the bar's System menu, so the dialog counts as a bar dialog while open.
    async fn pin_new_certificate(self: &Rc<Self>, previous: Option<&Fingerprint>, from_bar: bool) -> PinOutcome {
        let profile = self.profile();
        let ep = profile.endpoint();
        let presented = match self.rt.spawn(async move { fetch_fingerprint(&ep).await }).await {
            Ok(Ok(fp)) => fp,
            Ok(Err(e)) => {
                return PinOutcome::Unreachable(format!("Cannot reach {}:{}: {e}", profile.host, profile.port));
            }
            Err(e) => return PinOutcome::Unreachable(format!("Cannot reach {}:{}: {e}", profile.host, profile.port)),
        };
        // A prompt on a closed window never answers, and would hold this viewer forever.
        if self.closed() {
            return PinOutcome::Cancelled;
        }
        let opening = |dialog: &adw::AlertDialog| {
            if from_bar {
                self.window().track_bar_dialog(dialog);
            }
        };
        if !confirm_certificate(self.window().window(), &profile.host, profile.port, &presented, previous, opening)
            .await
        {
            return PinOutcome::Cancelled;
        }
        if self.closed() {
            return PinOutcome::Cancelled;
        }
        let mut updated = self.profile();
        updated.fingerprint = Some(presented.to_hex());
        self.save_profile(&updated);
        *self.profile.borrow_mut() = updated;
        PinOutcome::Trusted
    }

    async fn prompt_login_and_connect(self: &Rc<Self>, user: &str, password: Option<&str>, error: Option<&str>) {
        if self.closed() {
            return;
        }
        let name = self.profile().name;
        let Some(input) = login_dialog(self.window().window(), &name, user, password, error).await else {
            self.show_status(Some("Disconnected"));
            return;
        };
        let pending = PendingLogin {
            user: input.user.clone(),
            password: input.password.clone(),
            totp_used: input.totp.is_some(),
            remember: input.remember,
        };
        self.connect(Credentials { user: input.user, password: input.password, totp: input.totp }, Some(pending));
    }

    /// The session was refused: ask again, starting from what was typed last.
    pub(crate) async fn login_refused(self: &Rc<Self>) {
        let last = self.creds.borrow().clone();
        let (user, password) = match last {
            Some(c) => (c.user, Some(c.password.expose().to_owned())),
            None => (self.profile().user, self.keyring_password()),
        };
        self.prompt_login_and_connect(&user, password.as_deref(), Some(LOGIN_REFUSED_TEXT)).await;
    }

    /// Saves what the successful login taught us: the password, 2FA use and a changed user name.
    pub(crate) fn login_succeeded(&self) {
        let Some(pending) = self.pending.borrow_mut().take() else { return };
        if self.closed() {
            return;
        }
        let mut profile = self.profile();
        let mut changed = false;
        if pending.user != profile.user {
            profile.user = pending.user;
            changed = true;
        }
        if pending.totp_used && !profile.uses_2fa {
            profile.uses_2fa = true;
            changed = true;
        }
        if changed {
            self.save_profile(&profile);
            *self.profile.borrow_mut() = profile.clone();
        }
        if pending.remember
            && let Err(e) = self.secrets.set(&profile.keyring_account(), pending.password.expose())
        {
            warn!("saving the password to the keyring: {e:#}");
        }
    }

    /// System → Trust new certificate…  Leaves the overlay alone: a live session keeps working until trusted.
    pub(crate) async fn trust_new_certificate(self: &Rc<Self>) {
        let previous = self.profile().pin();
        match self.pin_new_certificate(previous.as_ref(), true).await {
            PinOutcome::Cancelled => {}
            PinOutcome::Unreachable(text) => {
                let dialog = adw::AlertDialog::new(Some("Cannot check the certificate"), Some(&text));
                dialog.add_response("ok", "OK");
                self.window().track_bar_dialog(&dialog);
                dialog.choose_future(Some(self.window().window())).await;
            }
            PinOutcome::Trusted => {
                let profile = self.profile();
                let creds = self.creds.borrow().clone();
                match creds {
                    // A 2FA code is single use: ask again, with the password prefilled.
                    Some(c) if !profile.uses_2fa => self.connect(c, None),
                    Some(c) => {
                        self.prompt_login_and_connect(&c.user, Some(c.password.expose()), None).await;
                    }
                    None => self.start(None).await,
                }
            }
        }
    }
}

enum PinOutcome {
    Trusted,
    Cancelled,
    Unreachable(String),
}
