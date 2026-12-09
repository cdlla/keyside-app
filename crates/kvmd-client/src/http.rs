//! Minimal HTTPS/1.1 request over a pinned TLS connection.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::StreamExt;
use http::{Method, header};
use http_body_util::{BodyExt, Full, StreamBody};
use hyper::body::Bytes;
use hyper_util::rt::TokioIo;
use tokio::sync::oneshot;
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
        read_reply(resp, false).await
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

/// `POST` of a streamed `body` of exactly `len` bytes on a fresh connection, with `Content-Length: len`.
/// Connecting is bounded by `EXCHANGE_TIMEOUT`; once the whole body is sent, the reply by `reply_timeout`. An error
/// from `body` fails the upload with `Error::LocalFile` carrying its message.
pub async fn https_upload<S>(
    ep: &Endpoint,
    pin: &Fingerprint,
    path: &str,
    headers: &[(&str, &str)],
    body: S,
    len: u64,
    reply_timeout: Duration,
) -> Result<HttpReply, Error>
where
    S: futures_util::Stream<Item = Result<hyper::body::Frame<Bytes>, std::io::Error>> + Send + 'static,
{
    let setup = async {
        let tls = connect_pinned(ep, pin).await?;
        hyper::client::conn::http1::handshake::<_, UploadBody>(TokioIo::new(tls))
            .await
            .map_err(|e| Error::Unreachable(e.to_string()))
    };
    let (mut sender, conn) =
        timeout(EXCHANGE_TIMEOUT, setup).await.map_err(|_| Error::Unreachable("timed out".into()))??;
    // Dropping this future (a cancelled upload) must drop the connection, not leave it sending in the background.
    let _conn = AbortOnDrop(tokio::spawn(async move {
        let _ = conn.await;
    }));

    // Fires once the last byte has been handed to the connection; dropped unsent when the body fails. Counted
    // here, since hyper may drop the body after `len` bytes without polling it to its end.
    let (sent_tx, mut sent_rx) = oneshot::channel::<()>();
    let mut sent_tx = Some(sent_tx);
    let mut fire = move || {
        if let Some(tx) = sent_tx.take() {
            let _ = tx.send(());
        }
    };
    if len == 0 {
        fire();
    }
    // hyper reports a body error only as "error from user's Body stream"; its message is kept here.
    let body_error: Arc<Mutex<Option<String>>> = Arc::default();
    let seen_error = body_error.clone();
    let mut count = 0u64;
    let body = body.map(move |item| {
        match &item {
            Ok(f) => {
                if let Some(data) = f.data_ref() {
                    count += data.len() as u64;
                    if count >= len {
                        fire();
                    }
                }
            }
            Err(e) => *seen_error.lock().unwrap() = Some(e.to_string()),
        }
        item
    });
    let body: UploadBody = StreamBody::new(body).boxed_unsync();

    let mut req = hyper::Request::builder()
        .method(Method::POST)
        .uri(path)
        .header(header::HOST, ep.authority())
        .header(header::CONNECTION, "close")
        .header(header::CONTENT_LENGTH, len);
    for (k, v) in headers {
        req = req.header(*k, *v);
    }
    let req = req.body(body).map_err(proto)?;
    let response = sender.send_request(req);
    tokio::pin!(response);
    // kvmd may answer before taking the whole body (a refusal); otherwise the reply waits until it is all sent.
    let early = tokio::select! {
        r = &mut response => Some(r),
        Ok(()) = &mut sent_rx => None,
    };
    let reply = async {
        let resp = match early {
            Some(r) => r,
            None => response.await,
        }
        .map_err(|e| match body_error.lock().unwrap().take() {
            Some(msg) => Error::LocalFile(msg),
            None => Error::Unreachable(e.to_string()),
        })?;
        read_reply(resp, true).await
    };
    timeout(reply_timeout, reply).await.map_err(|_| Error::Unreachable("timed out".into()))?
}

/// The request body type of `https_upload`.
type UploadBody = http_body_util::combinators::UnsyncBoxBody<Bytes, std::io::Error>;

/// Aborts a spawned task when dropped.
struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Reads a response into an `HttpReply` (body at most `MAX_BODY`). With `keep_partial`, a body that breaks off
/// (the server closed the connection while the request body was still being written) keeps what arrived.
async fn read_reply(resp: hyper::Response<hyper::body::Incoming>, keep_partial: bool) -> Result<HttpReply, Error> {
    let status = resp.status().as_u16();
    let set_cookies =
        resp.headers().get_all(header::SET_COOKIE).iter().filter_map(|v| v.to_str().ok().map(str::to_owned)).collect();
    let mut body = resp.into_body();
    let mut out = Vec::new();
    while let Some(frame) = body.frame().await {
        let frame = match frame {
            Ok(f) => f,
            Err(_) if keep_partial => break,
            Err(e) => return Err(Error::Unreachable(e.to_string())),
        };
        if let Some(data) = frame.data_ref() {
            if out.len() + data.len() > MAX_BODY {
                return Err(Error::Protocol("response body too large".into()));
            }
            out.extend_from_slice(data);
        }
    }
    Ok(HttpReply { status, set_cookies, body: out })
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
