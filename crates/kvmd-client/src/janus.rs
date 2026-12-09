//! Janus (`janus.plugin.ustreamer`) signalling leg of WebRTC H.264. Only exchanges SDP and
//! candidates; media is handled by the caller.

use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::time::{MissedTickBehavior, interval, timeout};
use tokio_tungstenite::tungstenite::Message;

use crate::Error;
use crate::auth::AuthToken;
use crate::timing::Timing;
use crate::tls::{EXCHANGE_TIMEOUT, Endpoint, Fingerprint};
use crate::ws::{WsStream, connect_ws_protocol};

const PLUGIN: &str = "janus.plugin.ustreamer";
const TEARDOWN_TIMEOUT: Duration = Duration::from_secs(1);
/// A peer that stops reading must not wedge the loop.
const SEND_TIMEOUT: Duration = Duration::from_secs(1);

/// What the caller tells the signalling task.
#[derive(Debug)]
pub enum WebRtcCtl {
    /// The local SDP answer.
    Answer(String),
    /// A local ICE candidate.
    Candidate { mline: u32, candidate: String },
    /// Local ICE gathering finished.
    CandidatesDone,
    /// Ask the device for a keyframe.
    KeyRequired,
    /// The caller gave up; ends the task with `Error::Unreachable(reason)`.
    Failed(String),
}

/// What the device has, from the Janus `features` reply.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AvFeatures {
    /// Target sound (HDMI capture).
    pub audio: bool,
    /// A microphone to the target (USB audio gadget).
    pub mic: bool,
}

/// What the client wants from a WebRTC leg, or what it sent in `watch`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AvRequest {
    pub audio: bool,
    pub mic: bool,
}

/// The `watch` flags for `want` on a device that `has` these features: each wanted only when present.
/// ustreamer ANDs these with its own probes too; doing it here keeps `sent` truthful.
pub fn watch_request(want: AvRequest, has: AvFeatures) -> AvRequest {
    AvRequest { audio: want.audio && has.audio, mic: want.mic && has.mic }
}

/// What the signalling task tells the caller.
#[derive(Debug, PartialEq)]
pub enum WebRtcEvent {
    /// The device's SDP offer, the STUN server to use, what the device has and what the offer carries (a flag
    /// in `sent` is true only when it was asked for and the offer has an audio section).
    Offer { sdp: String, stun: Option<String>, features: AvFeatures, sent: AvRequest },
    /// A remote ICE candidate.
    Candidate { mline: u32, candidate: String },
    /// The device accepted the answer.
    Started,
}

/// The STUN server a WebRTC leg to `host` should use: none when `host` is on the local network or a VPN (a
/// private, CGNAT, link-local or loopback IP literal, an IPv6 ULA, or a `.local` name), where host candidates
/// suffice and resolving the server would only delay ICE; otherwise the one the device `offered`.
pub fn stun_for(host: &str, offered: Option<String>) -> Option<String> {
    use std::net::{IpAddr, Ipv4Addr};
    fn local_v4(ip: Ipv4Addr) -> bool {
        let [a, b, ..] = ip.octets();
        ip.is_private() || ip.is_loopback() || ip.is_link_local() || (a == 100 && b & 0xc0 == 64)
    }
    let host = host.trim_start_matches('[').trim_end_matches(']');
    let host = host.split('%').next().unwrap_or(host);
    let local = match host.parse::<IpAddr>() {
        Ok(IpAddr::V4(ip)) => local_v4(ip),
        Ok(IpAddr::V6(ip)) => {
            let first = ip.segments()[0];
            ip.is_loopback()
                || first & 0xfe00 == 0xfc00
                || first & 0xffc0 == 0xfe80
                || ip.to_ipv4_mapped().is_some_and(local_v4)
        }
        Err(_) => host.trim_end_matches('.').to_ascii_lowercase().ends_with(".local"),
    };
    if local && offered.is_some() {
        tracing::debug!("not using the STUN server for {host}: a local address");
        return None;
    }
    offered
}

fn connection_failed() -> Error {
    Error::Unreachable("connection failed".into())
}

fn random_u64() -> u64 {
    RandomState::new().build_hasher().finish()
}

fn random_id(len: usize) -> String {
    const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
    (0..len).map(|_| ALPHABET[(random_u64() % ALPHABET.len() as u64) as usize] as char).collect()
}

