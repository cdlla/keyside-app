//! kvmd `/api/ws` server-to-client messages: state events and binary pong.

use serde::Deserialize;
use serde_json::Value;

use super::ProtoError;

/// A decoded `/api/ws` message.
#[derive(Debug, PartialEq)]
pub enum KvmdEvent {
    /// Protocol version, sent first.
    Loop { major: u32, minor: u32 },
    /// Partial HID state update.
    Hid(HidPatch),
    /// Partial streamer state update.
    Streamer(StreamerPatch),
    /// Raw `atx` event (full or partial).
    Atx(Value),
    /// Raw `msd` event (full or partial).
    Msd(Value),
    /// Raw `gpio` event (full or partial).
    Gpio(Value),
    /// The device's keyboard layouts (`hid_keymaps`).
    HidKeymaps(Keymaps),
    /// Reply to a JSON ping.
    Pong,
    /// Anything not recognised.
    Unknown,
}

/// The keyboard layouts `/api/hid/print` accepts: the device default and every available name.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Keymaps {
    pub default: String,
    pub available: Vec<String>,
}

/// Fields of a `hid` event that are present in the message.
#[derive(Debug, Default, PartialEq)]
pub struct HidPatch {
    pub online: Option<bool>,
    pub keyboard_online: Option<bool>,
    pub caps_lock: Option<bool>,
    pub mouse_online: Option<bool>,
    pub mouse_absolute: Option<bool>,
    pub busy: Option<bool>,
    /// `Some(None)` is an explicit null (the HID cannot be connected).
    pub connected: Option<Option<bool>>,
    pub keyboard_outputs: Option<HidOutputs>,
    pub mouse_outputs: Option<HidOutputs>,
    pub jiggler: Option<Jiggler>,
}

/// Switchable HID outputs.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct HidOutputs {
    pub available: Vec<String>,
    pub active: String,
}

/// Mouse jiggler state.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct Jiggler {
    pub enabled: bool,
    pub active: bool,
    pub interval: u32,
}

/// Fields of a `streamer` event that are present in the message.
#[derive(Debug, Default, PartialEq)]
pub struct StreamerPatch {
    pub source_online: Option<bool>,
    /// `features.h264`: whether the device offers H.264 (WebRTC).
    pub h264: Option<bool>,
    /// The whole event object, when it holds `features`, `limits` or `params`.
    pub settings: Option<Value>,
}

/// Merged HID state.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct HidState {
    pub online: bool,
    pub keyboard_online: bool,
    /// The remote machine's Caps Lock is on.
    pub caps_lock: bool,
    pub mouse_online: bool,
    pub mouse_absolute: bool,
    pub busy: bool,
    pub connected: Option<bool>,
    pub keyboard_outputs: HidOutputs,
    pub mouse_outputs: HidOutputs,
    pub jiggler: Jiggler,
}

impl HidState {
    /// Applies a partial update, leaving absent fields unchanged.
    pub fn apply(&mut self, p: &HidPatch) {
        if let Some(v) = p.online {
            self.online = v;
        }
        if let Some(v) = p.keyboard_online {
            self.keyboard_online = v;
        }
        if let Some(v) = p.caps_lock {
            self.caps_lock = v;
        }
        if let Some(v) = p.mouse_online {
            self.mouse_online = v;
        }
        if let Some(v) = p.mouse_absolute {
            self.mouse_absolute = v;
        }
        if let Some(v) = p.busy {
            self.busy = v;
        }
        if let Some(v) = p.connected {
            self.connected = v;
        }
        if let Some(v) = &p.keyboard_outputs {
            self.keyboard_outputs = v.clone();
        }
        if let Some(v) = &p.mouse_outputs {
            self.mouse_outputs = v.clone();
        }
        if let Some(v) = &p.jiggler {
            self.jiggler = v.clone();
        }
    }
}

/// Parses a text (JSON) `/api/ws` message.
pub fn parse_kvmd_text(text: &str) -> Result<KvmdEvent, ProtoError> {
    let value: Value = serde_json::from_str(text).map_err(|e| ProtoError::Json(e.to_string()))?;
    let event_type = value
        .get("event_type")
        .and_then(Value::as_str)
        .ok_or_else(|| ProtoError::Shape("missing event_type".into()))?;
    let event = value.get("event");
    Ok(match event_type {
        "loop" => {
            let major = version_field(event, "major")?;
            let minor = version_field(event, "minor")?;
            KvmdEvent::Loop { major, minor }
        }
        "hid" => KvmdEvent::Hid(HidPatch {
            online: opt_bool(event, "/online"),
            keyboard_online: opt_bool(event, "/keyboard/online"),
            caps_lock: opt_bool(event, "/keyboard/leds/caps"),
            mouse_online: opt_bool(event, "/mouse/online"),
            mouse_absolute: opt_bool(event, "/mouse/absolute"),
            busy: opt_bool(event, "/busy"),
            connected: opt_nullable_bool(event, "/connected"),
            keyboard_outputs: opt_parsed(event, "/keyboard/outputs"),
            mouse_outputs: opt_parsed(event, "/mouse/outputs"),
            jiggler: opt_parsed(event, "/jiggler"),
        }),
        "streamer" => KvmdEvent::Streamer(StreamerPatch {
            source_online: opt_bool(event, "/streamer/source/online"),
            h264: opt_bool(event, "/features/h264"),
            settings: event.filter(|e| ["features", "limits", "params"].iter().any(|k| e.get(k).is_some())).cloned(),
        }),
        "atx" => KvmdEvent::Atx(event.cloned().unwrap_or(Value::Null)),
        "msd" => KvmdEvent::Msd(event.cloned().unwrap_or(Value::Null)),
        "gpio" => KvmdEvent::Gpio(event.cloned().unwrap_or(Value::Null)),
        "hid_keymaps" => event
            .and_then(|e| e.get("keymaps"))
            .and_then(|k| Keymaps::deserialize(k).ok())
            .map_or(KvmdEvent::Unknown, KvmdEvent::HidKeymaps),
        "pong" => KvmdEvent::Pong,
        _ => KvmdEvent::Unknown,
    })
}

