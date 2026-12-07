use std::cell::RefCell;
use std::io::Read;
use std::process::ExitCode;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use adw::prelude::*;
use gtk::gio;
use kvmd_client::auth::{Credentials, Password};
use pikvm_viewer::cli::{Command, parse_args, unknown_profile_message};
use pikvm_viewer::profiles::{Profile, ProfileStore};
use pikvm_viewer::runtime::start_runtime;
use pikvm_viewer::secrets::{KeyringStore, SecretStore};
use pikvm_viewer::ui::viewer::Viewer;
use pikvm_viewer::video;

const APP_ID: &str = "io.github.pikvm_viewer.PikvmViewer";

fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .init();

    let args: Vec<String> = std::env::args().collect();
    let argv0 = args.first().cloned().unwrap_or_else(|| "pikvm-viewer".into());
    let command = match parse_args(args) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(2);
        }
    };
    let store_path = ProfileStore::default_path();
    let store = ProfileStore::new(store_path.clone());
    let (profile, password_stdin) = match command {
        Command::List => {
            match store.list() {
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
            }
        }
        Command::Add { profile, password_stdin } => {
            if let Err(e) = store.upsert(&profile) {
                eprintln!("{e:#}");
                return ExitCode::FAILURE;
            }
            (profile, password_stdin)
        }
        Command::Open { name, password_stdin } => match store.get(&name) {
            Ok(Some(p)) => (p, password_stdin),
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
    };

    if let Err(e) = video::init() {
        eprintln!("{e:#}");
        return ExitCode::FAILURE;
    }
    let secrets: Arc<dyn SecretStore> = match KeyringStore::new() {
        Ok(k) => Arc::new(k),
        Err(e) => {
            eprintln!("{e:#}");
            return ExitCode::FAILURE;
        }
    };
    let stdin_password = if password_stdin { read_stdin_password() } else { None };

    let rt = start_runtime();
    let app = adw::Application::builder().application_id(APP_ID).flags(gio::ApplicationFlags::NON_UNIQUE).build();
    let quit = gio::SimpleAction::new("quit", None);
    {
        let app = app.clone();
        quit.connect_activate(move |_, _| app.quit());
    }
    app.add_action(&quit);

    let holder: Rc<RefCell<Option<Rc<Viewer>>>> = Rc::default();
    let handle = rt.handle().clone();
    app.connect_activate(move |app| {
        let viewer = Viewer::new(app, profile.clone(), ProfileStore::new(store_path.clone()), secrets.clone(), handle.clone());
        connect_with_password(&viewer, &profile, &*secrets, stdin_password.clone());
        *holder.borrow_mut() = Some(viewer);
    });
    let code = app.run_with_args(&[argv0]);
    rt.shutdown_timeout(Duration::from_secs(2));
    ExitCode::from(code.get())
}

fn read_stdin_password() -> Option<String> {
    let mut text = String::new();
    std::io::stdin().read_to_string(&mut text).ok()?;
    let text = text.trim_end_matches(['\r', '\n']).to_owned();
    (!text.is_empty()).then_some(text)
}

fn connect_with_password(viewer: &Rc<Viewer>, profile: &Profile, secrets: &dyn SecretStore, stdin: Option<String>) {
    let password = stdin.or_else(|| secrets.get(&profile.keyring_account()).ok().flatten());
    match password {
        Some(p) => viewer.connect(Credentials { user: profile.user.clone(), password: Password::new(p), totp: None }),
        None => viewer.show_status(Some("No saved password for this profile.")),
    }
}
