//! Spike player: `spike_play <clip.h264> [--fps 30]`. Loops a raw Annex B clip into the video pipeline.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use adw::prelude::*;
use fake_kvmd::annexb::split_access_units;
use pikvm_desktop_viewer::video::{SinkMode, VideoPipeline, init};

fn main() -> anyhow::Result<gtk::glib::ExitCode> {
    let mut args = std::env::args().skip(1);
    let clip = args.next().ok_or_else(|| anyhow::anyhow!("usage: spike_play <clip.h264> [--fps 30]"))?;
    let mut fps = 30.0_f64;
    while let Some(a) = args.next() {
        if a == "--fps" {
            fps = args.next().and_then(|v| v.parse().ok()).ok_or_else(|| anyhow::anyhow!("bad --fps"))?;
        }
    }
    let units = split_access_units(&std::fs::read(&clip)?);
    anyhow::ensure!(!units.is_empty(), "no access units in {clip}");

    init()?;
    let app = adw::Application::builder().application_id("example.pikvm-desktop-viewer.spike").build();
    app.connect_activate(move |app| {
        let decoder = pikvm_desktop_viewer::env::var("DECODER");
        let (pipeline, paintable) = VideoPipeline::new_gtk(decoder.as_deref(), SinkMode::from_env()).unwrap();
        let sink = match pipeline.sink_mode() {
            Some(SinkMode::Gl) => "gl",
            _ => "cpu",
        };
        println!("decoder={} sink={sink} pid={}", pipeline.decoder_name(), std::process::id());
        pipeline.play().unwrap();

        let picture = gtk::Picture::builder().paintable(&paintable).content_fit(gtk::ContentFit::Contain).build();
        picture.add_css_class("spike-video");
        let provider = gtk::CssProvider::new();
        provider.load_from_string(".spike-video { background: black; }");
        gtk::style_context_add_provider_for_display(
            &gtk::gdk::Display::default().unwrap(),
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
        let window = adw::ApplicationWindow::builder()
            .application(app)
            .default_width(1280)
            .default_height(800)
            .content(&picture)
            .build();
        window.present();

        let frames = Arc::new(AtomicU64::new(0));
        let pusher = pipeline.frame_pusher();
        let counter = frames.clone();
        let units = units.clone();
        std::thread::spawn(move || {
            let period = Duration::from_secs_f64(1.0 / fps);
            loop {
                for au in &units {
                    pusher.push(au.key, au.data.clone());
                    counter.fetch_add(1, Ordering::Relaxed);
                    std::thread::sleep(period);
                }
            }
        });
        gtk::glib::timeout_add_seconds_local(5, move || {
            println!("frames={}", frames.load(Ordering::Relaxed));
            gtk::glib::ControlFlow::Continue
        });
        // Keep the pipeline alive for the lifetime of the window.
        let pipeline = std::cell::RefCell::new(Some(pipeline));
        window.connect_close_request(move |_| {
            if let Some(p) = pipeline.borrow_mut().take() {
                p.stop();
            }
            gtk::glib::Propagation::Proceed
        });
    });
    Ok(app.run_with_args::<&str>(&[]))
}
