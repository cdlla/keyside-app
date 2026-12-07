//! TLS with certificate pinning (SHA-256 of the leaf certificate DER).

use std::net::IpAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, WebPkiSupportedAlgorithms};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, SignatureScheme};
use sha2::{Digest, Sha256};
use tokio::net::TcpStream;
use tokio::time::timeout;
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;

use crate::Error;

pub const EXCHANGE_TIMEOUT: Duration = Duration::from_secs(8);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Fingerprint(pub [u8; 32]);

impl Fingerprint {
    pub fn of_der(der: &[u8]) -> Self {
        Fingerprint(Sha256::digest(der).into())
    }

    /// 64 lowercase hex characters.
    pub fn to_hex(&self) -> String {
        self.0.iter().map(|b| format!("{b:02x}")).collect()
    }

    /// Uppercase colon-separated, like `openssl x509 -fingerprint -sha256`.
    pub fn to_colon_hex(&self) -> String {
        self.0.iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(":")
    }

    /// Accepts 64 hex digits, optionally colon-separated, in any case.
    pub fn from_hex(s: &str) -> Result<Self, Error> {
        let bad = || Error::Protocol(format!("invalid fingerprint: {s:?}"));
        let digits: Vec<u8> = s.bytes().filter(|&c| c != b':').collect();
        if digits.len() != 64 {
            return Err(bad());
        }
        let mut out = [0u8; 32];
        for (i, pair) in digits.chunks(2).enumerate() {
            let hi = (pair[0] as char).to_digit(16).ok_or_else(bad)?;
            let lo = (pair[1] as char).to_digit(16).ok_or_else(bad)?;
            out[i] = (hi * 16 + lo) as u8;
        }
        Ok(Fingerprint(out))
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Endpoint {
    pub host: String,
    pub port: u16,
}

impl Endpoint {
    pub fn new(host: impl Into<String>, port: u16) -> Self {
        Endpoint { host: host.into(), port }
    }

    /// `host[:port]`; `:443` omitted, IPv6 bracketed.
    pub fn authority(&self) -> String {
        let host = if self.host.contains(':') && !self.host.starts_with('[') {
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        };
        if self.port == 443 { host } else { format!("{host}:{}", self.port) }
    }

    fn server_name(&self) -> Result<ServerName<'static>, Error> {
        let bare = self.host.trim_start_matches('[').trim_end_matches(']');
        if let Ok(ip) = bare.parse::<IpAddr>() {
            return Ok(ServerName::IpAddress(ip.into()));
        }
        ServerName::try_from(self.host.clone())
            .map_err(|e| Error::Unreachable(format!("invalid host name: {e}")))
    }
}

#[derive(Debug)]
struct PinnedVerifier {
    pin: Option<Fingerprint>,
    seen: Arc<Mutex<Option<Fingerprint>>>,
    algs: WebPkiSupportedAlgorithms,
}

impl ServerCertVerifier for PinnedVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp: &[u8],
        _now: UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        let fp = Fingerprint::of_der(end_entity);
        *self.seen.lock().unwrap() = Some(fp);
        match self.pin {
            Some(pin) if pin != fp => Err(rustls::Error::General("certificate pin mismatch".into())),
            _ => Ok(rustls::client::danger::ServerCertVerified::assertion()),
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.algs)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.algs)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algs.supported_schemes()
    }
}

/// Connect and handshake. Returns the stream plus the leaf fingerprint seen (if any) and any handshake error.
async fn handshake(
    ep: &Endpoint,
    pin: Option<Fingerprint>,
) -> Result<TlsStream<TcpStream>, (Error, Option<Fingerprint>)> {
    let seen = Arc::new(Mutex::new(None));
    let res = async {
        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let verifier = PinnedVerifier {
            pin,
            seen: seen.clone(),
            algs: provider.signature_verification_algorithms,
        };
        let mut cfg = ClientConfig::builder_with_provider(provider as Arc<CryptoProvider>)
            .with_safe_default_protocol_versions()
            .map_err(|e| Error::Protocol(e.to_string()))?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(verifier))
            .with_no_client_auth();
        cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
        let name = ep.server_name()?;
        let exchange = async {
            let tcp = TcpStream::connect((ep.host.trim_start_matches('[').trim_end_matches(']'), ep.port))
                .await
                .map_err(|e| Error::Unreachable(e.to_string()))?;
            TlsConnector::from(Arc::new(cfg))
                .connect(name, tcp)
                .await
                .map_err(|e| Error::Unreachable(e.to_string()))
        };
        timeout(EXCHANGE_TIMEOUT, exchange)
            .await
            .map_err(|_| Error::Unreachable("timed out".into()))?
    }
    .await;
    res.map_err(|e| (e, *seen.lock().unwrap()))
}

/// Handshake without pinning, return the leaf fingerprint. No application bytes are sent.
pub async fn fetch_fingerprint(ep: &Endpoint) -> Result<Fingerprint, Error> {
    let mut stream = handshake(ep, None).await.map_err(|(e, _)| e)?;
    let (_, conn) = stream.get_ref();
    let fp = conn
        .peer_certificates()
        .and_then(|c| c.first())
        .map(|c| Fingerprint::of_der(c))
        .ok_or_else(|| Error::Protocol("server sent no certificate".into()))?;
    let _ = timeout(Duration::from_secs(1), tokio::io::AsyncWriteExt::shutdown(&mut stream)).await;
    Ok(fp)
}

/// Handshake and require the leaf certificate to match `pin`. A mismatch aborts the handshake, so no
/// application byte is ever sent to the wrong peer.
pub async fn connect_pinned(ep: &Endpoint, pin: &Fingerprint) -> Result<TlsStream<TcpStream>, Error> {
    match handshake(ep, Some(*pin)).await {
        Ok(s) => Ok(s),
        Err((e, seen)) => match seen {
            Some(got) if got != *pin => {
                tracing::warn!("certificate pin mismatch for {}", ep.authority());
                Err(Error::CertificateChanged { expected: *pin, got })
            }
            _ => Err(e),
        },
    }
}
