//! kvmd `/api/ws` server-to-client messages: state events and binary pong.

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
    /// Reply to a JSON ping.
    Pong,
    /// Anything not recognised.
    Unknown,
}

/// Fields of a `hid` event that are present in the message.
#[derive(Debug, Default, PartialEq)]
pub struct HidPatch {
    pub online: Option<bool>,
    pub keyboard_online: Option<bool>,
    pub mouse_online: Option<bool>,
    pub mouse_absolute: Option<bool>,
}

/// Fields of a `streamer` event that are present in the message.
#[derive(Debug, Default, PartialEq)]
pub struct StreamerPatch {
    pub source_online: Option<bool>,
    /// `features.h264`: whether the device offers H.264 (WebRTC).
    pub h264: Option<bool>,
}

/// Merged HID state.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct HidState {
    pub online: bool,
    pub keyboard_online: bool,
    pub mouse_online: bool,
    pub mouse_absolute: bool,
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
        if let Some(v) = p.mouse_online {
            self.mouse_online = v;
        }
        if let Some(v) = p.mouse_absolute {
            self.mouse_absolute = v;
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
            mouse_online: opt_bool(event, "/mouse/online"),
            mouse_absolute: opt_bool(event, "/mouse/absolute"),
        }),
        "streamer" => KvmdEvent::Streamer(StreamerPatch {
            source_online: opt_bool(event, "/streamer/source/online"),
            h264: opt_bool(event, "/features/h264"),
        }),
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

#[cfg(test)]
mod tests {
    use super::*;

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
                   KvmdEvent::Hid(HidPatch { online: Some(true), keyboard_online: Some(true), mouse_online: Some(true), mouse_absolute: Some(true) }));
        assert_eq!(
            parse_kvmd_text(r#"{"event_type":"streamer","event":{"streamer":{"source":{"online":false}}}}"#).unwrap(),
            KvmdEvent::Streamer(StreamerPatch { source_online: Some(false), h264: None })
        );
        assert_eq!(
            parse_kvmd_text(r#"{"event_type":"streamer","event":{"streamer":null}}"#).unwrap(),
            KvmdEvent::Streamer(StreamerPatch::default())
        );
        assert_eq!(parse_kvmd_text(r#"{"event_type":"pong","event":{}}"#).unwrap(), KvmdEvent::Pong);
        assert_eq!(parse_kvmd_text(r#"{"event_type":"atx","event":{}}"#).unwrap(), KvmdEvent::Unknown);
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
        let patch = |h264| KvmdEvent::Streamer(StreamerPatch { source_online: Some(true), h264 });
        assert_eq!(p(r#""features":{"h264":true},"#), patch(Some(true)));
        assert_eq!(p(r#""features":{"h264":false},"#), patch(Some(false)));
        assert_eq!(p(""), patch(None));
    }

    #[test]
    fn hid_state_merges_partial_updates() {
        let mut s = HidState::default();
        s.apply(&HidPatch {
            online: Some(true),
            keyboard_online: Some(true),
            mouse_online: Some(true),
            mouse_absolute: Some(true),
        });
        s.apply(&HidPatch { mouse_absolute: Some(false), ..Default::default() });
        assert_eq!(s, HidState { online: true, keyboard_online: true, mouse_online: true, mouse_absolute: false });
    }
}