struct Janus {
    ws: WsStream,
    session: u64,
    handle: u64,
}

impl Janus {
    async fn send(&mut self, v: Value) -> Result<(), Error> {
        match timeout(SEND_TIMEOUT, self.ws.send(Message::text(v.to_string()))).await {
            Ok(r) => r.map_err(|e| Error::Unreachable(e.to_string())),
            Err(_) => Err(connection_failed()),
        }
    }

    /// Next JSON frame; `None` when the socket is closed.
    async fn recv(&mut self) -> Result<Option<Value>, Error> {
        loop {
            match self.ws.next().await {
                None | Some(Ok(Message::Close(_))) => return Ok(None),
                Some(Err(e)) => return Err(Error::Unreachable(e.to_string())),
                Some(Ok(Message::Text(t))) => {
                    if let Ok(v) = serde_json::from_str::<Value>(t.as_str()) {
                        return Ok(Some(v));
                    }
                }
                Some(Ok(_)) => {}
            }
        }
    }

    fn ids(&self, mut v: Value) -> Value {
        v["session_id"] = json!(self.session);
        v["handle_id"] = json!(self.handle);
        v["transaction"] = json!(random_id(12));
        v
    }

    async fn plugin_message(&mut self, body: Value, jsep: Option<Value>) -> Result<String, Error> {
        let mut v = self.ids(json!({"janus": "message", "body": body}));
        if let Some(j) = jsep {
            v["jsep"] = j;
        }
        let tx = v["transaction"].as_str().unwrap_or_default().to_string();
        self.send(v).await?;
        Ok(tx)
    }
}

/// A Janus-level error or a plugin error event.
fn error_of(v: &Value) -> Option<String> {
    if v["janus"] == "error" {
        return Some(v["error"]["reason"].as_str().unwrap_or("janus error").to_string());
    }
    let data = &v["plugindata"]["data"];
    data["error_code"].as_u64().map(|c| format!("plugin error {c}"))
}

/// Sends `req` (given a fresh transaction) and waits for the reply with that transaction: the `success`
/// for session-level requests, the plugin `event` for `want_event`. Unrelated frames are skipped.
async fn request(j: &mut Janus, mut req: Value, want_event: bool) -> Result<Value, Error> {
    let tx = random_id(12);
    req["transaction"] = json!(tx);
    j.send(req).await?;
    let exchange = async {
        loop {
            let Some(v) = j.recv().await? else { return Err(connection_failed()) };
            if v["transaction"] != tx {
                continue;
            }
            if error_of(&v).is_some() {
                return Err(connection_failed());
            }
            match v["janus"].as_str() {
                Some("success") => return Ok(v),
                Some("event") if want_event => return Ok(v),
                _ => {}
            }
        }
    };
    timeout(EXCHANGE_TIMEOUT, exchange).await.map_err(|_| connection_failed())?
}

struct Offer {
    sdp: String,
    stun: Option<String>,
    features: AvFeatures,
    sent: AvRequest,
}

/// create, attach, features, watch: ends with the device's offer.
async fn open(j: &mut Janus, want: AvRequest) -> Result<Offer, Error> {
    let v = request(j, json!({"janus": "create"}), false).await?;
    j.session = v["data"]["id"].as_u64().ok_or_else(connection_failed)?;
    let attach = json!({"janus": "attach", "plugin": PLUGIN, "opaque_id": format!("oid-{}", random_id(12)),
                        "session_id": j.session});
    let v = request(j, attach, false).await?;
    j.handle = v["data"]["id"].as_u64().ok_or_else(connection_failed)?;

    let req = j.ids(json!({"janus": "message", "body": {"request": "features"}}));
    let v = request(j, req, true).await?;
    let features = &v["plugindata"]["data"]["result"]["features"];
    let stun = features["ice"]["url"].as_str().map(str::to_string);
    let features = AvFeatures {
        audio: features["audio"].as_bool().unwrap_or(false),
        mic: features["mic"].as_bool().unwrap_or(false),
    };
    let asked = watch_request(want, features);

    let body = json!({"request": "watch",
                      "params": {"orientation": 0, "audio": asked.audio, "mic": asked.mic, "camera": false}});
    let req = j.ids(json!({"janus": "message", "body": body}));
    let v = request(j, req, true).await?;
    let sdp = match (v["jsep"]["type"].as_str(), v["jsep"]["sdp"].as_str()) {
        (Some("offer"), Some(sdp)) => sdp.to_string(),
        _ => return Err(connection_failed()),
    };
    let has_audio = sdp.contains("m=audio");
    let sent = AvRequest { audio: asked.audio && has_audio, mic: asked.mic && has_audio };
    Ok(Offer { sdp, stun, features, sent })
}

