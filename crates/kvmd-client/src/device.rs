//! Device actions over kvmd's HTTP API (ATX, streamer and HID settings, mass storage, GPIO) and the mapping of
//! kvmd's error replies.

use std::time::Duration;

use http::Method;
use serde_json::Value;

use crate::Error;
use crate::auth::AuthToken;
use crate::http::https_request_timeout;
use crate::proto::device::StreamerParams;
use crate::tls::{EXCHANGE_TIMEOUT, Endpoint, Fingerprint};

/// Mass-storage calls can wait on a slow drive (connecting, removing a big image).
pub const MSD_CALL_TIMEOUT: Duration = Duration::from_secs(30);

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
    MsdSetParams(MsdParams),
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
            DeviceCall::MsdSetParams(_) | DeviceCall::MsdSetConnected(_) | DeviceCall::MsdRemove(_) => MSD_CALL_TIMEOUT,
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
        _ => Error::Protocol(format!("HTTP {status}")),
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

#[cfg(test)]
mod tests {
    use super::*;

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
