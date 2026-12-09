//! Device actions over kvmd's HTTP API (ATX, streamer and HID settings, mass storage, GPIO) and the mapping of
//! kvmd's error replies.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use futures_util::Stream;
use http::{Method, header};
use http_body_util::BodyExt;
use hyper::body::{Bytes, Frame};
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::oneshot;

use crate::Error;
use crate::auth::AuthToken;
use crate::http::{https_request_timeout, https_stream, https_upload};
use crate::proto::device::StreamerParams;
use crate::tls::{EXCHANGE_TIMEOUT, Endpoint, Fingerprint};

/// Mass-storage calls can wait on a slow drive (connecting, removing a big image).
pub const MSD_CALL_TIMEOUT: Duration = Duration::from_secs(30);

/// Largest snapshot kept, in bytes.
pub const SNAPSHOT_MAX: u64 = 32 * 1024 * 1024;

/// How long a whole snapshot download may take.
pub const SNAPSHOT_TIMEOUT: Duration = Duration::from_secs(30);

/// Largest piece of an uploaded file read and handed to the connection at once.
pub const UPLOAD_CHUNK: usize = 256 * 1024;

/// How often upload progress is reported, at most.
pub const UPLOAD_PROGRESS_EVERY: Duration = Duration::from_millis(250);

/// An upload fails when the connection takes no data for this long.
pub const UPLOAD_STALL: Duration = Duration::from_secs(60);

/// How long kvmd may take to answer after the last byte of an upload (it syncs the image to disk).
pub const UPLOAD_REPLY_TIMEOUT: Duration = Duration::from_secs(120);

/// Most of an error reply's body that is read.
const ERROR_BODY_MAX: usize = 64 * 1024;

/// Longest `Refused` message kept, in characters.
const MAX_REFUSED_CHARS: usize = 200;

/// `/api/atx/power?action=`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PowerAction {
    On,
    Off,
    OffHard,
    ResetHard,
}

impl PowerAction {
    pub fn as_str(self) -> &'static str {
        match self {
            PowerAction::On => "on",
            PowerAction::Off => "off",
            PowerAction::OffHard => "off_hard",
            PowerAction::ResetHard => "reset_hard",
        }
    }
}

/// `/api/atx/click?button=`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AtxButton {
    Power,
    PowerLong,
    Reset,
}

impl AtxButton {
    pub fn as_str(self) -> &'static str {
        match self {
            AtxButton::Power => "power",
            AtxButton::PowerLong => "power_long",
            AtxButton::Reset => "reset",
        }
    }
}

/// `/api/hid/set_params`; only the fields that are set are sent.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HidParams {
    pub keyboard_output: Option<String>,
    pub mouse_output: Option<String>,
    pub jiggler: Option<bool>,
}

/// `/api/msd/set_params`; only the fields that are set are sent. `image: Some(String::new())` ejects.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MsdParams {
    pub image: Option<String>,
    pub cdrom: Option<bool>,
    pub rw: Option<bool>,
}

/// One device action: a `POST` with an empty body.
#[derive(Clone, Debug, PartialEq)]
pub enum DeviceCall {
    AtxPower(PowerAction),
    AtxClick(AtxButton),
    StreamerSetParams(StreamerParams),
    HidSetParams(HidParams),
    HidSetConnected(bool),
    HidReset,
    StreamerReset,
    MsdSetParams(MsdParams),
    MsdReset,
    MsdSetConnected(bool),
    MsdRemove(String),
    GpioSwitch { channel: String, state: bool },
    GpioPulse { channel: String },
}

/// Builds `path?k=v&...` from the parameters that are set, in order. Values are escaped here.
fn with_query(path: &str, params: &[(&str, Option<String>)]) -> String {
    let query: Vec<String> =
        params.iter().filter_map(|(k, v)| v.as_ref().map(|v| format!("{k}={}", query_escape(v)))).collect();
    if query.is_empty() { path.to_owned() } else { format!("{path}?{}", query.join("&")) }
}

