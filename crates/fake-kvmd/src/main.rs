//! Standalone fake kvmd for manual testing.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use clap::Parser;
use fake_kvmd::{FakeAuth, FakeKvmd, FakeOptions, JanusOptions, describe_input, testdata};

#[derive(Parser)]
#[command(about = "Fake PiKVM kvmd server")]
struct Args {
    #[arg(long, default_value = "127.0.0.1:8443")]
    listen: SocketAddr,
    /// H.264 clip to serve.
    #[arg(long)]
    clip: Option<PathBuf>,
    /// A JPEG to serve as a static screen on the MJPEG stream and the snapshot, instead of the test frames.
    #[arg(long)]
    mjpeg_image: Option<PathBuf>,
    #[arg(long, default_value = "admin")]
    user: String,
    #[arg(long, default_value = "admin")]
    password: String,
    /// Require this TOTP code appended to the password.
    #[arg(long)]
    totp: Option<String>,
    #[arg(long, default_value = "target/fake-kvmd")]
    cert_dir: PathBuf,
    /// Report the mouse as relative instead of absolute.
    #[arg(long)]
    relative_mouse: bool,
    /// No ATX board (kvmd's `disabled` ATX plugin).
    #[arg(long)]
    no_atx: bool,
    /// No mass storage drive (kvmd's `disabled` MSD plugin).
    #[arg(long)]
    no_msd: bool,
    /// No user GPIO configured.
    #[arg(long)]
    no_gpio: bool,
    /// A minimal kvmd-compatible device: no ATX, MSD or GPIO events, and 404 on their routes.
    #[arg(long)]
    minimal: bool,
    /// Sleep this long after each received `/api/msd/write` body chunk, to slow uploads down (cancel tests).
    #[arg(long, default_value_t = 0)]
    msd_write_delay_ms: u64,
    /// The streamer can change the resolution (`features.resolution`).
    #[arg(long)]
    resolution: bool,
    /// Never send kvmd's `loop` event on `/api/ws`.
    #[arg(long)]
    no_loop: bool,
    /// Report `features.audio` on `/janus/ws` and offer an Opus track (a 440 Hz tone with `--webrtc`).
    #[arg(long)]
    audio: bool,
    /// Report `features.mic` on `/janus/ws` and accept the client's microphone (counted, never played).
    #[arg(long)]
    mic: bool,
    /// Serve real WebRTC media on `/janus/ws` (GStreamer `webrtcbin`).
    #[cfg(feature = "webrtc")]
    #[arg(long)]
    webrtc: bool,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    let opts = FakeOptions {
        listen: Some(args.listen),
        cert_dir: Some(args.cert_dir),
        auth: Some(FakeAuth { user: args.user, password: args.password, totp: args.totp }),
        clip: args.clip.unwrap_or_else(|| testdata("clip-240p.h264")),
        mjpeg_image: args.mjpeg_image,
        mouse_absolute: !args.relative_mouse,
        atx: !args.no_atx,
        msd: !args.no_msd,
        gpio: !args.no_gpio,
        device_events: !args.minimal,
        msd_write_delay: Duration::from_millis(args.msd_write_delay_ms),
        streamer_resolution: args.resolution,
        ws_loop: !args.no_loop,
        janus: JanusOptions { audio: args.audio, mic: args.mic, ..Default::default() },
        #[cfg(feature = "webrtc")]
        webrtc_media: args.webrtc,
        ..Default::default()
    };
    let fake = FakeKvmd::start(opts).await?;
    println!("listening=https://{} fingerprint={}", fake.addr(), fake.fingerprint_colon_hex());
    let (mut printed, mut prints_seen, mut devices_seen) = (0, 0, 0);
    loop {
        let msgs = fake.input_messages();
        for m in &msgs[printed..] {
            println!("input {}", describe_input(m));
        }
        printed = msgs.len();
        // Only the length of typed text: it may hold anything the user pasted.
        let prints = fake.print_requests();
        for (_, text) in &prints[prints_seen..] {
            println!("print {} chars", text.chars().count());
        }
        prints_seen = prints.len();
        // Paths and queries only (image names may show); never request bodies.
        let devices = fake.device_requests();
        for (method, path) in &devices[devices_seen..] {
            println!("device {method} {path}");
        }
        devices_seen = devices.len();
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}
