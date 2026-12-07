//! Media websocket messages (text events and binary frames).

use bytes::Bytes;
use serde_json::Value;

use super::ProtoError;

/// Ping sent to the server as a binary websocket message.
pub const PING: &[u8] = &[0x00];
/// Request a keyframe as a binary websocket message.
pub const REQUEST_KEYFRAME: &[u8] = &[0x01];
/// Text message that starts the H.264 video stream.
pub const START_H264: &str = r#"{"event_type":"start","event":{"type":"video","format":"h264"}}"#;

/// A decoded media websocket message.
#[derive(Debug, PartialEq)]
pub enum MediaMsg {
    /// Media capability announcement, with H.264 details if offered.
    Media { h264: Option<H264Info> },
    /// Pong reply to [`PING`].
    Pong,
    /// One encoded video frame.
    Frame { key: bool, data: Bytes },
    /// Anything not recognised.
    Unknown,
}

/// H.264 parameters advertised by the server.
#[derive(Debug, PartialEq)]
pub struct H264Info {
    pub profile_level_id: String,
}

/// Parses a text (JSON) media websocket message.
pub fn parse_media_text(text: &str) -> Result<MediaMsg, ProtoError> {
    let value: Value = serde_json::from_str(text).map_err(|e| ProtoError::Json(e.to_string()))?;
    let event_type = value
        .get("event_type")
        .and_then(Value::as_str)
        .ok_or_else(|| ProtoError::Shape("missing event_type".into()))?;
    if event_type != "media" {
        return Ok(MediaMsg::Unknown);
    }
    let h264 = value
        .pointer("/event/video/h264")
        .and_then(|h| h.get("profile_level_id"))
        .and_then(Value::as_str)
        .map(|p| H264Info { profile_level_id: p.to_owned() });
    Ok(MediaMsg::Media { h264 })
}

/// Parses a binary media websocket message.
///
/// Byte 0 is the type: `255` is a pong, `1` is a frame whose byte 1 is the
/// keyframe flag and whose payload is `data.slice(2..)`. Anything else is
/// [`MediaMsg::Unknown`].
pub fn parse_media_binary(data: Bytes) -> MediaMsg {
    match data.first() {
        Some(255) => MediaMsg::Pong,
        Some(1) if data.len() >= 2 => MediaMsg::Frame { key: data[1] == 1, data: data.slice(2..) },
        _ => MediaMsg::Unknown,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn media_event_with_h264() {
        let m = parse_media_text(
            r#"{"event_type":"media","event":{"video":{"h264":{"profile_level_id":"42E01F"},"jpeg":{}}}}"#,
        )
        .unwrap();
        assert_eq!(m, MediaMsg::Media { h264: Some(H264Info { profile_level_id: "42E01F".into() }) });
    }
    #[test]
    fn media_event_without_h264() {
        assert_eq!(
            parse_media_text(r#"{"event_type":"media","event":{"video":{"jpeg":{}}}}"#).unwrap(),
            MediaMsg::Media { h264: None }
        );
    }
    #[test]
    fn other_event_is_unknown() {
        assert_eq!(parse_media_text(r#"{"event_type":"x","event":{}}"#).unwrap(), MediaMsg::Unknown);
    }
    #[test]
    fn bad_json_is_error() {
        assert!(matches!(parse_media_text("nope"), Err(ProtoError::Json(_))));
    }
    #[test]
    fn missing_event_type_is_shape_error() {
        assert!(matches!(parse_media_text(r#"{"event":{}}"#), Err(ProtoError::Shape(_))));
    }
    #[test]
    fn binary_messages() {
        use bytes::Bytes;
        assert_eq!(parse_media_binary(Bytes::from_static(&[255])), MediaMsg::Pong);
        assert_eq!(
            parse_media_binary(Bytes::from_static(&[1, 1, 0, 0, 0, 1, 9, 0xF0])),
            MediaMsg::Frame { key: true, data: Bytes::from_static(&[0, 0, 0, 1, 9, 0xF0]) }
        );
        assert!(matches!(parse_media_binary(Bytes::from_static(&[1, 0, 7])), MediaMsg::Frame { key: false, .. }));
        for raw in [&[][..], &[1][..], &[7, 0][..]] {
            assert_eq!(parse_media_binary(Bytes::copy_from_slice(raw)), MediaMsg::Unknown);
        }
    }
    #[test]
    fn start_message_is_exact() {
        let v: serde_json::Value = serde_json::from_str(START_H264).unwrap();
        assert_eq!(v, serde_json::json!({"event_type":"start","event":{"type":"video","format":"h264"}}));
    }
}
