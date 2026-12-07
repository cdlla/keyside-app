//! TLS listener of the fake kvmd.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::Router;
use axum::routing::get;
use axum_server::Handle;
use axum_server::tls_rustls::RustlsConfig;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};
use sha2::{Digest, Sha256};

#[derive(Default, Clone, Debug)]
pub struct FakeOptions {
    /// `None` means `127.0.0.1:0`.
    pub listen: Option<SocketAddr>,
    /// `None`: fresh certificate each start. `Some(dir)`: `cert.pem`/`key.pem` generated once and reused.
    pub cert_dir: Option<PathBuf>,
}

pub struct FakeKvmd {
    addr: SocketAddr,
    fingerprint: [u8; 32],
    task: tokio::task::JoinHandle<()>,
}

struct Identity {
    cert: CertificateDer<'static>,
    key: PrivateKeyDer<'static>,
}

fn generate(dir: Option<&Path>) -> anyhow::Result<Identity> {
    if let Some(dir) = dir {
        let (c, k) = (dir.join("cert.pem"), dir.join("key.pem"));
        if c.exists() && k.exists() {
            return Ok(Identity {
                cert: CertificateDer::from_pem_file(&c)?,
                key: PrivateKeyDer::from_pem_file(&k)?,
            });
        }
    }
    let mut params = rcgen::CertificateParams::new(vec!["localhost".to_string()])?;
    params
        .subject_alt_names
        .push(rcgen::SanType::IpAddress("127.0.0.1".parse()?));
    let key = rcgen::KeyPair::generate()?;
    let cert = params.self_signed(&key)?;
    if let Some(dir) = dir {
        std::fs::create_dir_all(dir)?;
        std::fs::write(dir.join("cert.pem"), cert.pem())?;
        std::fs::write(dir.join("key.pem"), key.serialize_pem())?;
    }
    Ok(Identity {
        cert: cert.der().clone(),
        key: PrivateKeyDer::try_from(key.serialize_der()).map_err(|e| anyhow::anyhow!(e))?,
    })
}

impl FakeKvmd {
    pub async fn start(opts: FakeOptions) -> anyhow::Result<FakeKvmd> {
        let id = generate(opts.cert_dir.as_deref())?;
        let fingerprint: [u8; 32] = Sha256::digest(id.cert.as_ref()).into();
        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let cfg = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()?
            .with_no_client_auth()
            .with_single_cert(vec![id.cert], id.key)?;
        let mut cfg = cfg;
        cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
        let tls = RustlsConfig::from_config(Arc::new(cfg));

        let app = Router::new().route("/api/auth/check", get(|| async { "{}" }));
        let handle = Handle::new();
        let listen = opts.listen.unwrap_or_else(|| ([127, 0, 0, 1], 0).into());
        let server = axum_server::bind_rustls(listen, tls).handle(handle.clone());
        let task = tokio::spawn(async move {
            let _ = server.serve(app.into_make_service()).await;
        });
        let addr = handle
            .listening()
            .await
            .ok_or_else(|| anyhow::anyhow!("fake kvmd failed to bind"))?;
        Ok(FakeKvmd { addr, fingerprint, task })
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn fingerprint(&self) -> [u8; 32] {
        self.fingerprint
    }

    /// Uppercase colon hex, like `openssl x509 -fingerprint -sha256`.
    pub fn fingerprint_colon_hex(&self) -> String {
        self.fingerprint
            .iter()
            .map(|b| format!("{b:02X}"))
            .collect::<Vec<_>>()
            .join(":")
    }
}

impl Drop for FakeKvmd {
    fn drop(&mut self) {
        self.task.abort();
    }
}
