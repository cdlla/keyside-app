use std::cell::RefCell;
use std::io::Read;
use std::process::ExitCode;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use adw::prelude::*;
use gtk::gio;
use kvmd_client::auth::Password;
use kvmd_client::stream::StreamMode;
use pikvm_desktop_viewer::cli::{Command, Launch, launch_for, parse_args, unknown_profile_message};
use pikvm_desktop_viewer::profiles::{Profile, ProfileStore, migrate_legacy_config_dir};
use pikvm_desktop_viewer::runtime::start_runtime;
use pikvm_desktop_viewer::secrets::{KeyringStore, MemoryStore, SecretStore};
use pikvm_desktop_viewer::ui::chooser::{ProfilesEnv, edit_profile, present_profiles};
use pikvm_desktop_viewer::ui::icons;
use pikvm_desktop_viewer::ui::open_viewers::{OpenViewers, close_windows};
use pikvm_desktop_viewer::ui::viewer::Viewer;
use pikvm_desktop_viewer::video;

const APP_ID: &str = "io.github.cdlla.pikvm_desktop_viewer";

/// What the app's first `activate` shows.
enum Start {
    Viewer {
        profile: Profile,
        password_stdin: bool,
        stream_override: Option<StreamMode>,
    },
    /// The PiKVMs window.
    Profiles,
}

/// What an `activate` does.
#[derive(Debug, PartialEq, Eq)]
enum Activation {
    /// The first activation: show what the command line asked for.
    Start,
    /// A later one (a Dock click on macOS) while a window is open: bring it forward.
    PresentWindow,
    /// A later one with no window open: the PiKVMs window.
    Profiles,
}

/// What an activation does. Only the first runs `Start`: by a later one the start-up profile may have been edited or
/// removed in the PiKVMs window, and the `--password-stdin` password must not be used again.
fn on_activate(first: bool, has_window: bool) -> Activation {
    match (first, has_window) {
        (true, _) => Activation::Start,
        (false, true) => Activation::PresentWindow,
        (false, false) => Activation::Profiles,
    }
}

/// What a start with no arguments shows, from the saved profiles. A file that can't be read shows the PiKVMs window,
/// which shows the error, rather than an exit nobody sees when the app starts from the Dock.
fn choose_start(listed: anyhow::Result<Vec<Profile>>) -> Start {
    match listed {
        Ok(profiles) => match launch_for(profiles) {
            Launch::Open(p) => Start::Viewer { profile: p, password_stdin: false, stream_override: None },
            Launch::Choose(_) | Launch::NoProfiles => Start::Profiles,
        },
        Err(e) => {
            tracing::warn!("{e:#}");
            Start::Profiles
        }
    }
}

