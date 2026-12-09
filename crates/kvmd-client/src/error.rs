//! Errors surfaced by the kvmd client.

use crate::tls::Fingerprint;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("unreachable: {0}")]
    Unreachable(String),
    #[error("certificate changed")]
    CertificateChanged { expected: Fingerprint, got: Fingerprint },
    #[error("login refused")]
    LoginRefused,
    #[error("authentication required")]
    AuthRequired,
    #[error("device has no H.264 video")]
    NoH264,
    #[error("protocol error: {0}")]
    Protocol(String),
    #[error("the PiKVM is busy with another operation")]
    Busy,
    /// kvmd refused the request; the text is its one-line `error_msg`.
    #[error("{0}")]
    Refused(String),
    #[error("not supported by this PiKVM")]
    NotSupported,
    #[error("not available right now")]
    Unavailable,
    #[error("cancelled")]
    Cancelled,
    /// A download didn't finish in time.
    #[error("timed out")]
    TimedOut,
    /// An upload stopped moving: the PiKVM took no data for the stall limit.
    #[error("the upload stalled")]
    Stalled,
    /// A local file could not be read, or changed while it was being sent.
    #[error("{0}")]
    LocalFile(String),
}
