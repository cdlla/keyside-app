//! Pinned, authenticated websocket connect.

use tokio::net::TcpStream;
use tokio::time::timeout;
use tokio_rustls::client::TlsStream;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

use crate::Error;
use crate::auth::AuthToken;
use crate::tls::{EXCHANGE_TIMEOUT, Endpoint, Fingerprint, connect_pinned};

pub type WsStream = WebSocketStream<TlsStream<TcpStream>>;

/// Opens `wss://{ep}{path_and_query}` with the pinned certificate and optional auth cookie.
/// An upgrade answered 401/403 is `AuthRequired`; any other non-101 is `Protocol`.
pub async fn connect_ws(
    ep: &Endpoint,
    pin: &Fingerprint,
    path_and_query: &str,
    token: Option<&AuthToken>,
) -> Result<WsStream, Error> {
    use tokio_tungstenite::tungstenite::Error as WsErr;
    let exchange = async {
        let tls = connect_pinned(ep, pin).await?;
        let mut req = format!("wss://{}{}", ep.authority(), path_and_query)
            .into_client_request()
            .map_err(|e| Error::Protocol(e.to_string()))?;
        if let Some(t) = token {
            let v = t.cookie_header().parse().map_err(|_| Error::Protocol("bad cookie".into()))?;
            req.headers_mut().insert("Cookie", v);
        }
        match tokio_tungstenite::client_async(req, tls).await {
            Ok((ws, _)) => Ok(ws),
            Err(WsErr::Http(resp)) => match resp.status().as_u16() {
                401 | 403 => Err(Error::AuthRequired),
                s => Err(Error::Protocol(format!("websocket upgrade: HTTP {s}"))),
            },
            Err(WsErr::Io(e)) => Err(Error::Unreachable(e.to_string())),
            Err(e) => Err(Error::Protocol(e.to_string())),
        }
    };
    timeout(EXCHANGE_TIMEOUT, exchange)
        .await
        .map_err(|_| Error::Unreachable("timed out".into()))?
}
