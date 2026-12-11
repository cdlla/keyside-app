//! Renders the README and AppStream screenshots (`docs/screenshots/*.png`) from the app's own widgets.
//!
//! ```sh
//! cargo run -p keyside --example screenshots                       # fake kvmd showing the mock desktop
//! cargo run -p keyside --example screenshots -- --profile <name>   # a saved profile (a real PiKVM)
//! ```
//!
//! It opens a real viewer window, waits for the stream to go live, then turns the window (and an open popover, drawn
//! where it sits) into a texture with GTK's own renderer and saves it as PNG. It never grabs the screen, never sends
//! input to the device (every event controller in the window is switched off), never prompts for a password and
//! never touches the clipboard or audio devices. Last, it renders the PiKVMs window over an empty scratch store, then
//! with the Add PiKVM dialog filled in (never submitted).
//!
//! By default the device is an in-process fake kvmd on a free local port that serves `--image` (the mock desktop in
//! `docs/screenshots/source/`) as a static MJPEG screen. With `--profile`, it connects to that saved profile the way
//! the viewer does: the TLS pin from the profile, the password from the OS keyring. The profile is copied to a
//! scratch store, so nothing is written back, and the host, user and password are never printed.

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use adw::prelude::*;
use clap::Parser;
use fake_kvmd::{FakeKvmd, FakeOptions};
use gtk::{gdk, gio, glib, graphene};
use keyside::profiles::{Profile, ProfileStore, migrate_legacy_config_dir};
use keyside::runtime::start_runtime;
use keyside::secrets::{KeyringStore, MemoryStore, SecretStore};
use keyside::ui::chooser::{ProfilesEnv, ProfilesWindow};
use keyside::ui::icons;
use keyside::ui::open_viewers::OpenViewers;
use keyside::ui::viewer::Viewer;
use keyside::video;
use kvmd_client::auth::Password;
use kvmd_client::stream::StreamMode;

/// The window's size in logical pixels: a 16:9 picture 1280 wide, plus the header and the command bar.
const WIDTH: i32 = 1280;
const HEIGHT: i32 = 800;
/// How long the stream may take to go live.
const LIVE_TIMEOUT: Duration = Duration::from_secs(30);
/// Frames to wait for once live, so the picture is a settled one.
const FRAMES: u32 = 5;
/// The PiKVMs window's size in logical pixels: wide enough for the Add dialog to float over it.
const PIKVMS_WIDTH: i32 = 640;
const PIKVMS_HEIGHT: i32 = 560;

#[derive(Parser)]
#[command(about = "Render the keyside screenshots from the app's own widgets")]
struct Args {
    /// Where to write the PNGs.
    #[arg(long, default_value = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/screenshots"))]
    out: PathBuf,
    /// The fake's screen: a JPEG served as a static MJPEG stream. Ignored with `--profile`.
    #[arg(long, default_value = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/screenshots/source/desktop.jpg"))]
    image: PathBuf,
    /// Connect to this saved profile instead of the fake (password from the OS keyring, never prompted).
    #[arg(long)]
    profile: Option<String>,
    /// Output scale: 2 renders HiDPI images (2560×1600 for the window).
    #[arg(long, default_value_t = 2.0)]
    scale: f64,
}

/// What the viewer connects to.
struct Target {
    profile: Profile,
    password: Password,
    /// Keeps the fake running; `None` for a saved profile.
    _fake: Option<FakeKvmd>,
}

