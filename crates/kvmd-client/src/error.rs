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
}
