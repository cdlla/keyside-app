//! Wire-protocol message parsing for kvmd websocket streams.

pub mod device;
pub mod kvmd;
pub mod media;

/// Error parsing a protocol message.
#[derive(Debug, thiserror::Error, PartialEq)]
pub enum ProtoError {
    /// The payload was not valid JSON.
    #[error("invalid json: {0}")]
    Json(String),
    /// The payload was valid JSON but had an unexpected shape.
    #[error("unexpected message shape: {0}")]
    Shape(String),
}
