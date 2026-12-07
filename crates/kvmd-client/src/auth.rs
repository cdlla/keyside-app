//! Login against kvmd (`POST /api/auth/login`).

use std::fmt;

use http::Method;

use crate::Error;
use crate::http::https_request;
use crate::tls::{Endpoint, Fingerprint};

#[derive(Clone)]
pub struct Password(String);

impl Password {
    pub fn new(s: String) -> Self {
        Password(s)
    }

    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Password {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Password(***)")
    }
}

#[derive(Clone, Debug)]
pub struct Credentials {
    pub user: String,
    pub password: Password,
    pub totp: Option<String>,
}

#[derive(Clone)]
pub struct AuthToken(String);

impl AuthToken {
    pub fn new(hex: String) -> Self {
        AuthToken(hex)
    }

    /// Value for a `Cookie` request header.
    pub fn cookie_header(&self) -> String {
        format!("auth_token={}", self.0)
    }
}

impl fmt::Debug for AuthToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("AuthToken(***)")
    }
}

/// Logs in. `Ok(None)` means the server has authentication disabled (200 without a cookie).
pub async fn login(ep: &Endpoint, pin: &Fingerprint, creds: &Credentials) -> Result<Option<AuthToken>, Error> {
    let passwd = format!("{}{}", creds.password.expose(), creds.totp.as_deref().unwrap_or(""));
    let body = form_urlencoded::Serializer::new(String::new())
        .append_pair("user", &creds.user)
        .append_pair("passwd", &passwd)
        .append_pair("expire", "0")
        .finish();
    let reply = https_request(
        ep,
        pin,
        Method::POST,
        "/api/auth/login",
        &[("Content-Type", "application/x-www-form-urlencoded")],
        body.into_bytes(),
    )
    .await?;
    match reply.status {
        200 => {
            let value = reply
                .set_cookies
                .iter()
                .find_map(|c| c.strip_prefix("auth_token="))
                .map(|rest| rest.split(';').next().unwrap_or(""));
            match value {
                None => Ok(None),
                Some(v) if v.len() == 64 && v.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) => {
                    Ok(Some(AuthToken(v.to_owned())))
                }
                Some(_) => Err(Error::Protocol("login: malformed auth_token".into())),
            }
        }
        401 | 403 => Err(Error::LoginRefused),
        s => Err(Error::Protocol(format!("login: HTTP {s}"))),
    }
}
