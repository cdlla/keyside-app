mod common;

use fake_kvmd::{FakeAuth, FakeOptions};
use kvmd_client::Error;
use kvmd_client::auth::{AuthToken, Credentials, Password, login};
use kvmd_client::tls::Fingerprint;

fn creds(p: &str, totp: Option<&str>) -> Credentials {
    Credentials { user: "admin".into(), password: Password::new(p.into()), totp: totp.map(Into::into) }
}

#[tokio::test]
async fn returns_token_for_valid_credentials() {
    let (_f, ep, pin) = common::start(Default::default()).await;
    let t = login(&ep, &pin, &creds("admin", None)).await.unwrap().unwrap();
    assert_eq!(t.cookie_header().len(), "auth_token=".len() + 64);
}

#[tokio::test]
async fn refuses_wrong_password() {
    let (_f, ep, pin) = common::start(Default::default()).await;
    assert!(matches!(login(&ep, &pin, &creds("nope", None)).await, Err(Error::LoginRefused)));
}

#[tokio::test]
async fn appends_totp_to_password() {
    let (_f, ep, pin) = common::start(FakeOptions {
        auth: Some(FakeAuth { user: "admin".into(), password: "admin".into(), totp: Some("123456".into()) }),
        ..Default::default()
    })
    .await;
    assert!(matches!(login(&ep, &pin, &creds("admin", None)).await, Err(Error::LoginRefused)));
    assert!(login(&ep, &pin, &creds("admin", Some("123456"))).await.unwrap().is_some());
}

#[tokio::test]
async fn accepts_non_ascii_password() {
    let (_f, ep, pin) = common::start(FakeOptions {
        auth: Some(FakeAuth { user: "admin".into(), password: "pässwörd ü".into(), totp: None }),
        ..Default::default()
    })
    .await;
    assert!(login(&ep, &pin, &creds("pässwörd ü", None)).await.unwrap().is_some());
}

#[tokio::test]
async fn no_token_when_auth_disabled() {
    let (_f, ep, pin) = common::start(FakeOptions { auth: None, ..Default::default() }).await;
    assert!(login(&ep, &pin, &creds("x", None)).await.unwrap().is_none());
}

#[tokio::test]
async fn wrong_pin_sends_no_credentials() {
    let (f, ep, _pin) = common::start(Default::default()).await;
    assert!(matches!(
        login(&ep, &Fingerprint([0; 32]), &creds("admin", None)).await,
        Err(Error::CertificateChanged { .. })
    ));
    assert_eq!(f.login_attempts(), 0);
}

#[test]
fn secrets_are_redacted_in_debug() {
    let s = format!("{:?} {:?}", creds("hunter2", Some("654321")), AuthToken::new("ab".repeat(32)));
    assert!(!s.contains("hunter2") && !s.contains(&"ab".repeat(32)));
}
