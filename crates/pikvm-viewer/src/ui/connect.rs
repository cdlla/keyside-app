//! Connection flow: certificate pinning, login prompts, keyring and "Trust new certificate…".

use std::rc::Rc;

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
            (None, None) => {
                if !self.pin_new_certificate(None).await {
                    return;
                }
            }
        }

        let profile = self.profile();
        if let Some(password) = stdin_password {
            self.connect(Credentials { user: profile.user, password, totp: None });
            return;
        }
        if !profile.uses_2fa {
            match self.secrets.get(&profile.keyring_account()) {
                Ok(Some(password)) => {
                    self.connect(Credentials { user: profile.user, password: Password::new(password), totp: None });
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

    /// Fetches the presented fingerprint and asks the user. True when trusted and saved.
    async fn pin_new_certificate(self: &Rc<Self>, previous: Option<&Fingerprint>) -> bool {
        let profile = self.profile();
        let ep = profile.endpoint();
        let fetched = self.rt.spawn(async move { fetch_fingerprint(&ep).await }).await;
        let presented = match fetched {
            Ok(Ok(fp)) => fp,
            Ok(Err(e)) => {
                self.show_status(Some(&format!("Cannot reach {}:{}: {e}", profile.host, profile.port)));
                return false;
            }
            Err(e) => {
                self.show_status(Some(&format!("Cannot reach {}:{}: {e}", profile.host, profile.port)));
                return false;
            }
        };
        if !confirm_certificate(self.window().window(), &profile.host, profile.port, &presented, previous).await {
            self.show_status(Some("Disconnected"));
            return false;
        }
        let mut updated = self.profile();
        updated.fingerprint = Some(presented.to_hex());
        if let Err(e) = self.store.upsert(&updated) {
            warn!("saving the pinned certificate: {e:#}");
        }
        *self.profile.borrow_mut() = updated;
        true
    }

    async fn prompt_login_and_connect(self: &Rc<Self>, user: &str, password: Option<&str>, error: Option<&str>) {
        let name = self.profile().name;
        let Some(input) = login_dialog(self.window().window(), &name, user, password, error).await else {
            self.show_status(Some("Disconnected"));
            return;
        };
        *self.pending.borrow_mut() = Some(PendingLogin {
            user: input.user.clone(),
            password: input.password.clone(),
            totp_used: input.totp.is_some(),
            remember: input.remember,
        });
        self.connect(Credentials { user: input.user, password: input.password, totp: input.totp });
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
            if let Err(e) = self.store.upsert(&profile) {
                warn!("saving the profile: {e:#}");
            }
            *self.profile.borrow_mut() = profile.clone();
        }
        if pending.remember
            && let Err(e) = self.secrets.set(&profile.keyring_account(), pending.password.expose())
        {
            warn!("saving the password to the keyring: {e:#}");
        }
    }

    /// Menu → Trust new certificate…
    pub(crate) async fn trust_new_certificate(self: &Rc<Self>) {
        let previous = self.profile().pin();
        if !self.pin_new_certificate(previous.as_ref()).await {
            return;
        }
        let creds = self.creds.borrow().clone();
        match creds {
            Some(c) => self.connect(c),
            None => self.start(None).await,
        }
    }
}