fn flag(b: bool) -> String {
    (if b { "1" } else { "0" }).to_owned()
}

impl DeviceCall {
    /// The request path with its query.
    pub fn path(&self) -> String {
        match self {
            DeviceCall::AtxPower(a) => with_query("/api/atx/power", &[("action", Some(a.as_str().into()))]),
            DeviceCall::AtxClick(b) => with_query("/api/atx/click", &[("button", Some(b.as_str().into()))]),
            DeviceCall::StreamerSetParams(p) => with_query(
                "/api/streamer/set_params",
                &[
                    ("quality", p.quality.map(|v| v.to_string())),
                    ("desired_fps", p.desired_fps.map(|v| v.to_string())),
                    ("resolution", p.resolution.clone()),
                    ("h264_bitrate", p.h264_bitrate.map(|v| v.to_string())),
                    ("h264_gop", p.h264_gop.map(|v| v.to_string())),
                ],
            ),
            DeviceCall::HidSetParams(p) => with_query(
                "/api/hid/set_params",
                &[
                    ("keyboard_output", p.keyboard_output.clone()),
                    ("mouse_output", p.mouse_output.clone()),
                    ("jiggler", p.jiggler.map(flag)),
                ],
            ),
            DeviceCall::HidSetConnected(c) => with_query("/api/hid/set_connected", &[("connected", Some(flag(*c)))]),
            DeviceCall::HidReset => "/api/hid/reset".to_owned(),
            DeviceCall::StreamerReset => "/api/streamer/reset".to_owned(),
            DeviceCall::MsdReset => "/api/msd/reset".to_owned(),
            DeviceCall::MsdSetParams(p) => with_query(
                "/api/msd/set_params",
                &[("image", p.image.clone()), ("cdrom", p.cdrom.map(flag)), ("rw", p.rw.map(flag))],
            ),
            DeviceCall::MsdSetConnected(c) => with_query("/api/msd/set_connected", &[("connected", Some(flag(*c)))]),
            DeviceCall::MsdRemove(image) => with_query("/api/msd/remove", &[("image", Some(image.clone()))]),
            DeviceCall::GpioSwitch { channel, state } => {
                with_query("/api/gpio/switch", &[("channel", Some(channel.clone())), ("state", Some(flag(*state)))])
            }
            DeviceCall::GpioPulse { channel } => with_query("/api/gpio/pulse", &[("channel", Some(channel.clone()))]),
        }
    }

    /// How long the whole exchange may take.
    pub fn timeout(&self) -> Duration {
        match self {
            DeviceCall::MsdSetParams(_)
            | DeviceCall::MsdSetConnected(_)
            | DeviceCall::MsdRemove(_)
            | DeviceCall::MsdReset => MSD_CALL_TIMEOUT,
            _ => EXCHANGE_TIMEOUT,
        }
    }

    /// What the call does, for "Couldn't …" notices.
    pub fn describe(&self) -> &'static str {
        match self {
            DeviceCall::AtxPower(PowerAction::On) => "power on",
            DeviceCall::AtxPower(PowerAction::Off) => "power off",
            DeviceCall::AtxPower(PowerAction::OffHard) => "force off",
            DeviceCall::AtxPower(PowerAction::ResetHard) => "reset",
            DeviceCall::AtxClick(AtxButton::Power) => "power",
            DeviceCall::AtxClick(AtxButton::PowerLong) => "force off",
            DeviceCall::AtxClick(AtxButton::Reset) => "reset",
            DeviceCall::StreamerSetParams(_) | DeviceCall::HidSetParams(_) | DeviceCall::HidSetConnected(_) => {
                "change the setting"
            }
            DeviceCall::HidReset => "reset keyboard and mouse",
            DeviceCall::StreamerReset => "reset the video stream",
            DeviceCall::MsdReset => "reset the drive",
            DeviceCall::MsdSetParams(_) => "change the drive",
            DeviceCall::MsdSetConnected(true) => "connect the drive",
            DeviceCall::MsdSetConnected(false) => "disconnect the drive",
            DeviceCall::MsdRemove(_) => "remove the image",
            DeviceCall::GpioSwitch { .. } => "switch the GPIO channel",
            DeviceCall::GpioPulse { .. } => "press the GPIO button",
        }
    }
}