/// Parses a binary `/api/ws` message. `[0xFF, ...]` is a pong.
pub fn parse_kvmd_binary(data: &[u8]) -> KvmdEvent {
    match data.first() {
        Some(255) => KvmdEvent::Pong,
        _ => KvmdEvent::Unknown,
    }
}

/// Reads `event.version.<field>` as a `u32`, or reports a shape error.
fn version_field(event: Option<&Value>, field: &str) -> Result<u32, ProtoError> {
    event
        .and_then(|e| e.pointer(&format!("/version/{field}")))
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())
        .ok_or_else(|| ProtoError::Shape(format!("loop event missing version.{field}")))
}

/// Reads an optional boolean at `pointer` inside `event`. Absent or non-boolean is `None`.
fn opt_bool(event: Option<&Value>, pointer: &str) -> Option<bool> {
    event.and_then(|e| e.pointer(pointer)).and_then(Value::as_bool)
}

/// Reads a boolean-or-null at `pointer`: `Some(None)` for null, `None` if absent or other.
fn opt_nullable_bool(event: Option<&Value>, pointer: &str) -> Option<Option<bool>> {
    match event.and_then(|e| e.pointer(pointer))? {
        Value::Null => Some(None),
        Value::Bool(b) => Some(Some(*b)),
        _ => None,
    }
}