fn main() -> ExitCode {
    let args = Args::parse();
    // The owner's profiles, read before the config directory is pointed at the scratch one.
    migrate_legacy_config_dir();
    let saved_profiles = ProfileStore::default_path();
    let scratch = match tempfile::tempdir() {
        Ok(d) => d,
        Err(e) => return fail(&format!("cannot make a scratch directory: {e}")),
    };
    // The viewer keeps its own settings beside the profiles: keep them in the scratch directory too.
    // SAFETY: no other thread is running yet.
    unsafe { std::env::set_var("KEYSIDE_CONFIG_DIR", scratch.path()) };
    if let Err(e) = video::init() {
        return fail(&format!("{e:#}"));
    }
    let rt = start_runtime();
    let target = match &args.profile {
        Some(name) => saved_profile(&saved_profiles, name),
        None => rt.block_on(fake_target(&args.image)),
    };
    let target = match target {
        Ok(t) => t,
        Err(e) => return fail(&e),
    };
    let store_path = scratch.path().join("profiles.toml");
    // The PiKVMs window's shots start from no saved PiKVMs.
    let empty_store = scratch.path().join("empty/profiles.toml");
    if let Err(e) = ProfileStore::new(store_path.clone()).upsert(&target.profile) {
        return fail(&format!("cannot write the scratch profile: {e:#}"));
    }
    if let Err(e) = std::fs::create_dir_all(&args.out) {
        return fail(&format!("cannot create {}: {e}", args.out.display()));
    }

    icons::register();
    let app = adw::Application::builder()
        .application_id("io.github.cdlla.keyside.Screenshots")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.connect_startup(|_| {
        if let Some(display) = gdk::Display::default() {
            icons::install(&display);
        }
    });
    let ok = Rc::new(Cell::new(false));
    let handle = rt.handle().clone();
    let (out, scale, ok2) = (args.out.clone(), args.scale, ok.clone());
    let profile = target.profile.clone();
    let password = target.password.clone();
    app.connect_activate(move |app| {
        adw::StyleManager::default().set_color_scheme(adw::ColorScheme::ForceLight);
        // The viewer only reads the store; a memory store keeps the keyring untouched.
        let secrets: Arc<dyn SecretStore> = Arc::new(MemoryStore::default());
        let viewer =
            Viewer::new(app, profile.clone(), None, ProfileStore::new(store_path.clone()), secrets, handle.clone());
        let window = viewer.window().window().clone();
        window.set_default_size(WIDTH, HEIGHT);
        // No input reaches the device: switch off every controller now and whenever new widgets appear.
        mute_input(window.upcast_ref());
        let weak = window.downgrade();
        glib::timeout_add_local(Duration::from_millis(50), move || match weak.upgrade() {
            Some(w) => {
                mute_input(w.upcast_ref());
                glib::ControlFlow::Continue
            }
            None => glib::ControlFlow::Break,
        });
        let start = viewer.clone();
        let password = password.clone();
        glib::spawn_future_local(async move { start.start(Some(password)).await });
        let (out, ok, app, empty_store) = (out.clone(), ok2.clone(), app.clone(), empty_store.clone());
        glib::spawn_future_local(async move {
            let shot = match shoot(&viewer, &out, scale).await {
                Ok(()) => shoot_pikvms(&app, &empty_store, &out, scale).await,
                Err(e) => Err(e),
            };
            match shot {
                Ok(()) => ok.set(true),
                Err(e) => eprintln!("screenshots: {e}"),
            }
            let window = viewer.window().window().clone();
            let app = window.application();
            window.close();
            if let Some(app) = app {
                app.quit();
            }
        });
    });
    app.run_with_args(&["screenshots"]);
    drop(target._fake);
    rt.shutdown_timeout(Duration::from_secs(2));
    if ok.get() { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

fn fail(msg: &str) -> ExitCode {
    eprintln!("screenshots: {msg}");
    ExitCode::FAILURE
}

/// The fake kvmd showing `image`, with made-up drive images, and a profile for it.
async fn fake_target(image: &Path) -> Result<Target, String> {
    let opts = FakeOptions { mjpeg_image: Some(image.to_owned()), fps: 10, ..FakeOptions::default() };
    let fake = FakeKvmd::start(opts).await.map_err(|e| format!("fake kvmd: {e:#}"))?;
    fake.set_msd_images(&[
        ("rescue-live-2026.iso", 1_181_116_416),
        ("tools-usb.img", 268_435_456),
        ("installer-netboot.iso", 73_400_320),
    ]);
    fake.set_atx_leds(true, false);
    let profile = Profile {
        name: "office-pikvm".into(),
        host: "127.0.0.1".into(),
        port: fake.addr().port(),
        user: "admin".into(),
        fingerprint: Some(fake.fingerprint_colon_hex()),
        uses_2fa: false,
        swap_cmd_ctrl: false,
        stream: StreamMode::Mjpeg,
        bar_pinned: false,
        bar_position: Default::default(),
        play_audio: false,
        touchpad: false,
        paste_keymap: None,
        shortcuts: Vec::new(),
        macros: Vec::new(),
    };
    Ok(Target { profile, password: Password::new("admin".into()), _fake: Some(fake) })
}

/// The saved profile `name`, with its password from the OS keyring. Never prompts; messages name no host or user.
fn saved_profile(profiles: &Path, name: &str) -> Result<Target, String> {
    let store = ProfileStore::new(profiles.to_owned());
    let mut profile = match store.get(name) {
        Ok(Some(p)) => p,
        Ok(None) => return Err(format!("no saved profile named {name:?}")),
        Err(e) => return Err(format!("cannot read the saved profiles: {e:#}")),
    };
    if profile.pin().is_none() {
        return Err(format!("profile {name:?} has no valid pinned certificate; open it in the viewer once first"));
    }
    if profile.uses_2fa {
        return Err(format!("profile {name:?} uses two-factor codes, which this tool can't enter"));
    }
    let keyring = KeyringStore::new().map_err(|e| format!("the OS keyring is unavailable: {e:#}"))?;
    let password = match keyring.get(&profile.keyring_account()) {
        Ok(Some(p)) => Password::new(p),
        Ok(None) => {
            return Err(format!(
                "no password for profile {name:?} in the OS keyring; connect once in the viewer with \"Remember\" on"
            ));
        }
        Err(e) => return Err(format!("the OS keyring could not be read: {e:#}")),
    };
    // Never open audio devices.
    profile.play_audio = false;
    Ok(Target { profile, password, _fake: None })
}

/// Switches off every event controller of `w` and its descendants (popovers included), so nothing the pointer or
/// keyboard does over the window reaches the device.
fn mute_input(w: &gtk::Widget) {
    let controllers = w.observe_controllers();
    for i in 0..controllers.n_items() {
        if let Some(c) = controllers.item(i).and_downcast::<gtk::EventController>()
            && c.propagation_phase() != gtk::PropagationPhase::None
        {
            c.set_propagation_phase(gtk::PropagationPhase::None);
        }
    }
    let mut child = w.first_child();
    while let Some(c) = child {
        mute_input(&c);
        child = c.next_sibling();
    }
}

/// The first descendant of `w` (or `w`) that satisfies `pred`.
fn find(w: &gtk::Widget, pred: &impl Fn(&gtk::Widget) -> bool) -> Option<gtk::Widget> {
    if pred(w) {
        return Some(w.clone());
    }
    let mut child = w.first_child();
    while let Some(c) = child {
        if let Some(found) = find(&c, pred) {
            return Some(found);
        }
        child = c.next_sibling();
    }
    None
}

async fn sleep(ms: u64) {
    glib::timeout_future(Duration::from_millis(ms)).await;
}

/// Waits for the live dot and `FRAMES` new frames, then renders every shot into `out`.
async fn shoot(viewer: &Rc<Viewer>, out: &Path, scale: f64) -> Result<(), String> {
    let window: gtk::Window = viewer.window().window().clone().upcast();
    let frames = Rc::new(Cell::new(0u32));
    if let Some(paintable) = viewer.window().picture().paintable() {
        let frames = frames.clone();
        paintable.connect_invalidate_contents(move |_| frames.set(frames.get() + 1));
    }
    let started = Instant::now();
    let live = |w: &gtk::Widget| w.has_css_class("dot") && w.has_css_class("live");
    while find(window.upcast_ref(), &live).is_none() {
        if started.elapsed() > LIVE_TIMEOUT {
            return Err(format!("the stream did not go live within {} s", LIVE_TIMEOUT.as_secs()));
        }
        sleep(100).await;
    }
    let seen = frames.get();
    while frames.get() < seen + FRAMES {
        if started.elapsed() > LIVE_TIMEOUT {
            return Err("live, but no frames arrived".into());
        }
        sleep(50).await;
    }
    // Let the bar's reveal and the layout settle.
    sleep(1000).await;

    let style = adw::StyleManager::default();
    save(&capture(&window, None, scale).await?, &out.join("viewer.png"))?;
    style.set_color_scheme(adw::ColorScheme::ForceDark);
    sleep(700).await;
    save(&capture(&window, None, scale).await?, &out.join("viewer-dark.png"))?;
    style.set_color_scheme(adw::ColorScheme::ForceLight);
    sleep(700).await;

    let keys = find(window.upcast_ref(), &|w| {
        w.downcast_ref::<gtk::MenuButton>().is_some_and(|b| b.label().as_deref() == Some("Keys"))
    })
    .and_downcast::<gtk::MenuButton>()
    .ok_or("the bar has no Keys menu")?;
    keys.popup();
    sleep(700).await;
    let popover = keys.popover().ok_or("the Keys menu has no popover")?;
    save(&capture(&window, Some(&popover), scale).await?, &out.join("command-bar.png"))?;
    keys.popdown();
    sleep(500).await;

    let keyboard = "win.keyboard";
    window.activate_action(keyboard, None).map_err(|e| format!("showing the on-screen keyboard: {e}"))?;
    sleep(700).await;
    save(&capture(&window, None, scale).await?, &out.join("onscreen-keyboard.png"))?;
    window.activate_action(keyboard, None).map_err(|e| format!("hiding the on-screen keyboard: {e}"))?;
    sleep(500).await;

    window.activate_action("win.mass-storage", None).map_err(|e| format!("opening Mass storage: {e}"))?;
    sleep(1000).await;
    save(&capture(&window, None, scale).await?, &out.join("device-controls.png"))?;
    Ok(())
}

/// Renders the PiKVMs window over `empty_store` (no saved PiKVMs), then with the Add PiKVM dialog filled in. Nothing
/// is saved: the dialog is never submitted, and the keyring is an in-memory one.
async fn shoot_pikvms(app: &adw::Application, empty_store: &Path, out: &Path, scale: f64) -> Result<(), String> {
    let secrets: Arc<dyn SecretStore> = Arc::new(MemoryStore::default());
    let env = ProfilesEnv::new(empty_store.to_owned(), secrets, OpenViewers::default(), |_| {});
    let pikvms = ProfilesWindow::new(env);
    let window: gtk::Window = pikvms.window().clone().upcast();
    window.set_application(Some(app));
    window.set_default_size(PIKVMS_WIDTH, PIKVMS_HEIGHT);
    window.present();
    mute_input(window.upcast_ref());
    sleep(1000).await;
    save(&capture(&window, None, scale).await?, &out.join("pikvms-empty.png"))?;

    let add = pikvms.add_dialog();
    add.name.set_text("office-pikvm");
    add.address.set_text("pikvm.local");
    add.present(&window);
    mute_input(window.upcast_ref());
    sleep(1000).await;
    // Focus selects the name; show it as typed, with the cursor after it.
    add.name.set_position(-1);
    sleep(300).await;
    save(&capture(&window, None, scale).await?, &out.join("pikvms-add.png"))?;
    add.dialog().force_close();
    window.close();
    Ok(())
}

/// `render`, retried for a few seconds while GTK has nothing to draw yet (a frame in progress).
///
/// The window is drawn as focused even when another app has the focus: its backdrop state (dimmed header and bar) is
/// cleared, and the style transition given time to finish.
async fn capture(window: &gtk::Window, popover: Option<&gtk::Popover>, scale: f64) -> Result<gdk::Texture, String> {
    if window.state_flags().contains(gtk::StateFlags::BACKDROP) {
        window.unset_state_flags(gtk::StateFlags::BACKDROP);
        sleep(600).await;
    }
    let mut tries = 0;
    loop {
        match render(window, popover, scale) {
            Ok(t) => return Ok(t),
            Err(e) if tries >= 30 => return Err(e),
            Err(_) => tries += 1,
        }
        sleep(100).await;
    }
}

/// The window, and `popover` drawn where it sits over it, as a texture `scale` times the logical size. Popovers are
/// separate surfaces, so they are composited here from their own widgets at their surfaces' offsets.
fn render(window: &gtk::Window, popover: Option<&gtk::Popover>, scale: f64) -> Result<gdk::Texture, String> {
    let (w, h) = (window.width() as f64, window.height() as f64);
    let snapshot = gtk::Snapshot::new();
    snapshot.scale(scale as f32, scale as f32);
    gtk::WidgetPaintable::new(Some(window)).snapshot(&snapshot, w, h);
    if let Some(p) = popover {
        let (x, y) = popover_origin(window, p).ok_or("the popover is not shown")?;
        snapshot.save();
        snapshot.translate(&graphene::Point::new(x as f32, y as f32));
        gtk::WidgetPaintable::new(Some(p)).snapshot(&snapshot, p.width() as f64, p.height() as f64);
        snapshot.restore();
    }
    let node = snapshot.to_node().ok_or("nothing was drawn")?;
    let renderer = window.renderer().ok_or("the window has no renderer")?;
    let viewport = graphene::Rect::new(0.0, 0.0, (w * scale) as f32, (h * scale) as f32);
    Ok(renderer.render_texture(&node, Some(&viewport)))
}

/// Where `popover`'s widget sits in `window`'s coordinates: its surface's offset from the window's surface, minus
/// each native's offset inside its surface (the shadow margins).
fn popover_origin(window: &gtk::Window, popover: &gtk::Popover) -> Option<(f64, f64)> {
    let popup = popover.surface()?.downcast::<gdk::Popup>().ok()?;
    let (px, py) = popover.surface_transform();
    let (wx, wy) = window.surface_transform();
    Some((popup.position_x() as f64 + px - wx, popup.position_y() as f64 + py - wy))
}

fn save(texture: &gdk::Texture, path: &Path) -> Result<(), String> {
    texture.save_to_png(path).map_err(|e| format!("saving {}: {e}", path.display()))?;
    println!("{} {}x{}", path.display(), texture.width(), texture.height());
    Ok(())
}