/// Percent-encodes every byte except `A-Za-z0-9-._~` (so a space becomes `%20`, never `+`).
pub fn query_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// kvmd's `result.error_msg` on one line, at most `MAX_REFUSED_CHARS` characters.
fn refused_message(body: &[u8]) -> Option<String> {
    let v: Value = serde_json::from_slice(body).ok()?;
    let msg = v.pointer("/result/error_msg")?.as_str()?;
    let line = msg.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.is_empty() {
        return None;
    }
    if line.chars().count() > MAX_REFUSED_CHARS {
        let mut cut: String = line.chars().take(MAX_REFUSED_CHARS - 1).collect();
        cut.push('…');
        Some(cut)
    } else {
        Some(line)
    }
}

/// Maps a non-200 kvmd reply to an error.
pub fn reply_error(status: u16, body: &[u8]) -> Error {
    match status {
        401 | 403 => Error::AuthRequired,
        404 => Error::NotSupported,
        409 => Error::Busy,
        503 => Error::Unavailable,
        400 => Error::Refused(refused_message(body).unwrap_or_else(|| "HTTP 400".into())),
        // kvmd answers an unexpected exception (a GPIO driver failure, say) with 500 and the same JSON.
        _ => refused_message(body).map_or_else(|| Error::Protocol(format!("HTTP {status}")), Error::Refused),
    }
}

/// Performs `c`: a `POST` with an empty body and the session cookie.
pub async fn call(ep: &Endpoint, pin: &Fingerprint, token: Option<&AuthToken>, c: &DeviceCall) -> Result<(), Error> {
    let path = c.path();
    tracing::debug!("device call {path}");
    let cookie = token.map(AuthToken::cookie_header);
    let headers: Vec<(&str, &str)> = cookie.as_deref().map(|c| ("Cookie", c)).into_iter().collect();
    let reply = https_request_timeout(ep, pin, Method::POST, &path, &headers, Vec::new(), c.timeout()).await?;
    match reply.status {
        200 => Ok(()),
        status => Err(reply_error(status, &reply.body)),
    }
}

/// `dest` with `.part` appended to the file name (`a.jpg` becomes `a.jpg.part`).
pub fn part_path(dest: &Path) -> PathBuf {
    let mut name = dest.as_os_str().to_owned();
    name.push(".part");
    PathBuf::from(name)
}

fn io_error(e: std::io::Error) -> Error {
    Error::Protocol(format!("snapshot: {e}"))
}

/// Saves kvmd's current frame to `dest`: streams it into `part_path(dest)`, then renames it into place. The
/// whole download is bounded by `SNAPSHOT_TIMEOUT` and `SNAPSHOT_MAX`; the part file is removed on any error.
/// Returns the number of bytes written.
pub async fn snapshot_to_file(
    ep: &Endpoint,
    pin: &Fingerprint,
    token: Option<&AuthToken>,
    dest: &Path,
) -> Result<u64, Error> {
    let part = part_path(dest);
    let work = async {
        let n = download_snapshot(ep, pin, token, &part).await?;
        tokio::fs::rename(&part, dest).await.map_err(io_error)?;
        Ok(n)
    };
    let result = match tokio::time::timeout(SNAPSHOT_TIMEOUT, work).await {
        Ok(r) => r,
        Err(_) => Err(Error::TimedOut),
    };
    if result.is_err() {
        let _ = tokio::fs::remove_file(&part).await;
    }
    result
}