fn main() -> ExitCode {
    // SAFETY: the first statement of main; no other thread exists yet.
    #[cfg(target_os = "macos")]
    let bundle = unsafe { pikvm_desktop_viewer::macos_bundle::apply_at_start() };

    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .init();
    #[cfg(target_os = "macos")]
    match bundle {
        Ok(Some(c)) => tracing::info!("running from {}", c.display()),
        Ok(None) => {}
        Err(e) => tracing::warn!("setting the bundle environment: {e:#}"),
    }

    let args: Vec<String> = std::env::args().collect();
    let argv0 = args.first().cloned().unwrap_or_else(|| "pikvm-desktop-viewer".into());
    let command = match parse_args(args) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(2);
        }
    };
    // Profiles saved before the rename from pikvm-viewer live in the old config directory; copy them over once.
    migrate_legacy_config_dir();
    let store_path = ProfileStore::default_path();
    let store = ProfileStore::new(store_path.clone());
    let start = match command {
        Command::List => match store.list() {
            Ok(profiles) => {
                for p in profiles {
                    let pinned = if p.fingerprint.is_some() { "pinned" } else { "not pinned" };
                    println!("{}  {}@{}:{}  {}", p.name, p.user, p.host, p.port, pinned);
                }
                return ExitCode::SUCCESS;
            }
            Err(e) => {
                eprintln!("{e:#}");
                return ExitCode::FAILURE;
            }
        },
        Command::Add { profile, password_stdin } => {
            if let Err(e) = store.upsert(&profile) {
                eprintln!("{e:#}");
                return ExitCode::FAILURE;
            }
            Start::Viewer { profile, password_stdin, stream_override: None }
        }
        Command::Open { name, password_stdin, stream } => match store.get(&name) {
            Ok(Some(p)) => Start::Viewer { profile: p, password_stdin, stream_override: stream },
            Ok(None) => {
                let known = store.list().unwrap_or_default();
                eprintln!("{}", unknown_profile_message(&name, &known));
                return ExitCode::from(2);
            }
            Err(e) => {
                eprintln!("{e:#}");
                return ExitCode::FAILURE;
            }
        },
        Command::Choose => choose_start(store.list()),
    };

    if let Err(e) = video::init() {
        eprintln!("{e:#}");
        return ExitCode::FAILURE;
    }
    let secrets: Arc<dyn SecretStore> = match KeyringStore::new() {
        Ok(k) => Arc::new(k),
        Err(e) => {
            tracing::warn!("{e:#}; passwords will not be remembered");
            Arc::new(MemoryStore::default())
        }
    };
    let wants_stdin = matches!(start, Start::Viewer { password_stdin: true, .. });
    let stdin_password = if wants_stdin { read_stdin_password().map(Password::new) } else { None };

    let rt = start_runtime();
    icons::register();
    let app = adw::Application::builder().application_id(APP_ID).flags(gio::ApplicationFlags::NON_UNIQUE).build();
    // Built once: every activation (a Dock click on macOS) shares the open viewers and the PiKVMs window.
    let viewers = OpenViewers::default();
    let opener = Rc::new(ViewerOpener {
        store_path: store_path.clone(),
        secrets: secrets.clone(),
        handle: rt.handle().clone(),
        viewers: viewers.clone(),
    });
    let env = {
        let (opener, app) = (opener.clone(), app.downgrade());
        ProfilesEnv::new(store_path, secrets, viewers, move |p| {
            if let Some(app) = app.upgrade() {
                opener.open_viewer(&app, p, None, None);
            }
        })
    };
    // Quit closes every window, which runs each one's own close handling (a viewer's shutdown).
    let quit = gio::SimpleAction::new("quit", None);
    {
        let app = app.downgrade();
        quit.connect_activate(move |_, _| {
            let Some(app) = app.upgrade() else { return };
            let windows = app.windows();
            if windows.is_empty() {
                app.quit();
            }
            close_windows(&windows);
        });
    }
    app.add_action(&quit);
    // System → PiKVMs…, and on macOS the app menu's Preferences, which GTK binds to `app.preferences`.
    let names: &[&str] = if cfg!(target_os = "macos") { &["profiles", "preferences"] } else { &["profiles"] };
    for name in names {
        let action = gio::SimpleAction::new(name, None);
        let (weak, env) = (app.downgrade(), env.clone());
        action.connect_activate(move |_, _| {
            if let Some(app) = weak.upgrade() {
                present_profiles(&app, &env);
            }
        });
        app.add_action(&action);
    }
    // A viewer's System → Edit PiKVM…, for the profile named by the target.
    let edit = gio::SimpleAction::new("edit-profile", Some(gtk::glib::VariantTy::STRING));
    {
        let (weak, env) = (app.downgrade(), env.clone());
        edit.connect_activate(move |_, target| {
            let Some(name) = target.and_then(|t| t.get::<String>()) else { return };
            let (weak, env) = (weak.clone(), env.clone());
            // Once the menu is done: this closes the window the menu belongs to.
            gtk::glib::idle_add_local_once(move || {
                if let Some(app) = weak.upgrade() {
                    edit_profile(&app, &env, &name);
                }
            });
        });
    }
    app.add_action(&edit);
    // GTK's macOS backend binds Cmd+Q to `app.quit` and Cmd+, to `app.preferences` at startup, which would steal the
    // keys from the remote. The menu items stay.
    app.connect_startup(|app| {
        app.set_accels_for_action("app.quit", &[]);
        #[cfg(target_os = "macos")]
        app.set_accels_for_action("app.preferences", &[]);
        if let Some(display) = gtk::gdk::Display::default() {
            icons::install(&display);
        }
        gtk::Window::set_default_icon_name(APP_ID);
    });

    // Taken by the first activation.
    let start = RefCell::new(Some((start, stdin_password)));
    app.connect_activate(move |app| {
        let windows = app.windows();
        // Its own statement: a borrow in the `match` head would last through the arms, and `take` would panic.
        let first = start.borrow().is_some();
        match on_activate(first, !windows.is_empty()) {
            Activation::Start => match start.take() {
                Some((Start::Viewer { profile, stream_override, .. }, stdin_password)) => {
                    opener.open_viewer(app, profile, stream_override, stdin_password);
                }
                Some((Start::Profiles, _)) => present_profiles(app, &env),
                None => {}
            },
            Activation::PresentWindow => {
                if let Some(w) = app.active_window().or_else(|| windows.into_iter().next()) {
                    w.present();
                }
            }
            Activation::Profiles => present_profiles(app, &env),
        }
    });
    let code = app.run_with_args(&[argv0]);
    rt.shutdown_timeout(Duration::from_secs(2));
    ExitCode::from(code.get())
}