/// Deserializes the value at `pointer`; absent or malformed is `None` (debug-logged).
fn opt_parsed<T: serde::de::DeserializeOwned>(event: Option<&Value>, pointer: &str) -> Option<T> {
    let v = event.and_then(|e| e.pointer(pointer))?;
    match serde_json::from_value(v.clone()) {
        Ok(t) => Some(t),
        Err(e) => {
            tracing::debug!("hid event: malformed {pointer} ignored: {e}");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_hid_keymaps() {
        let ok = r#"{"event_type":"hid_keymaps","event":{"keymaps":{"default":"en-us","available":["de","en-us"]}}}"#;
        assert_eq!(
            parse_kvmd_text(ok).unwrap(),
            KvmdEvent::HidKeymaps(Keymaps { default: "en-us".into(), available: vec!["de".into(), "en-us".into()] })
        );
        let bad = r#"{"event_type":"hid_keymaps","event":{"keymaps":5}}"#;
        assert_eq!(parse_kvmd_text(bad).unwrap(), KvmdEvent::Unknown);
    }

    #[test]
    fn parses_state_events() {
        assert_eq!(
            parse_kvmd_text(r#"{"event_type":"loop","event":{"version":{"major":4,"minor":242}}}"#).unwrap(),
            KvmdEvent::Loop { major: 4, minor: 242 }
        );
        assert_eq!(
            parse_kvmd_text(r#"{"event_type":"hid","event":{"mouse":{"absolute":false}}}"#).unwrap(),
            KvmdEvent::Hid(HidPatch { mouse_absolute: Some(false), ..Default::default() })
        );
        assert_eq!(parse_kvmd_text(r#"{"event_type":"hid","event":{"online":true,"busy":false,"keyboard":{"online":true,"leds":{"caps":false}},"mouse":{"online":true,"absolute":true}}}"#).unwrap(),
                   KvmdEvent::Hid(HidPatch {
                       online: Some(true),
                       keyboard_online: Some(true),
                       caps_lock: Some(false),
                       mouse_online: Some(true),
                       mouse_absolute: Some(true),
                       busy: Some(false),
                       ..Default::default()
                   }));
        assert_eq!(
            parse_kvmd_text(r#"{"event_type":"streamer","event":{"streamer":{"source":{"online":false}}}}"#).unwrap(),
            KvmdEvent::Streamer(StreamerPatch { source_online: Some(false), ..Default::default() })
        );
        assert_eq!(
            parse_kvmd_text(r#"{"event_type":"streamer","event":{"streamer":null}}"#).unwrap(),
            KvmdEvent::Streamer(StreamerPatch::default())
        );
        assert_eq!(parse_kvmd_text(r#"{"event_type":"pong","event":{}}"#).unwrap(), KvmdEvent::Pong);
        assert_eq!(parse_kvmd_text(r#"{"event_type":"ocr","event":{}}"#).unwrap(), KvmdEvent::Unknown);
        assert_eq!(parse_kvmd_binary(&[255]), KvmdEvent::Pong);
    }

    #[test]
    fn streamer_features_h264() {
        let p = |h: &str| {
            parse_kvmd_text(&format!(
                r#"{{"event_type":"streamer","event":{{{h}"streamer":{{"source":{{"online":true}}}}}}}}"#
            ))
            .unwrap()
        };
        let fields = |e: KvmdEvent| match e {
            KvmdEvent::Streamer(p) => (p.source_online, p.h264),
            other => panic!("not a streamer event: {other:?}"),
        };
        assert_eq!(fields(p(r#""features":{"h264":true},"#)), (Some(true), Some(true)));
        assert_eq!(fields(p(r#""features":{"h264":false},"#)), (Some(true), Some(false)));
        assert_eq!(fields(p("")), (Some(true), None));
    }

    #[test]
    fn hid_state_merges_partial_updates() {
        let mut s = HidState::default();
        s.apply(&HidPatch {
            online: Some(true),
            keyboard_online: Some(true),
            mouse_online: Some(true),
            mouse_absolute: Some(true),
            ..Default::default()
        });
        s.apply(&HidPatch { mouse_absolute: Some(false), ..Default::default() });
        assert_eq!(
            s,
            HidState {
                online: true,
                keyboard_online: true,
                mouse_online: true,
                mouse_absolute: false,
                ..Default::default()
            }
        );
    }

    fn hid(json: &str) -> HidPatch {
        match parse_kvmd_text(&format!(r#"{{"event_type":"hid","event":{json}}}"#)).unwrap() {
            KvmdEvent::Hid(p) => p,
            other => panic!("not a hid event: {other:?}"),
        }
    }

    #[test]
    fn parses_device_events() {
        let atx = r#"{"enabled":true,"busy":false}"#;
        assert_eq!(
            parse_kvmd_text(&format!(r#"{{"event_type":"atx","event":{atx}}}"#)).unwrap(),
            KvmdEvent::Atx(serde_json::from_str(atx).unwrap())
        );
        let msd = r#"{"online":false}"#;
        assert_eq!(
            parse_kvmd_text(&format!(r#"{{"event_type":"msd","event":{msd}}}"#)).unwrap(),
            KvmdEvent::Msd(serde_json::from_str(msd).unwrap())
        );
        let gpio = r#"{"state":{"outputs":{}}}"#;
        assert_eq!(
            parse_kvmd_text(&format!(r#"{{"event_type":"gpio","event":{gpio}}}"#)).unwrap(),
            KvmdEvent::Gpio(serde_json::from_str(gpio).unwrap())
        );
    }

    #[test]
    fn hid_patch_outputs_jiggler_connected() {
        let p = hid(r#"{"enabled": true, "online": true, "busy": false, "connected": null,
 "keyboard": {"online": true, "leds": {"caps": false, "scroll": false, "num": false},
              "outputs": {"available": [], "active": ""}},
 "mouse": {"online": true, "absolute": true,
           "outputs": {"available": ["usb", "usb_rel"], "active": "usb"}},
 "jiggler": {"enabled": true, "active": false, "interval": 60}}"#);
        assert_eq!(p.connected, Some(None));
        assert_eq!(p.busy, Some(false));
        assert_eq!(p.keyboard_outputs, Some(HidOutputs::default()));
        assert_eq!(
            p.mouse_outputs,
            Some(HidOutputs { available: vec!["usb".into(), "usb_rel".into()], active: "usb".into() })
        );
        assert_eq!(p.jiggler, Some(Jiggler { enabled: true, active: false, interval: 60 }));
        assert_eq!(hid(r#"{"connected":true}"#).connected, Some(Some(true)));
        assert_eq!(hid("{}").connected, None);
        let mut s = HidState::default();
        s.apply(&p);
        s.apply(&hid(r#"{"connected":true}"#));
        s.apply(&hid(r#"{"keyboard":{"leds":{"caps":true}}}"#));
        assert!(s.caps_lock);
        assert_eq!(s.connected, Some(true));
        assert_eq!(s.mouse_outputs.active, "usb");
        assert_eq!(s.jiggler.interval, 60);
    }

    #[test]
    fn streamer_patch_carries_settings() {
        let parse = |s: &str| match parse_kvmd_text(s).unwrap() {
            KvmdEvent::Streamer(p) => p,
            other => panic!("not a streamer event: {other:?}"),
        };
        let full = parse(r#"{"event_type":"streamer","event":{"features":{"h264":true},"params":{"quality":80}}}"#);
        assert!(full.settings.is_some());
        assert!(parse(r#"{"event_type":"streamer","event":{"params":{}}}"#).settings.is_some());
        let src = parse(r#"{"event_type":"streamer","event":{"streamer":{"source":{"online":true}}}}"#);
        assert_eq!(src.settings, None);
        assert_eq!(src.source_online, Some(true));
    }
}
