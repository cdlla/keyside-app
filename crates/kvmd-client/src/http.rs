//! Minimal HTTPS/1.1 request over a pinned TLS connection.

use std::time::Duration;

use http::{Method, header};
use http_body_util::{BodyExt, Full};
use hyper::body::Bytes;
use hyper_util::rt::TokioIo;
use tokio::time::timeout;

use crate::Error;
use crate::tls::{EXCHANGE_TIMEOUT, Endpoint, Fingerprint, connect_pinned};

/// Responses larger than this are refused.
const MAX_BODY: usize = 64 * 1024;

#[derive(Clone)]
pub struct HttpReply {
    pub status: u16,
    pub set_cookies: Vec<String>,
    pub body: Vec<u8>,
}

/// `Set-Cookie` carries the auth token and the body may echo credentials, so neither is printed.
impl std::fmt::Debug for HttpReply {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HttpReply")
            .field("status", &self.status)
            .field("set_cookies", &format_args!("[{} redacted]", self.set_cookies.len()))
            .field("body_len", &self.body.len())
            .finish()
    }
}

fn proto(e: impl std::fmt::Display) -> Error {
    Error::Protocol(e.to_string())
}

/// One request on a fresh connection (`Connection: close`). The connection is pinned to `pin`.
pub async fn https_request(
    ep: &Endpoint,
    pin: &Fingerprint,
    method: Method,
    path: &str,
    headers: &[(&str, &str)],
    body: Vec<u8>,
) -> Result<HttpReply, Error> {
    https_request_timeout(ep, pin, method, path, headers, body, EXCHANGE_TIMEOUT).await
}

/// `https_request` with the whole exchange (after connecting) bounded by `limit` instead of `EXCHANGE_TIMEOUT`.
pub async fn https_request_timeout(
    ep: &Endpoint,
    pin: &Fingerprint,
    method: Method,
    path: &str,
    headers: &[(&str, &str)],
    body: Vec<u8>,
    limit: Duration,
) -> Result<HttpReply, Error> {
    let tls = connect_pinned(ep, pin).await?;
    let exchange = async {
        let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(tls))
            .await
            .map_err(|e| Error::Unreachable(e.to_string()))?;
        tokio::spawn(async move {
            let _ = conn.await;
        });
        let mut req = hyper::Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, ep.authority())
            .header(header::CONNECTION, "close");
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        let req = req.body(Full::new(Bytes::from(body))).map_err(proto)?;
        let resp = sender.send_request(req).await.map_err(|e| Error::Unreachable(e.to_string()))?;
        let status = resp.status().as_u16();
        let set_cookies = resp
            .headers()
            .get_all(header::SET_COOKIE)
            .iter()
            .filter_map(|v| v.to_str().ok().map(str::to_owned))
            .collect();
        let mut body = resp.into_body();
        let mut out = Vec::new();
        while let Some(frame) = body.frame().await {
            let frame = frame.map_err(|e| Error::Unreachable(e.to_string()))?;
            if let Some(data) = frame.data_ref() {
                if out.len() + data.len() > MAX_BODY {
                    return Err(Error::Protocol("response body too large".into()));
                }
                out.extend_from_slice(data);
            }
        }
        Ok(HttpReply { status, set_cookies, body: out })
    };
    timeout(limit, exchange).await.map_err(|_| Error::Unreachable("timed out".into()))?
}

/// GET on a fresh connection whose body is returned unread and unlimited, for long-lived streams.
/// Only the response headers are read under `EXCHANGE_TIMEOUT`. The connection closes when the body is dropped.
pub async fn https_stream(
    ep: &Endpoint,
    pin: &Fingerprint,
    path: &str,
    headers: &[(&str, &str)],
) -> Result<(u16, header::HeaderMap, hyper::body::Incoming), Error> {
    let tls = connect_pinned(ep, pin).await?;
    let exchange = async {
        let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(tls))
            .await
            .map_err(|e| Error::Unreachable(e.to_string()))?;
        tokio::spawn(async move {
            let _ = conn.await;
        });
        let mut req = hyper::Request::builder()
            .method(Method::GET)
            .uri(path)
            .header(header::HOST, ep.authority())
            .header(header::CONNECTION, "close");
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        let req = req.body(Full::new(Bytes::new())).map_err(proto)?;
        let resp = sender.send_request(req).await.map_err(|e| Error::Unreachable(e.to_string()))?;
        let (parts, body) = resp.into_parts();
        Ok((parts.status.as_u16(), parts.headers, body))
    };
    timeout(EXCHANGE_TIMEOUT, exchange).await.map_err(|_| Error::Unreachable("timed out".into()))?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_redacts_cookies_and_body() {
        let reply = HttpReply {
            status: 200,
            set_cookies: vec!["auth_token=SECRETTOKEN123; Path=/".into()],
            body: b"SECRETBODY".to_vec(),
        };
        let text = format!("{reply:?}");
        assert!(!text.contains("SECRETTOKEN123"), "{text}");
        assert!(!text.contains("SECRETBODY"), "{text}");
        assert!(text.contains("[1 redacted]") && text.contains("200"), "{text}");
    }
}