async fn download_snapshot(
    ep: &Endpoint,
    pin: &Fingerprint,
    token: Option<&AuthToken>,
    part: &Path,
) -> Result<u64, Error> {
    let cookie = token.map(AuthToken::cookie_header);
    let headers: Vec<(&str, &str)> = cookie.as_deref().map(|c| ("Cookie", c)).into_iter().collect();
    let (status, resp_headers, mut body) = https_stream(ep, pin, "/api/streamer/snapshot", &headers).await?;
    if status != 200 {
        let mut head = Vec::new();
        while head.len() < ERROR_BODY_MAX {
            match body.frame().await {
                Some(Ok(f)) => {
                    if let Some(d) = f.data_ref() {
                        head.extend_from_slice(d);
                    }
                }
                _ => break,
            }
        }
        head.truncate(ERROR_BODY_MAX);
        return Err(reply_error(status, &head));
    }
    let is_jpeg = resp_headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.trim_start().to_ascii_lowercase().starts_with("image/jpeg"));
    if !is_jpeg {
        return Err(Error::Protocol("snapshot: not a JPEG".into()));
    }
    let mut file = tokio::fs::File::create(part).await.map_err(io_error)?;
    let mut total: u64 = 0;
    while let Some(frame) = body.frame().await {
        let frame = frame.map_err(|e| Error::Unreachable(e.to_string()))?;
        if let Some(data) = frame.data_ref() {
            total += data.len() as u64;
            if total > SNAPSHOT_MAX {
                return Err(Error::Protocol("snapshot too large".into()));
            }
            file.write_all(data).await.map_err(io_error)?;
        }
    }
    file.flush().await.map_err(io_error)?;
    Ok(total)
}

/// An image to upload: the local file and the name it gets in kvmd's storage.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UploadRequest {
    pub path: PathBuf,
    pub name: String,
}

/// Upload progress: `(sent, total)` bytes.
pub type UploadProgress = Arc<dyn Fn(u64, u64) + Send + Sync>;

/// `/api/msd/write` for `name`: to the root partition, selected when complete, removed when incomplete.
pub fn upload_path(name: &str) -> String {
    format!("/api/msd/write?image={}&activate=1&remove_incomplete=1", query_escape(name))
}

/// The first `size` bytes of `file` as body frames of at most `chunk` bytes, read one at a time. Each frame's
/// length is added to `sent` when it is yielded. A file shorter than `size` ends the stream with an error.
pub fn file_body(
    file: tokio::fs::File,
    size: u64,
    chunk: usize,
    sent: Arc<AtomicU64>,
) -> impl Stream<Item = Result<Frame<Bytes>, std::io::Error>> {
    let chunk = chunk.max(1) as u64;
    futures_util::stream::unfold(Some((file, 0u64)), move |state| {
        let sent = sent.clone();
        async move {
            let (mut file, done) = state?;
            if done >= size {
                return None;
            }
            let mut buf = vec![0u8; (size - done).min(chunk) as usize];
            let mut filled = 0;
            while filled < buf.len() {
                match file.read(&mut buf[filled..]).await {
                    Ok(0) => {
                        let e =
                            std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "the file changed while uploading");
                        return Some((Err(e), None));
                    }
                    Ok(n) => filled += n,
                    Err(e) => return Some((Err(e), None)),
                }
            }
            let n = buf.len() as u64;
            sent.fetch_add(n, Ordering::SeqCst);
            Some((Ok(Frame::data(Bytes::from(buf))), Some((file, done + n))))
        }
    })
}

