//! TLS listener of the fake kvmd.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use std::collections::HashSet;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum_server::Handle;
use axum_server::tls_rustls::RustlsConfig;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};
use sha2::{Digest, Sha256};

/// Credentials the fake accepts. The login password is `password` followed by `totp` (if any).
#[derive(Clone, Debug)]
pub struct FakeAuth {
    pub user: String,
    pub password: String,
    pub totp: Option<String>,
}

#[derive(Clone, Debug)]
pub struct FakeOptions {
    /// `None` means `127.0.0.1:0`.
    pub listen: Option<SocketAddr>,
    /// `None`: fresh certificate each start. `Some(dir)`: `cert.pem`/`key.pem` generated once and reused.
    pub cert_dir: Option<PathBuf>,
    /// `None` disables authentication. Default: `admin`/`admin`, no TOTP.
    pub auth: Option<FakeAuth>,
}

impl Default for FakeOptions {
    fn default() -> Self {
        FakeOptions {
            listen: None,
            cert_dir: None,
            auth: Some(FakeAuth { user: "admin".into(), password: "admin".into(), totp: None }),
        }
    }
}

struct Shared {
    auth: Option<FakeAuth>,
    tokens: Mutex<HashSet<String>>,
    attempts: AtomicUsize,
    counter: AtomicUsize,
}

impl Shared {
    fn new_token(&self) -> String {
        use std::hash::{BuildHasher, Hasher};
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_usize(self.counter.fetch_add(1, Ordering::Relaxed));
        let seed = h.finish();
        let digest = Sha256::digest(seed.to_le_bytes());
        digest.iter().map(|b| format!("{b:02x}")).collect()
    }

    fn cookie_valid(&self, headers: &HeaderMap) -> bool {
        let Some(c) = headers.get(header::COOKIE).and_then(|v| v.to_str().ok()) else {
            return false;
        };
        let tokens = self.tokens.lock().unwrap();
        c.split(';')
            .filter_map(|p| p.trim().strip_prefix("auth_token="))
            .any(|t| tokens.contains(t))
    }
}

async fn login(State(sh): State<Arc<Shared>>, body: Bytes) -> Response {
    sh.attempts.fetch_add(1, Ordering::SeqCst);
    let ok = (StatusCode::OK, [(header::CONTENT_TYPE, "application/json")], r#"{"ok":true,"result":{}}"#);
    let Some(auth) = &sh.auth else {
        return ok.into_response();
    };
    let (mut user, mut passwd) = (None, None);
    for (k, v) in form_urlencoded::parse(&body) {
        match &*k {
            "user" => user = Some(v.into_owned()),
            "passwd" => passwd = Some(v.into_owned()),
            _ => {}
        }
    }
    let expected = format!("{}{}", auth.password, auth.totp.as_deref().unwrap_or(""));
    if user.as_deref() == Some(&auth.user) && passwd.as_deref() == Some(&expected) {
        let token = sh.new_token();
        sh.tokens.lock().unwrap().insert(token.clone());
        let cookie = format!("auth_token={token}; path=/; HttpOnly; SameSite=Strict");
        let mut resp = ok.into_response();
        resp.headers_mut().insert(header::SET_COOKIE, cookie.parse().unwrap());
        resp
    } else {
        (StatusCode::FORBIDDEN, r#"{"ok":false,"result":{"error":"ForbiddenError"}}"#).into_response()
    }
}

async fn check(State(sh): State<Arc<Shared>>, headers: HeaderMap) -> Response {
    if sh.auth.is_none() || sh.cookie_valid(&headers) {
        (StatusCode::OK, "{}").into_response()
    } else {
        StatusCode::UNAUTHORIZED.into_response()
    }
}

pub struct FakeKvmd {
    addr: SocketAddr,
    fingerprint: [u8; 32],
    task: tokio::task::JoinHandle<()>,
    shared: Arc<Shared>,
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

        let shared = Arc::new(Shared {
            auth: opts.auth.clone(),
            tokens: Mutex::new(HashSet::new()),
            attempts: AtomicUsize::new(0),
            counter: AtomicUsize::new(0),
        });
        let app = Router::new()
            .route("/api/auth/check", get(check))
            .route("/api/auth/login", post(login))
            .with_state(shared.clone());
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
        Ok(FakeKvmd { addr, fingerprint, task, shared })
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// Number of `POST /api/auth/login` requests received.
    pub fn login_attempts(&self) -> usize {
        self.shared.attempts.load(Ordering::SeqCst)
    }

    /// Invalidates every issued token, so `/api/auth/check` returns 401 until the next login.
    pub fn revoke_tokens(&self) {
        self.shared.tokens.lock().unwrap().clear();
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
