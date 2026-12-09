//! Certificate and login dialogs (spec section 6).

use adw::prelude::*;
use gtk::glib;
use kvmd_client::auth::Password;
use kvmd_client::tls::Fingerprint;

/// What the user entered in the login dialog.
pub struct LoginInput {
    pub user: String,
    pub password: Password,
    pub totp: Option<String>,
    pub remember: bool,
}

pub const LOGIN_REFUSED_TEXT: &str = "Login refused. Check the user name, password and 2FA code.";

fn certificate_copy(
    host: &str,
    port: u16,
    presented: &Fingerprint,
    previous: Option<&Fingerprint>,
) -> (&'static str, String) {
    let heading = if previous.is_some() { "The PiKVM's certificate changed" } else { "Trust this PiKVM?" };
    let mut body = String::new();
    if let Some(old) = previous {
        body.push_str(&format!("Previously trusted:\n{}\n\n", old.to_colon_hex()));
    }
    body.push_str(&format!(
        "{host}:{port} presented a certificate with this SHA-256 fingerprint:\n\n{}\n\nCompare it with the PiKVM's own certificate before trusting it. On the PiKVM, run:\nopenssl x509 -noout -fingerprint -sha256 -in /etc/kvmd/nginx/ssl/server.crt",
        presented.to_colon_hex()
    ));
    (heading, body)
}

/// Asks whether to trust `presented`. True only for the `trust` response. `opening` is called with the dialog just
/// before it is presented.
pub async fn confirm_certificate(
    parent: &impl IsA<gtk::Widget>,
    host: &str,
    port: u16,
    presented: &Fingerprint,
    previous: Option<&Fingerprint>,
    opening: impl FnOnce(&adw::AlertDialog),
) -> bool {
    let (heading, body) = certificate_copy(host, port, presented, previous);
    let dialog = adw::AlertDialog::new(Some(heading), Some(&body));
    dialog.add_responses(&[("cancel", "Cancel"), ("trust", "Trust and connect")]);
    dialog.set_response_appearance("trust", adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some("trust"));
    dialog.set_close_response("cancel");
    opening(&dialog);
    dialog.choose_future(Some(parent)).await == "trust"
}

/// Asks for the login. `None` when cancelled.
pub async fn login_dialog(
    parent: &impl IsA<gtk::Widget>,
    profile_name: &str,
    user: &str,
    password_prefill: Option<&str>,
    error: Option<&str>,
) -> Option<LoginInput> {
    let dialog = adw::AlertDialog::new(Some(&format!("Log in to {profile_name}")), error);
    dialog.add_responses(&[("cancel", "Cancel"), ("login", "Log in")]);
    dialog.set_response_appearance("login", adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some("login"));
    dialog.set_close_response("cancel");

    let user_row = adw::EntryRow::builder().title("User").text(user).activates_default(true).build();
    let password_row = adw::PasswordEntryRow::builder().title("Password").activates_default(true).build();
    if let Some(p) = password_prefill {
        password_row.set_text(p);
    }
    let totp_row = adw::EntryRow::builder().title("2FA code (if enabled)").activates_default(true).build();
    let remember_row = adw::SwitchRow::builder().title("Remember password in the system keyring").active(true).build();
    let group = adw::PreferencesGroup::new();
    for row in [
        user_row.upcast_ref::<gtk::Widget>(),
        password_row.upcast_ref(),
        totp_row.upcast_ref(),
        remember_row.upcast_ref(),
    ] {
        group.add(row);
    }
    dialog.set_extra_child(Some(&group));

    // Focus the first empty field once the dialog is up.
    let target: gtk::Widget = if user.is_empty() { user_row.clone().upcast() } else { password_row.clone().upcast() };
    glib::idle_add_local_once(move || {
        target.grab_focus();
    });

    if dialog.choose_future(Some(parent)).await != "login" {
        return None;
    }
    let totp = totp_row.text().trim().to_owned();
    Some(LoginInput {
        user: user_row.text().to_string(),
        password: Password::new(password_row.text().to_string()),
        totp: (!totp.is_empty()).then_some(totp),
        remember: remember_row.is_active(),
    })
}

/// A dialog body: `content` above a right-aligned row of `buttons`, inside a header-bar toolbar view.
pub(crate) fn dialog_view(content: &[&gtk::Widget], buttons: &[&gtk::Button]) -> adw::ToolbarView {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    row.set_halign(gtk::Align::End);
    for b in buttons {
        row.append(*b);
    }
    let body = gtk::Box::new(gtk::Orientation::Vertical, 18);
    body.set_margin_top(12);
    body.set_margin_bottom(18);
    body.set_margin_start(18);
    body.set_margin_end(18);
    for w in content {
        body.append(*w);
    }
    body.append(&row);
    let view = adw::ToolbarView::new();
    view.add_top_bar(&adw::HeaderBar::new());
    view.set_content(Some(&body));
    view
}

pub(crate) fn close_on_click(button: &gtk::Button, dialog: &adw::Dialog) {
    let dialog = dialog.downgrade();
    button.connect_clicked(move |_| {
        if let Some(d) = dialog.upgrade() {
            d.close();
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn certificate_copy_new_and_changed() {
        let (a, b) = (Fingerprint([0xAA; 32]), Fingerprint([0xBB; 32]));
        let (h, body) = certificate_copy("h", 8443, &a, None);
        assert_eq!(h, "Trust this PiKVM?");
        assert!(body.starts_with("h:8443 presented a certificate with this SHA-256 fingerprint:\n\nAA:AA"));
        assert!(body.ends_with("-in /etc/kvmd/nginx/ssl/server.crt"));
        let (h, body) = certificate_copy("h", 8443, &a, Some(&b));
        assert_eq!(h, "The PiKVM's certificate changed");
        assert!(body.starts_with(&format!("Previously trusted:\n{}\n\nh:8443", b.to_colon_hex())));
    }
}
