//! Standalone fake kvmd for manual testing.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use clap::Parser;
use fake_kvmd::{FakeAuth, FakeKvmd, FakeOptions, describe_input, testdata};

#[derive(Parser)]
#[command(about = "Fake PiKVM kvmd server")]
struct Args {
    #[arg(long, default_value = "127.0.0.1:8443")]
    listen: SocketAddr,
    /// H.264 clip to serve.
    #[arg(long)]
    clip: Option<PathBuf>,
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
        mouse_absolute: !args.relative_mouse,
        #[cfg(feature = "webrtc")]
        webrtc_media: args.webrtc,
        ..Default::default()
    };
    let fake = FakeKvmd::start(opts).await?;
    println!("listening=https://{} fingerprint={}", fake.addr(), fake.fingerprint_colon_hex());
    let (mut printed, mut prints_seen) = (0, 0);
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
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}