/// What building a `Viewer` needs besides the profile.
struct ViewerOpener {
    store_path: std::path::PathBuf,
    secrets: Arc<dyn SecretStore>,
    handle: tokio::runtime::Handle,
    /// Holds each viewer until its window closes.
    viewers: OpenViewers,
}

impl ViewerOpener {
    fn open_viewer(
        &self,
        app: &adw::Application,
        profile: Profile,
        stream_override: Option<StreamMode>,
        stdin_password: Option<Password>,
    ) {
        // One viewer per profile: an activation that asks again brings the open one forward.
        if self.viewers.present(&profile.name) {
            return;
        }
        let name = profile.name.clone();
        let viewer = Viewer::new(
            app,
            profile,
            stream_override,
            ProfileStore::new(self.store_path.clone()),
            self.secrets.clone(),
            self.handle.clone(),
        );
        self.viewers.add(&name, viewer.window().window(), viewer.clone());
        gtk::glib::spawn_future_local(async move { viewer.start(stdin_password).await });
    }
}

fn read_stdin_password() -> Option<String> {
    let mut text = String::new();
    std::io::stdin().read_to_string(&mut text).ok()?;
    let text = text.trim_end_matches(['\r', '\n']).to_owned();
    (!text.is_empty()).then_some(text)
}

#[cfg(test)]
mod tests {
    use pikvm_desktop_viewer::profile_edit::{ValidForm, new_profile};

    use super::*;

    #[test]
    fn only_the_first_activation_runs_the_start() {
        assert_eq!(on_activate(true, false), Activation::Start);
        assert_eq!(on_activate(true, true), Activation::Start);
        // Later: never the start-up profile again, so no stale copy and no second use of the stdin password.
        assert_eq!(on_activate(false, true), Activation::PresentWindow);
        assert_eq!(on_activate(false, false), Activation::Profiles);
    }

    #[test]
    fn start_up_shows_the_pikvms_window_when_the_profiles_cant_be_read() {
        let dir = tempfile::tempdir().expect("scratch directory");
        let store = ProfileStore::new(dir.path().join("profiles.toml"));
        // None saved, or several: the PiKVMs window. One: its viewer.
        assert!(matches!(choose_start(store.list()), Start::Profiles));
        let form = ValidForm {
            name: "office-pikvm".into(),
            host: "pikvm.local".into(),
            port: 443,
            user: "admin".into(),
            swap_cmd_ctrl: false,
            stream: StreamMode::default(),
        };
        store.upsert(&new_profile(&form)).expect("scratch store");
        assert!(matches!(choose_start(store.list()), Start::Viewer { profile, .. } if profile.name == "office-pikvm"));
        // An unreadable file: the PiKVMs window, which shows the error, instead of an exit.
        std::fs::write(dir.path().join("profiles.toml"), "R&D <lab> = [").expect("scratch store");
        assert!(store.list().is_err());
        assert!(matches!(choose_start(store.list()), Start::Profiles));
    }
}
