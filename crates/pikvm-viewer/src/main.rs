use std::cell::RefCell;
use std::io::Read;
use std::process::ExitCode;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use adw::prelude::*;
use gtk::gio;
use kvmd_client::auth::Password;
use pikvm_viewer::cli::{Command, parse_args, unknown_profile_message};
use pikvm_viewer::profiles::ProfileStore;
use pikvm_viewer::runtime::start_runtime;
use pikvm_viewer::secrets::{KeyringStore, MemoryStore, SecretStore};
use pikvm_viewer::ui::icons;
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
    let (profile, password_stdin, stream_override) = match command {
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
            (profile, password_stdin, None)
        }
        Command::Open { name, password_stdin, stream } => match store.get(&name) {
            Ok(Some(p)) => (p, password_stdin, stream),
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
            tracing::warn!("{e:#}; passwords will not be remembered");
            Arc::new(MemoryStore::default())
        }
    };
    let stdin_password = if password_stdin { read_stdin_password().map(Password::new) } else { None };

    let rt = start_runtime();
    icons::register();
    let app = adw::Application::builder().application_id(APP_ID).flags(gio::ApplicationFlags::NON_UNIQUE).build();
    let holder: Rc<RefCell<Option<Rc<Viewer>>>> = Rc::default();
    // Quit closes the window, which runs the same shutdown as the window's close button.
    let quit = gio::SimpleAction::new("quit", None);
    {
        let app = app.clone();
        let holder = holder.clone();
        quit.connect_activate(move |_, _| match holder.borrow().as_ref() {
            Some(v) => v.window().window().close(),
            None => app.quit(),
        });
    }
    app.add_action(&quit);
    // GTK's macOS backend binds Cmd+Q to `app.quit` at startup, which would steal the key from the remote.
    // The System menu's Quit item stays.
    app.connect_startup(|app| {
        app.set_accels_for_action("app.quit", &[]);
        if let Some(display) = gtk::gdk::Display::default() {
            icons::install(&display);
        }
        gtk::Window::set_default_icon_name(APP_ID);
    });

    let handle = rt.handle().clone();
    app.connect_activate(move |app| {
        let viewer = Viewer::new(
            app,
            profile.clone(),
            stream_override,
            ProfileStore::new(store_path.clone()),
            secrets.clone(),
            handle.clone(),
        );
        *holder.borrow_mut() = Some(viewer.clone());
        let stdin = stdin_password.clone();
        gtk::glib::spawn_future_local(async move { viewer.start(stdin).await });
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
