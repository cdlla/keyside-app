//! The logic behind adding, editing and removing PiKVMs in the app: checking what the dialog holds and applying it to
//! the profile store and the keyring. No GTK in here.

use anyhow::{Result, bail};
use kvmd_client::stream::StreamMode;
use tracing::{debug, warn};

use crate::profiles::{BarPosition, Profile, ProfileStore};
use crate::secrets::SecretStore;

pub const NAME_EMPTY: &str = "Enter a name";
pub const NAME_TAKEN: &str = "Another PiKVM already has this name";
pub const ADDRESS_EMPTY: &str = "Enter the PiKVM's address";
pub const ADDRESS_SPACE: &str = "The address can't contain spaces";
pub const ADDRESS_PATH: &str = "Enter just the address, like pikvm.local";
pub const ADDRESS_PORT: &str = "The port must be a number from 1 to 65535";
pub const USER_EMPTY: &str = "Enter the user name";
pub const USER_SPACE: &str = "The user name can't contain spaces";

/// What the dialog's rows hold, as typed.
#[derive(Clone, Debug, PartialEq)]
pub struct ProfileForm {
    pub name: String,
    pub address: String,
    pub port: u16,
    pub user: String,
    pub stream: StreamMode,
    pub swap_cmd_ctrl: bool,
}

/// A checked form: trimmed name and user, host without scheme or port, final port.
#[derive(Clone, Debug, PartialEq)]
pub struct ValidForm {
    pub name: String,
    pub host: String,
    pub port: u16,
    pub user: String,
    pub stream: StreamMode,
    pub swap_cmd_ctrl: bool,
}

/// One reason per invalid field; `None` = fine.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FormErrors {
    pub name: Option<&'static str>,
    pub address: Option<&'static str>,
    pub user: Option<&'static str>,
}

/// The result of applying an edit to a saved profile.
#[derive(Clone, Debug, PartialEq)]
pub struct Edit {
    pub profile: Profile,
    /// The old keyring account, when it changed.
    pub old_account: Option<String>,
}

/// Splits what was typed in the address row into a host (no scheme, no brackets) and the port it carried, if any.
pub fn parse_address(input: &str) -> Result<(String, Option<u16>), &'static str> {
    let input = input.trim();
    if input.is_empty() {
        return Err(ADDRESS_EMPTY);
    }
    if input.chars().any(char::is_whitespace) {
        return Err(ADDRESS_SPACE);
    }
    let rest = ["https://", "http://"]
        .iter()
        .find_map(|scheme| {
            input.get(..scheme.len()).filter(|s| s.eq_ignore_ascii_case(scheme)).map(|_| &input[scheme.len()..])
        })
        .unwrap_or(input);
    let rest = rest.trim_end_matches('/');
    if rest.is_empty() {
        return Err(ADDRESS_EMPTY);
    }
    if rest.contains(['/', '?', '#', '@']) {
        return Err(ADDRESS_PATH);
    }
    if let Some(inner) = rest.strip_prefix('[') {
        let (host, after) = inner.split_once(']').ok_or(ADDRESS_PATH)?;
        if host.is_empty() {
            return Err(ADDRESS_PATH);
        }
        return match after {
            "" => Ok((host.to_owned(), None)),
            _ => match after.strip_prefix(':') {
                Some(port) => Ok((host.to_owned(), Some(parse_port(port)?))),
                None => Err(ADDRESS_PATH),
            },
        };
    }
    match rest.matches(':').count() {
        0 => Ok((rest.to_owned(), None)),
        1 => {
            let (host, port) = rest.split_once(':').expect("one colon");
            if host.is_empty() {
                return Err(ADDRESS_EMPTY);
            }
            Ok((host.to_owned(), Some(parse_port(port)?)))
        }
        _ => Ok((rest.to_owned(), None)),
    }
}