/// Best effort: stop, hangup, detach, destroy, then close the socket.
async fn teardown(mut j: Janus) {
    let _ = timeout(TEARDOWN_TIMEOUT, async {
        let _ = j.plugin_message(json!({"request": "stop"}), None).await;
        for kind in ["hangup", "detach", "destroy"] {
            let v = j.ids(json!({"janus": kind}));
            if j.send(v).await.is_err() {
                return;
            }
        }
        let _ = j.ws.close(None).await;
        // Read until the server closes: dropping the socket with unread replies would reset the
        // connection and could discard the requests above.
        while let Ok(Some(_)) = j.recv().await {}
    })
    .await;
}

/// Resolves when `ctl` closes (`Ok`) or delivers `Failed` (`Err`); other messages are dropped.
async fn until_stop(ctl: &mut UnboundedReceiver<WebRtcCtl>) -> Result<(), Error> {
    loop {
        match ctl.recv().await {
            None => return Ok(()),
            Some(WebRtcCtl::Failed(reason)) => return Err(Error::Unreachable(reason)),
            Some(_) => {}
        }
    }
}

/// Runs the Janus signalling of spec 4.2 until `ctl` closes (`Ok`), the caller reports `Failed`, or the
/// device or socket fails. `want` asks for sound and a microphone; each is used only when the device has it.
pub async fn run_webrtc(
    ep: &Endpoint,
    pin: &Fingerprint,
    token: Option<&AuthToken>,
    timing: Timing,
    want: AvRequest,
    ctl: &mut UnboundedReceiver<WebRtcCtl>,
    on_event: &mut (dyn FnMut(WebRtcEvent) + Send),
) -> Result<(), Error> {
    // Setup races `ctl` so that stopping a leg never waits for a stalling server.
    let connect = connect_ws_protocol(ep, pin, "/janus/ws", token, Some("janus-protocol"));
    let ws = tokio::select! {
        r = connect => r?,
        r = until_stop(ctl) => return r,
    };
    let mut j = Janus { ws, session: 0, handle: 0 };
    let setup = tokio::select! {
        r = open(&mut j, want) => Ok(r),
        r = until_stop(ctl) => Err(r),
    };
    let offer = match setup {
        Ok(Ok(offer)) => offer,
        Ok(Err(e)) => return Err(e),
        Err(stopped) => {
            teardown(j).await;
            return stopped;
        }
    };
    on_event(WebRtcEvent::Offer { sdp: offer.sdp, stun: offer.stun, features: offer.features, sent: offer.sent });

    let result = signalling(&mut j, timing, ctl, on_event).await;
    teardown(j).await;
    result
}