/// Uploads `req.path` as `req.name` through `/api/msd/write`, streaming it from disk. `progress` gets the bytes
/// handed to the connection at most every `UPLOAD_PROGRESS_EVERY` while they change, and ends with `(size, size)`
/// once on success. A file that can't be read, or ends before its size at open, fails with `Error::LocalFile`. A message on `cancel` (or its sender being dropped) drops the connection, so kvmd removes the
/// partial image, and returns `Error::Cancelled`.
pub async fn upload(
    ep: &Endpoint,
    pin: &Fingerprint,
    token: Option<&AuthToken>,
    req: &UploadRequest,
    progress: UploadProgress,
    cancel: oneshot::Receiver<()>,
) -> Result<(), Error> {
    let io = |e: std::io::Error| Error::LocalFile(e.to_string());
    let file = tokio::fs::File::open(&req.path).await.map_err(io)?;
    let size = file.metadata().await.map_err(io)?.len();
    let sent = Arc::new(AtomicU64::new(0));
    let body = file_body(file, size, UPLOAD_CHUNK, sent.clone());
    let cookie = token.map(AuthToken::cookie_header);
    let mut headers = vec![("Content-Type", "application/octet-stream")];
    if let Some(c) = &cookie {
        headers.push(("Cookie", c));
    }
    let path = upload_path(&req.name);
    tracing::debug!("upload {path} ({size} bytes)");
    let send = https_upload(ep, pin, &path, &headers, body, size, UPLOAD_REPLY_TIMEOUT);
    tokio::pin!(send);
    tokio::pin!(cancel);
    let mut stall = tokio::time::interval(Duration::from_secs(1));
    let mut tick = tokio::time::interval(UPLOAD_PROGRESS_EVERY);
    let (mut reported, mut last_sent, mut last_change) = (0u64, 0u64, tokio::time::Instant::now());
    let reply = loop {
        tokio::select! {
            r = &mut send => break r?,
            // A message or the sender's drop: either cancels. Dropping `send` drops the connection.
            _ = &mut cancel => return Err(Error::Cancelled),
            _ = stall.tick() => {
                let now = sent.load(Ordering::SeqCst);
                if now != last_sent {
                    (last_sent, last_change) = (now, tokio::time::Instant::now());
                } else if now < size && last_change.elapsed() >= UPLOAD_STALL {
                    return Err(Error::Stalled);
                }
            }
            _ = tick.tick() => {
                let now = sent.load(Ordering::SeqCst);
                if now != reported {
                    reported = now;
                    progress(now, size);
                }
            }
        }
    };
    match reply.status {
        200 => {
            if reported != size {
                progress(size, size);
            }
            Ok(())
        }
        status => Err(reply_error(status, &reply.body)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use futures_util::StreamExt;

    #[test]
    fn upload_path_escapes_name() {
        assert_eq!(upload_path("Win 11+.iso"), "/api/msd/write?image=Win%2011%2B.iso&activate=1&remove_incomplete=1");
    }

    fn temp_file(tag: &str, data: &[u8]) -> PathBuf {
        let path = std::env::temp_dir().join(format!("pikvm-upload-{tag}-{}", std::process::id()));
        std::fs::write(&path, data).unwrap();
        path
    }

    #[tokio::test]
    async fn file_body_yields_bounded_chunks() {
        let data: Vec<u8> = (0..UPLOAD_CHUNK * 4 + 3).map(|i| (i % 251) as u8).collect();
        let path = temp_file("chunks", &data);
        let file = tokio::fs::File::open(&path).await.unwrap();
        let sent = Arc::new(AtomicU64::new(0));
        let frames: Vec<_> = file_body(file, data.len() as u64, UPLOAD_CHUNK, sent.clone()).collect().await;
        let _ = std::fs::remove_file(&path);
        let chunks: Vec<Bytes> = frames.into_iter().map(|f| f.unwrap().into_data().unwrap()).collect();
        let lens: Vec<usize> = chunks.iter().map(Bytes::len).collect();
        assert_eq!(lens, [UPLOAD_CHUNK, UPLOAD_CHUNK, UPLOAD_CHUNK, UPLOAD_CHUNK, 3]);
        assert_eq!(chunks.concat(), data);
        assert_eq!(sent.load(Ordering::SeqCst), data.len() as u64);
    }

    #[tokio::test]
    async fn file_body_short_file_errors() {
        let path = temp_file("short", b"abcd");
        let file = tokio::fs::File::open(&path).await.unwrap();
        let items: Vec<_> = file_body(file, 10, UPLOAD_CHUNK, Arc::new(AtomicU64::new(0))).collect().await;
        let _ = std::fs::remove_file(&path);
        let last = items.last().expect("an item");
        let e = last.as_ref().expect_err("the last item is an error");
        assert_eq!(e.kind(), std::io::ErrorKind::UnexpectedEof);
        assert!(e.to_string().contains("the file changed while uploading"), "{e}");
    }

    #[test]
    fn part_path_appends_suffix() {
        assert_eq!(part_path(Path::new("a.jpg")), PathBuf::from("a.jpg.part"));
        assert_eq!(part_path(Path::new("/x/y/shot")), PathBuf::from("/x/y/shot.part"));
    }

    #[test]
    fn device_call_paths() {
        let cases = [
            (DeviceCall::AtxPower(PowerAction::On), "/api/atx/power?action=on"),
            (DeviceCall::AtxClick(AtxButton::PowerLong), "/api/atx/click?button=power_long"),
            (
                DeviceCall::StreamerSetParams(StreamerParams {
                    quality: Some(75),
                    desired_fps: Some(30),
                    ..Default::default()
                }),
                "/api/streamer/set_params?quality=75&desired_fps=30",
            ),
            (
                DeviceCall::HidSetParams(HidParams {
                    mouse_output: Some("usb_rel".into()),
                    jiggler: Some(true),
                    ..Default::default()
                }),
                "/api/hid/set_params?mouse_output=usb_rel&jiggler=1",
            ),
            (DeviceCall::HidSetConnected(false), "/api/hid/set_connected?connected=0"),
            (DeviceCall::HidReset, "/api/hid/reset"),
            (DeviceCall::StreamerReset, "/api/streamer/reset"),
            (DeviceCall::MsdReset, "/api/msd/reset"),
            (
                DeviceCall::MsdSetParams(MsdParams {
                    image: Some("my disk+1.iso".into()),
                    cdrom: Some(true),
                    rw: Some(false),
                }),
                "/api/msd/set_params?image=my%20disk%2B1.iso&cdrom=1&rw=0",
            ),
            (
                DeviceCall::MsdSetParams(MsdParams { image: Some(String::new()), ..Default::default() }),
                "/api/msd/set_params?image=",
            ),
            (DeviceCall::MsdSetConnected(true), "/api/msd/set_connected?connected=1"),
            (DeviceCall::MsdRemove("a.iso".into()), "/api/msd/remove?image=a.iso"),
            (
                DeviceCall::GpioSwitch { channel: "relay1".into(), state: true },
                "/api/gpio/switch?channel=relay1&state=1",
            ),
            (DeviceCall::GpioPulse { channel: "button1".into() }, "/api/gpio/pulse?channel=button1"),
        ];
        for (call, path) in cases {
            assert_eq!(call.path(), path, "{call:?}");
        }
    }

    #[test]
    fn streamer_params_send_every_set_field_in_order() {
        let p = StreamerParams {
            quality: Some(50),
            desired_fps: Some(20),
            resolution: Some("1280x720".into()),
            h264_bitrate: Some(4000),
            h264_gop: Some(60),
        };
        assert_eq!(
            DeviceCall::StreamerSetParams(p).path(),
            "/api/streamer/set_params?quality=50&desired_fps=20&resolution=1280x720&h264_bitrate=4000&h264_gop=60"
        );
    }

    #[test]
    fn query_escape_keeps_unreserved_only() {
        assert_eq!(query_escape("Az09-._~"), "Az09-._~");
        assert_eq!(query_escape("a b+c&d=e/é"), "a%20b%2Bc%26d%3De%2F%C3%A9");
    }

    #[test]
    fn device_call_timeouts() {
        let msd = [
            DeviceCall::MsdSetParams(MsdParams::default()),
            DeviceCall::MsdSetConnected(true),
            DeviceCall::MsdRemove("a.iso".into()),
            DeviceCall::MsdReset,
        ];
        for c in msd {
            assert_eq!(c.timeout(), Duration::from_secs(30), "{c:?}");
        }
        let other = [
            DeviceCall::AtxPower(PowerAction::Off),
            DeviceCall::AtxClick(AtxButton::Reset),
            DeviceCall::StreamerSetParams(StreamerParams::default()),
            DeviceCall::HidSetParams(HidParams::default()),
            DeviceCall::HidSetConnected(true),
            DeviceCall::HidReset,
            DeviceCall::StreamerReset,
            DeviceCall::GpioSwitch { channel: "x".into(), state: false },
            DeviceCall::GpioPulse { channel: "x".into() },
        ];
        for c in other {
            assert_eq!(c.timeout(), EXCHANGE_TIMEOUT, "{c:?}");
        }
    }

    #[test]
    fn describe_names_each_action() {
        assert_eq!(DeviceCall::AtxPower(PowerAction::On).describe(), "power on");
        assert_eq!(DeviceCall::AtxPower(PowerAction::Off).describe(), "power off");
        assert_eq!(DeviceCall::AtxPower(PowerAction::OffHard).describe(), "force off");
        assert_eq!(DeviceCall::AtxPower(PowerAction::ResetHard).describe(), "reset");
        assert_eq!(DeviceCall::AtxClick(AtxButton::Power).describe(), "power");
        assert_eq!(DeviceCall::AtxClick(AtxButton::PowerLong).describe(), "force off");
        assert_eq!(DeviceCall::AtxClick(AtxButton::Reset).describe(), "reset");
        assert_eq!(DeviceCall::HidSetConnected(false).describe(), "change the setting");
        assert_eq!(DeviceCall::HidReset.describe(), "reset keyboard and mouse");
        assert_eq!(DeviceCall::StreamerReset.describe(), "reset the video stream");
        assert_eq!(DeviceCall::MsdReset.describe(), "reset the drive");
        assert_eq!(DeviceCall::MsdSetParams(MsdParams::default()).describe(), "change the drive");
        assert_eq!(DeviceCall::MsdSetConnected(true).describe(), "connect the drive");
        assert_eq!(DeviceCall::MsdSetConnected(false).describe(), "disconnect the drive");
        assert_eq!(DeviceCall::MsdRemove("a".into()).describe(), "remove the image");
        assert_eq!(DeviceCall::GpioSwitch { channel: "a".into(), state: true }.describe(), "switch the GPIO channel");
        assert_eq!(DeviceCall::GpioPulse { channel: "a".into() }.describe(), "press the GPIO button");
    }

    #[test]
    fn reply_error_maps_statuses() {
        assert!(matches!(reply_error(409, b""), Error::Busy));
        assert!(matches!(reply_error(404, b""), Error::NotSupported));
        assert!(matches!(reply_error(503, b""), Error::Unavailable));
        assert!(matches!(reply_error(401, b""), Error::AuthRequired));
        assert!(matches!(reply_error(403, b""), Error::AuthRequired));
        assert!(matches!(reply_error(500, b""), Error::Protocol(m) if m == "HTTP 500"));
        let body =
            br#"{"ok": false, "result": {"error": "GpioDriverOfflineError", "error_msg": "GPIO driver is offline"}}"#;
        assert!(matches!(reply_error(500, body), Error::Refused(m) if m == "GPIO driver is offline"));
        assert!(matches!(reply_error(502, b"<html>Bad Gateway</html>"), Error::Protocol(m) if m == "HTTP 502"));

        let body = br#"{"ok":false,"result":{"error":"MsdConnectedError","error_msg":"MSD is connected to Server, but shouldn't for this operation"}}"#;
        assert!(
            matches!(reply_error(400, body), Error::Refused(m) if m == "MSD is connected to Server, but shouldn't for this operation")
        );
        assert!(matches!(reply_error(400, b"<html>Bad Request</html>"), Error::Refused(m) if m == "HTTP 400"));

        let long = "word\n\n  ".repeat(500 / 8 + 1);
        let long: String = long.chars().take(500).collect();
        let body = serde_json::json!({"ok": false, "result": {"error": "X", "error_msg": long}}).to_string();
        let Error::Refused(m) = reply_error(400, body.as_bytes()) else { panic!("not Refused") };
        assert_eq!(m.chars().count(), 200, "{m}");
        assert!(m.ends_with('…'), "{m}");
        assert!(!m.contains('\n') && !m.contains("  "), "{m}");
    }
}