fn parse_port(s: &str) -> Result<u16, &'static str> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return Err(ADDRESS_PORT);
    }
    match s.parse::<u16>() {
        Ok(p) if p >= 1 => Ok(p),
        _ => Err(ADDRESS_PORT),
    }
}

/// Checks every field. `taken` holds the names of the *other* profiles (Edit passes every name except the one being
/// edited). A port in the address wins over `form.port`; without one, `form.port` must not be 0.
pub fn check_form(form: &ProfileForm, taken: &[String]) -> Result<ValidForm, FormErrors> {
    let name = form.name.trim();
    let user = form.user.trim();
    let mut errors = FormErrors::default();
    if name.is_empty() {
        errors.name = Some(NAME_EMPTY);
    } else if taken.iter().any(|t| t == name) {
        errors.name = Some(NAME_TAKEN);
    }
    let address = match parse_address(&form.address) {
        Ok((_, None)) if form.port == 0 => {
            errors.address = Some(ADDRESS_PORT);
            None
        }
        Ok(a) => Some(a),
        Err(e) => {
            errors.address = Some(e);
            None
        }
    };
    if user.is_empty() {
        errors.user = Some(USER_EMPTY);
    } else if user.chars().any(char::is_whitespace) {
        errors.user = Some(USER_SPACE);
    }
    match address {
        Some((host, port)) if errors == FormErrors::default() => Ok(ValidForm {
            name: name.to_owned(),
            host,
            port: port.unwrap_or(form.port),
            user: user.to_owned(),
            stream: form.stream,
            swap_cmd_ctrl: form.swap_cmd_ctrl,
        }),
        _ => Err(errors),
    }
}

/// A new profile with the defaults the CLI's `--add` uses.
pub fn new_profile(form: &ValidForm) -> Profile {
    Profile {
        name: form.name.clone(),
        host: form.host.clone(),
        port: form.port,
        user: form.user.clone(),
        fingerprint: None,
        uses_2fa: false,
        swap_cmd_ctrl: form.swap_cmd_ctrl,
        stream: form.stream,
        bar_pinned: false,
        bar_position: BarPosition::Top,
        shortcuts: vec![],
        macros: vec![],
        play_audio: false,
        touchpad: false,
        paste_keymap: None,
    }
}

/// Applies the form to a saved profile. The pin is cleared when the port changes or the host changes (ignoring ASCII
/// case). When the keyring account changes, `uses_2fa` is reset too and the old account is reported so its password
/// can be forgotten. Every other field is kept.
pub fn apply_edit(old: &Profile, form: &ValidForm) -> Edit {
    let mut profile = Profile {
        name: form.name.clone(),
        host: form.host.clone(),
        port: form.port,
        user: form.user.clone(),
        stream: form.stream,
        swap_cmd_ctrl: form.swap_cmd_ctrl,
        ..old.clone()
    };
    if !old.host.eq_ignore_ascii_case(&form.host) || old.port != form.port {
        profile.fingerprint = None;
    }
    let old_account = old.keyring_account();
    let old_account = (profile.keyring_account() != old_account).then_some(old_account);
    if old_account.is_some() {
        profile.uses_2fa = false;
    }
    Edit { profile, old_account }
}

/// Saves a new profile. Errors with [`NAME_TAKEN`] when the store already has `form.name`.
pub fn add_profile(store: &ProfileStore, form: &ValidForm) -> Result<Profile> {
    if store.get(&form.name)?.is_some() {
        bail!(NAME_TAKEN);
    }
    let profile = new_profile(form);
    store.upsert(&profile)?;
    debug!("added profile {} ({})", profile.name, profile.host);
    Ok(profile)
}