async fn signalling(
    j: &mut Janus,
    timing: Timing,
    ctl: &mut UnboundedReceiver<WebRtcCtl>,
    on_event: &mut (dyn FnMut(WebRtcEvent) + Send),
) -> Result<(), Error> {
    let mut keepalive = interval(timing.janus_keepalive);
    keepalive.set_missed_tick_behavior(MissedTickBehavior::Delay);
    keepalive.tick().await;
    let mut start_tx: Option<String> = None;
    loop {
        tokio::select! {
            msg = ctl.recv() => {
                let Some(msg) = msg else { return Ok(()) };
                match msg {
                    WebRtcCtl::Answer(sdp) => {
                        let jsep = json!({"type": "answer", "sdp": sdp});
                        start_tx = Some(j.plugin_message(json!({"request": "start"}), Some(jsep)).await?);
                    }
                    WebRtcCtl::Candidate { mline, candidate } => {
                        let c = json!({"candidate": candidate, "sdpMid": mline.to_string(), "sdpMLineIndex": mline});
                        let v = j.ids(json!({"janus": "trickle", "candidate": c}));
                        j.send(v).await?;
                    }
                    WebRtcCtl::CandidatesDone => {
                        let v = j.ids(json!({"janus": "trickle", "candidate": {"completed": true}}));
                        j.send(v).await?;
                    }
                    WebRtcCtl::KeyRequired => {
                        j.plugin_message(json!({"request": "key_required"}), None).await?;
                    }
                    WebRtcCtl::Failed(reason) => return Err(Error::Unreachable(reason)),
                }
            }
            _ = keepalive.tick() => {
                let v = json!({"janus": "keepalive", "session_id": j.session, "transaction": random_id(12)});
                j.send(v).await?;
            }
            frame = j.recv() => {
                let Some(v) = frame? else { return Err(Error::Unreachable("connection closed".into())) };
                let handle = j.handle;
                let ours = |v: &Value| v["sender"].as_u64() == Some(handle);
                if let Some(reason) = error_of(&v) {
                    tracing::debug!("janus error: {reason}");
                    return Err(connection_failed());
                }
                match v["janus"].as_str() {
                    Some("trickle") => {
                        let c = &v["candidate"];
                        if let Some(candidate) = c["candidate"].as_str() {
                            let mline = c["sdpMLineIndex"].as_u64().unwrap_or(0) as u32;
                            on_event(WebRtcEvent::Candidate { mline, candidate: candidate.to_string() });
                        }
                    }
                    Some("event")
                        if start_tx.as_deref().is_some_and(|t| v["transaction"] == t)
                            && v["plugindata"]["data"]["result"]["status"] == "started" =>
                    {
                        start_tx = None;
                        on_event(WebRtcEvent::Started);
                        j.plugin_message(json!({"request": "key_required"}), None).await?;
                    }
                    // The media path is up now; a keyframe asked for before may have been sent into nothing.
                    Some("webrtcup") if ours(&v) => {
                        j.plugin_message(json!({"request": "key_required"}), None).await?;
                    }
                    Some(kind @ ("hangup" | "detached")) if ours(&v) => {
                        tracing::debug!("janus {kind}: {}", v["reason"]);
                        return Err(connection_failed());
                    }
                    // ack, media, slowlink, ...
                    _ => {}
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{AvFeatures, AvRequest, stun_for, watch_request};

    #[test]
    fn watch_request_ands_each_field() {
        let wants =
            [(false, false), (true, false), (false, true), (true, true)].map(|(audio, mic)| AvRequest { audio, mic });
        for has in [AvFeatures { audio: true, mic: false }, AvFeatures { audio: false, mic: true }] {
            for want in wants {
                let got = watch_request(want, has);
                assert_eq!(
                    got,
                    AvRequest { audio: want.audio && has.audio, mic: want.mic && has.mic },
                    "{want:?} {has:?}"
                );
            }
        }
        assert_eq!(
            watch_request(AvRequest { audio: true, mic: true }, AvFeatures { audio: true, mic: false }),
            AvRequest { audio: true, mic: false }
        );
        assert_eq!(
            watch_request(AvRequest { audio: true, mic: true }, AvFeatures { audio: false, mic: true }),
            AvRequest { audio: false, mic: true }
        );
    }

    #[test]
    fn stun_skipped_on_local_hosts() {
        let offered = || Some("stun:stun.l.google.com:19302".to_string());
        for host in [
            "10.1.2.3",
            "172.16.0.1",
            "172.31.255.254",
            "192.168.1.10",
            "100.64.0.1",
            "100.127.255.254",
            "169.254.1.1",
            "127.0.0.1",
            "::1",
            "[::1]",
            "fd12:3456::1",
            "fc00::1",
            "fe80::1",
            "fe80::1%en0",
            "::ffff:192.168.1.1",
            "pikvm.local",
            "PiKVM.Local.",
        ] {
            assert_eq!(stun_for(host, offered()), None, "{host}");
        }
    }

    #[test]
    fn stun_kept_on_other_hosts() {
        let offered = || Some("stun:stun.l.google.com:19302".to_string());
        for host in [
            "8.8.8.8",
            "172.32.0.1",
            "100.128.0.1",
            "100.63.255.255",
            "2001:db8::1",
            "pikvm.example.com",
            "localdomain",
        ] {
            assert_eq!(stun_for(host, offered()), offered(), "{host}");
        }
        assert_eq!(stun_for("8.8.8.8", None), None);
    }
}
