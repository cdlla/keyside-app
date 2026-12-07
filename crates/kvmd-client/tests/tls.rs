mod common;

use std::sync::Arc;

use kvmd_client::Error;
use kvmd_client::tls::{Endpoint, Fingerprint, connect_pinned, fetch_fingerprint};
use rustls::pki_types::PrivateKeyDer;
use tokio::io::AsyncReadExt;

#[tokio::test]
async fn fetch_fingerprint_matches_server() {
    let (_f, ep, pin) = common::start(Default::default()).await;
    assert_eq!(fetch_fingerprint(&ep).await.unwrap(), pin);
}

#[tokio::test]
async fn connect_pinned_accepts_matching_pin() {
    let (_f, ep, pin) = common::start(Default::default()).await;
    assert!(connect_pinned(&ep, &pin).await.is_ok());
}

#[tokio::test]
async fn connect_pinned_rejects_other_pin_with_both_fingerprints() {
    let (_f, ep, pin) = common::start(Default::default()).await;
    let wrong = Fingerprint([0; 32]);
    match connect_pinned(&ep, &wrong).await {
        Err(Error::CertificateChanged { expected, got }) => {
            assert_eq!(expected, wrong);
            assert_eq!(got, pin);
        }
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn connect_pinned_reports_unreachable() {
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    assert!(matches!(
        connect_pinned(&Endpoint::new("127.0.0.1", port), &Fingerprint([0; 32])).await,
        Err(Error::Unreachable(_))
    ));
}

#[tokio::test]
async fn fetch_fingerprint_sends_no_application_data() {
    let key = rcgen::generate_simple_self_signed(vec!["localhost".to_string()]).unwrap();
    let der = key.cert.der().clone();
    let pkcs8 = PrivateKeyDer::Pkcs8(key.signing_key.serialize_der().into());
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let cfg = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![der], pkcs8)
        .unwrap();
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(cfg));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ep = Endpoint::new("127.0.0.1", listener.local_addr().unwrap().port());
    let (tx, bytes_read) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        let (tcp, _) = listener.accept().await.unwrap();
        let mut tls = acceptor.accept(tcp).await.unwrap();
        let mut total = 0usize;
        let _ = tokio::time::timeout(std::time::Duration::from_secs(1), async {
            let mut buf = [0u8; 1024];
            loop {
                match tls.read(&mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => total += n,
                }
            }
        })
        .await;
        let _ = tx.send(total);
    });
    fetch_fingerprint(&ep).await.unwrap();
    assert_eq!(bytes_read.await.unwrap(), 0);
}

#[test]
fn fingerprint_hex_forms() {
    let fp = Fingerprint([0xAB; 32]);
    assert_eq!(fp.to_hex(), "ab".repeat(32));
    assert_eq!(fp.to_colon_hex().len(), 95);
    assert!(fp.to_colon_hex().starts_with("AB:AB:"));
    assert_eq!(Fingerprint::from_hex(&fp.to_colon_hex()).unwrap(), fp);
    assert_eq!(Fingerprint::from_hex(&"AB".repeat(32)).unwrap(), fp);
    assert!(Fingerprint::from_hex("xyz").is_err());
}

#[tokio::test]
async fn cert_dir_reuses_certificate() {
    let dir = std::env::temp_dir().join(format!("fake-kvmd-cert-{}", std::process::id()));
    let opts = fake_kvmd::FakeOptions { cert_dir: Some(dir.clone()), ..Default::default() };
    let (f1, _, p1) = common::start(opts.clone()).await;
    drop(f1);
    let (_f2, ep, p2) = common::start(opts).await;
    assert_eq!(p1, p2);
    assert_eq!(fetch_fingerprint(&ep).await.unwrap(), p2);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn connect_ws_media_rejects_other_pin_before_login() {
    let (f, ep, pin) = common::start(Default::default()).await;
    let wrong = Fingerprint([0; 32]);
    match kvmd_client::ws::connect_ws(&ep, &wrong, "/api/media/ws", None).await {
        Err(Error::CertificateChanged { expected, got }) => {
            assert_eq!(expected, wrong);
            assert_eq!(got, pin);
        }
        other => panic!("{:?}", other.map(|_| "connected")),
    }
    assert_eq!(f.login_attempts(), 0);
}