/// Writes `apply_edit`'s profile with `store.replace(&old.name, ...)`, then forgets the old password when its account
/// changed and no other profile still uses it. A keyring failure is logged and does not fail the edit.
pub fn save_edit(store: &ProfileStore, secrets: &dyn SecretStore, old: &Profile, form: &ValidForm) -> Result<Profile> {
    let edit = apply_edit(old, form);
    store.replace(&old.name, &edit.profile)?;
    debug!("edited profile {} ({})", edit.profile.name, edit.profile.host);
    if let Some(account) = edit.old_account {
        forget_password(store, secrets, &account)?;
    }
    Ok(edit.profile)
}

/// Removes the profile, then forgets its password unless another profile uses the same account.
pub fn remove_profile(store: &ProfileStore, secrets: &dyn SecretStore, profile: &Profile) -> Result<()> {
    store.remove(&profile.name)?;
    debug!("removed profile {} ({})", profile.name, profile.host);
    forget_password(store, secrets, &profile.keyring_account())
}

/// Deletes `account`'s password unless a saved profile still uses it. Only a store read error is returned; a keyring
/// failure is logged.
fn forget_password(store: &ProfileStore, secrets: &dyn SecretStore, account: &str) -> Result<()> {
    if store.list()?.iter().any(|p| p.keyring_account() == account) {
        return Ok(());
    }
    if let Err(e) = secrets.delete(account) {
        warn!("could not delete a saved password from the keyring");
        debug!("keyring delete for {account}: {e:#}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use anyhow::{Result, anyhow};
    use kvmd_client::hid::combo::{MacroStep, SavedMacro, SavedShortcut};
    use kvmd_client::stream::StreamMode;

    use super::*;
    use crate::profiles::{BarPosition, Profile, ProfileStore};
    use crate::secrets::{MemoryStore, SecretStore};

    fn form(name: &str, address: &str, user: &str) -> ProfileForm {
        ProfileForm {
            name: name.into(),
            address: address.into(),
            port: 443,
            user: user.into(),
            stream: StreamMode::Auto,
            swap_cmd_ctrl: false,
        }
    }

    fn valid(name: &str, host: &str, port: u16, user: &str) -> ValidForm {
        ValidForm {
            name: name.into(),
            host: host.into(),
            port,
            user: user.into(),
            stream: StreamMode::Auto,
            swap_cmd_ctrl: false,
        }
    }

    fn saved(name: &str) -> Profile {
        Profile {
            name: name.into(),
            host: "pikvm.local".into(),
            port: 443,
            user: "admin".into(),
            fingerprint: Some("ab".repeat(32)),
            uses_2fa: true,
            swap_cmd_ctrl: false,
            stream: StreamMode::Auto,
            bar_pinned: true,
            bar_position: BarPosition::Left,
            play_audio: true,
            touchpad: true,
            paste_keymap: Some("de".into()),
            shortcuts: vec![SavedShortcut { name: "Copy".into(), keys: vec!["ControlLeft".into(), "KeyC".into()] }],
            macros: vec![SavedMacro {
                name: "Hi".into(),
                steps: vec![MacroStep { code: "KeyH".into(), pressed: true, delay_ms: 10 }],
            }],
        }
    }

    const ACCOUNT: &str = "admin@pikvm.local:443";

    /// A secret store whose `delete` always fails.
    #[derive(Default)]
    struct FailingDelete(MemoryStore);

    impl SecretStore for FailingDelete {
        fn get(&self, account: &str) -> Result<Option<String>> {
            self.0.get(account)
        }
        fn set(&self, account: &str, secret: &str) -> Result<()> {
            self.0.set(account, secret)
        }
        fn delete(&self, _: &str) -> Result<()> {
            Err(anyhow!("keyring is locked"))
        }
    }

    /// A scratch store holding `profiles`, and a secret store holding "pw" for `ACCOUNT`.
    fn setup(profiles: &[Profile]) -> (tempfile::TempDir, ProfileStore, MemoryStore) {
        let d = tempfile::tempdir().unwrap();
        let store = ProfileStore::new(d.path().join("p.toml"));
        for p in profiles {
            store.upsert(p).unwrap();
        }
        let secrets = MemoryStore::default();
        secrets.set(ACCOUNT, "pw").unwrap();
        (d, store, secrets)
    }

    #[test]
    fn parse_address_accepts_pastes() {
        let ok = |s| parse_address(s).unwrap();
        assert_eq!(ok("pikvm.local"), ("pikvm.local".into(), None));
        assert_eq!(ok("  pikvm.local  "), ("pikvm.local".into(), None));
        assert_eq!(ok("https://pikvm.local/"), ("pikvm.local".into(), None));
        assert_eq!(ok("HTTP://pikvm.local//"), ("pikvm.local".into(), None));
        assert_eq!(ok("HTTPS://pikvm.local:8443/"), ("pikvm.local".into(), Some(8443)));
        assert_eq!(ok("pikvm.local:8443"), ("pikvm.local".into(), Some(8443)));
        assert_eq!(ok("fe80::1"), ("fe80::1".into(), None));
        assert_eq!(ok("[fe80::1]"), ("fe80::1".into(), None));
        assert_eq!(ok("[fe80::1]:8443"), ("fe80::1".into(), Some(8443)));
    }

    #[test]
    fn parse_address_rejects_with_reasons() {
        for s in ["", "   ", "https://", ":8443"] {
            assert_eq!(parse_address(s), Err(ADDRESS_EMPTY), "{s:?}");
        }
        assert_eq!(parse_address("pi kvm.local"), Err(ADDRESS_SPACE));
        for s in
            ["pikvm.local/kvm", "https://pikvm.local/kvm/", "pikvm.local?a=1", "pikvm.local#x", "admin@pikvm.local"]
        {
            assert_eq!(parse_address(s), Err(ADDRESS_PATH), "{s:?}");
        }
        for s in ["pikvm.local:", "pikvm.local:0", "pikvm.local:65536", "pikvm.local:http"] {
            assert_eq!(parse_address(s), Err(ADDRESS_PORT), "{s:?}");
        }
    }

    #[test]
    fn parse_address_rejects_odd_brackets() {
        for s in ["[]", "[fe80::1]x", "[fe80::1]:", "[fe80::1", "[]:8443"] {
            assert!(parse_address(s).is_err(), "{s:?}");
        }
        assert_eq!(parse_address("[fe80::1]:0"), Err(ADDRESS_PORT));
    }

    #[test]
    fn check_form_trims_and_takes_the_address_port() {
        let f = ProfileForm {
            name: "  office-pikvm ".into(),
            address: "https://pikvm.local:8443/".into(),
            port: 443,
            user: " admin ".into(),
            stream: StreamMode::WebRtc,
            swap_cmd_ctrl: true,
        };
        assert_eq!(
            check_form(&f, &[]),
            Ok(ValidForm {
                name: "office-pikvm".into(),
                host: "pikvm.local".into(),
                port: 8443,
                user: "admin".into(),
                stream: StreamMode::WebRtc,
                swap_cmd_ctrl: true
            })
        );
        let mut g = form("office-pikvm", "pikvm.local", "admin");
        g.port = 8080;
        assert_eq!(check_form(&g, &[]).unwrap().port, 8080);
    }

    #[test]
    fn check_form_reports_every_field() {
        assert_eq!(
            check_form(&form(" ", "", ""), &[]),
            Err(FormErrors { name: Some(NAME_EMPTY), address: Some(ADDRESS_EMPTY), user: Some(USER_EMPTY) })
        );
        assert_eq!(check_form(&form("x", "pikvm.local", "ad min"), &[]).unwrap_err().user, Some(USER_SPACE));
    }

    #[test]
    fn check_form_rejects_port_zero_unless_the_address_has_a_port() {
        let mut f = form("office-pikvm", "pikvm.local", "admin");
        f.port = 0;
        assert_eq!(check_form(&f, &[]).unwrap_err().address, Some(ADDRESS_PORT));
        f.address = "pikvm.local:8443".into();
        assert_eq!(check_form(&f, &[]).unwrap().port, 8443);
    }

    #[test]
    fn check_form_name_taken_is_exact() {
        let taken = vec!["office-pikvm".to_string()];
        assert_eq!(
            check_form(&form("office-pikvm", "pikvm.local", "admin"), &taken).unwrap_err().name,
            Some(NAME_TAKEN)
        );
        assert_eq!(
            check_form(&form(" office-pikvm ", "pikvm.local", "admin"), &taken).unwrap_err().name,
            Some(NAME_TAKEN)
        );
        assert!(check_form(&form("Office-PiKVM", "pikvm.local", "admin"), &taken).is_ok());
    }

    #[test]
    fn new_profile_has_cli_defaults() {
        let mut v = valid("lab-pikvm", "pikvm-2.local", 8443, "admin");
        v.stream = StreamMode::Mjpeg;
        v.swap_cmd_ctrl = true;
        let p = new_profile(&v);
        assert_eq!(
            p,
            Profile {
                name: "lab-pikvm".into(),
                host: "pikvm-2.local".into(),
                port: 8443,
                user: "admin".into(),
                fingerprint: None,
                uses_2fa: false,
                swap_cmd_ctrl: true,
                stream: StreamMode::Mjpeg,
                bar_pinned: false,
                bar_position: BarPosition::Top,
                play_audio: false,
                touchpad: false,
                paste_keymap: None,
                shortcuts: vec![],
                macros: vec![],
            }
        );
    }

    #[test]
    fn rename_keeps_every_other_field() {
        let old = saved("office-pikvm");
        let e = apply_edit(&old, &valid("lab-pikvm", "pikvm.local", 443, "admin"));
        assert_eq!(e.profile, Profile { name: "lab-pikvm".into(), ..old.clone() });
        assert_eq!(e.old_account, None);
    }

    #[test]
    fn host_or_port_change_clears_pin_and_forgets_password() {
        let old = saved("office-pikvm");
        for (host, port) in [("pikvm-2.local", 443), ("pikvm.local", 8443)] {
            let e = apply_edit(&old, &valid("office-pikvm", host, port, "admin"));
            assert_eq!(e.profile.fingerprint, None);
            assert!(!e.profile.uses_2fa);
            assert_eq!(e.old_account.as_deref(), Some(ACCOUNT));
            assert_eq!(e.profile.shortcuts, old.shortcuts);
        }
    }

    #[test]
    fn host_case_change_keeps_pin_and_password() {
        let e = apply_edit(&saved("office-pikvm"), &valid("office-pikvm", "PiKVM.local", 443, "admin"));
        assert_eq!(e.profile.host, "PiKVM.local");
        assert!(e.profile.fingerprint.is_some());
        assert!(e.profile.uses_2fa);
        assert_eq!(e.old_account, None);
    }

    #[test]
    fn user_change_keeps_pin_and_forgets_password() {
        let e = apply_edit(&saved("office-pikvm"), &valid("office-pikvm", "pikvm.local", 443, "operator"));
        assert!(e.profile.fingerprint.is_some());
        assert!(!e.profile.uses_2fa);
        assert_eq!(e.old_account.as_deref(), Some(ACCOUNT));
    }

    #[test]
    fn add_profile_saves_and_refuses_a_taken_name() {
        let (_d, store, _) = setup(&[]);
        let v = valid("lab-pikvm", "pikvm-2.local", 443, "admin");
        let added = add_profile(&store, &v).unwrap();
        assert_eq!(added, new_profile(&v));
        assert_eq!(store.get("lab-pikvm").unwrap(), Some(new_profile(&v)));
        let err = add_profile(&store, &v).unwrap_err();
        assert!(format!("{err:#}").contains(NAME_TAKEN), "{err:#}");
        assert_eq!(store.list().unwrap().len(), 1);
    }

    #[test]
    fn save_edit_rename_keeps_password() {
        let old = saved("office-pikvm");
        let (_d, store, secrets) = setup(std::slice::from_ref(&old));
        let new = save_edit(&store, &secrets, &old, &valid("lab-pikvm", "pikvm.local", 443, "admin")).unwrap();
        assert_eq!(store.list().unwrap(), vec![new]);
        assert_eq!(secrets.get(ACCOUNT).unwrap().as_deref(), Some("pw"));
    }

    #[test]
    fn save_edit_host_change_forgets_old_password() {
        let old = saved("office-pikvm");
        let (_d, store, secrets) = setup(std::slice::from_ref(&old));
        let new = save_edit(&store, &secrets, &old, &valid("office-pikvm", "pikvm-2.local", 443, "admin")).unwrap();
        assert_eq!(secrets.get(ACCOUNT).unwrap(), None);
        assert_eq!(new.fingerprint, None);
        assert_eq!(store.get("office-pikvm").unwrap(), Some(new));
    }

    #[test]
    fn save_edit_keeps_password_shared_with_another_profile() {
        let (old, other) = (saved("office-pikvm"), saved("lab-pikvm"));
        let (_d, store, secrets) = setup(&[old.clone(), other]);
        save_edit(&store, &secrets, &old, &valid("office-pikvm", "pikvm-2.local", 443, "admin")).unwrap();
        assert_eq!(secrets.get(ACCOUNT).unwrap().as_deref(), Some("pw"));
    }

    #[test]
    fn save_edit_keyring_failure_still_saves() {
        let old = saved("office-pikvm");
        let (_d, store, _) = setup(std::slice::from_ref(&old));
        let secrets = FailingDelete::default();
        let new = save_edit(&store, &secrets, &old, &valid("office-pikvm", "pikvm-2.local", 443, "admin")).unwrap();
        assert_eq!(store.get("office-pikvm").unwrap().unwrap().host, "pikvm-2.local");
        assert_eq!(new.host, "pikvm-2.local");
    }

    #[test]
    fn save_edit_store_failure_keeps_password() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("blocker"), "x").unwrap();
        let store = ProfileStore::new(d.path().join("blocker").join("p.toml"));
        let secrets = MemoryStore::default();
        secrets.set(ACCOUNT, "pw").unwrap();
        let old = saved("office-pikvm");
        let r = save_edit(&store, &secrets, &old, &valid("office-pikvm", "pikvm-2.local", 443, "admin"));
        assert!(r.is_err());
        assert_eq!(secrets.get(ACCOUNT).unwrap().as_deref(), Some("pw"));
    }

    #[test]
    fn remove_profile_deletes_entry_and_password() {
        let old = saved("office-pikvm");
        let mut keep = saved("lab-pikvm");
        keep.user = "operator".into();
        let (_d, store, secrets) = setup(&[old.clone(), keep.clone()]);
        remove_profile(&store, &secrets, &old).unwrap();
        assert_eq!(store.list().unwrap(), vec![keep]);
        assert_eq!(secrets.get(ACCOUNT).unwrap(), None);
    }

    #[test]
    fn remove_profile_keeps_shared_password() {
        let (old, other) = (saved("office-pikvm"), saved("lab-pikvm"));
        let (_d, store, secrets) = setup(&[old.clone(), other.clone()]);
        remove_profile(&store, &secrets, &old).unwrap();
        assert_eq!(store.list().unwrap(), vec![other]);
        assert_eq!(secrets.get(ACCOUNT).unwrap().as_deref(), Some("pw"));
    }

    #[test]
    fn remove_profile_keyring_failure_is_ok() {
        let old = saved("office-pikvm");
        let (_d, store, _) = setup(std::slice::from_ref(&old));
        remove_profile(&store, &FailingDelete::default(), &old).unwrap();
        assert!(store.list().unwrap().is_empty());
    }
}
