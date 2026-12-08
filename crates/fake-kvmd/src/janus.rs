//! Fake Janus signalling for `janus.plugin.ustreamer` (`/janus/ws`). Canned offer, no media.

use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::extract::ws::{Message, WebSocket};
use serde_json::{Value, json};

const PLUGIN: &str = "janus.plugin.ustreamer";
// Error codes mirror janus-gateway's `apierror.h`.
const ERR_UNKNOWN_REQUEST: u32 = 453;
const ERR_JSON: u32 = 454;
const ERR_MISSING_ELEMENT: u32 = 456;
const ERR_SESSION_NOT_FOUND: u32 = 458;
const ERR_HANDLE_NOT_FOUND: u32 = 459;
const ERR_PLUGIN_NOT_FOUND: u32 = 460;
const ERR_PLUGIN_ATTACH: u32 = 461;

const STUN: &str = "stun:stun.l.google.com:19302";

/// Error injection and feature switches for the fake Janus.
#[derive(Clone, Debug, Default)]
pub struct JanusOptions {
    /// Answer `attach` with a Janus-level error.
    pub fail_attach: bool,
    /// Report `features.audio` and add an Opus m-line to the canned offer.
    pub audio: bool,
    /// Acknowledge `watch` but never send the offer.
    pub stall_watch: bool,
    /// Accept the upgrade without selecting the `janus-protocol` subprotocol.
    pub no_subprotocol: bool,
}

/// What the fake Janus records and the options it serves with.
#[derive(Default)]
pub(crate) struct JanusState {
    pub opts: JanusOptions,
    pub offer_sdp: Option<String>,
    pub requests: Mutex<Vec<Value>>,
    pub sessions: AtomicUsize,
    pub key_requests: AtomicUsize,
    pub ids: AtomicUsize,
}

struct SessionGuard<'a>(&'a JanusState);

impl Drop for SessionGuard<'_> {
    fn drop(&mut self) {
        self.0.sessions.fetch_sub(1, Ordering::SeqCst);
    }
}

fn canned_offer(audio: bool) -> String {
    let mut sdp = String::from(
        "v=0\r\no=- 1 1 IN IP4 127.0.0.1\r\ns=PiKVM Fake\r\nt=0 0\r\na=group:BUNDLE 0\r\n\
         m=video 9 UDP/TLS/RTP/SAVPF 96\r\nc=IN IP4 0.0.0.0\r\na=mid:0\r\na=sendonly\r\na=rtcp-mux\r\n\
         a=ice-ufrag:fakeufrag\r\na=ice-pwd:fakeicepwdfakeicepwdfake\r\n\
         a=fingerprint:sha-256 00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF\r\n\
         a=setup:actpass\r\na=rtpmap:96 H264/90000\r\n\
         a=fmtp:96 profile-level-id=42E01F;packetization-mode=1\r\n\
         a=rtcp-fb:96 nack\r\na=rtcp-fb:96 nack pli\r\na=rtcp-fb:96 ccm fir\r\na=rtcp-fb:96 goog-remb\r\n",
    );
    if audio {
        sdp.push_str(
            "m=audio 9 UDP/TLS/RTP/SAVPF 111\r\nc=IN IP4 0.0.0.0\r\na=mid:1\r\na=sendonly\r\na=rtcp-mux\r\n\
             a=ice-ufrag:fakeufrag\r\na=ice-pwd:fakeicepwdfakeicepwdfake\r\n\
             a=fingerprint:sha-256 00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF\r\n\
             a=setup:actpass\r\na=rtpmap:111 OPUS/48000/2\r\na=fmtp:111 minptime=10;useinbandfec=1\r\n",
        );
    }
    sdp
}

fn plugin_event(tx: &str, s: u64, h: u64, data: Value, jsep: Option<Value>) -> Value {
    let mut v = json!({
        "janus": "event", "session_id": s, "sender": h, "transaction": tx,
        "plugindata": {"plugin": PLUGIN, "data": data},
    });
    if let Some(j) = jsep {
        v["jsep"] = j;
    }
    v
}

fn plugin_error(tx: &str, s: u64, h: u64, code: u32, text: &str) -> Value {
    plugin_event(tx, s, h, json!({"ustreamer": "event", "error_code": code, "error": text}), None)
}

fn status(name: &str) -> Value {
    json!({"ustreamer": "event", "result": {"status": name}})
}

fn janus_error(tx: &str, code: u32, reason: &str) -> Value {
    let mut v = json!({"janus": "error", "error": {"code": code, "reason": reason}});
    if !tx.is_empty() {
        v["transaction"] = json!(tx);
    }
    v
}

/// Per-socket protocol state.
#[derive(Default)]
struct Conn {
    session: Option<u64>,
    handle: Option<u64>,
    destroyed: bool,
    watched: bool,
}

impl Conn {
    /// The session in the request must be the live one.
    fn check_session(&self, req: &Value, tx: &str) -> Result<u64, Value> {
        match (self.session, req["session_id"].as_u64()) {
            (Some(s), Some(r)) if s == r && !self.destroyed => Ok(s),
            _ => Err(janus_error(tx, ERR_SESSION_NOT_FOUND, "No such session")),
        }
    }

    fn check_handle(&self, req: &Value, tx: &str) -> Result<u64, Value> {
        match (self.handle, req["handle_id"].as_u64()) {
            (Some(h), Some(r)) if h == r => Ok(h),
            _ => Err(janus_error(tx, ERR_HANDLE_NOT_FOUND, "No such handle")),
        }
    }
}

fn handle_request(st: &JanusState, c: &mut Conn, req: &Value) -> Vec<Value> {
    let tx = req["transaction"].as_str().unwrap_or("").to_string();
    let Some(kind) = req["janus"].as_str() else {
        return vec![janus_error(&tx, ERR_MISSING_ELEMENT, "Missing mandatory element (janus)")];
    };
    if tx.is_empty() {
        return vec![janus_error("", ERR_MISSING_ELEMENT, "Missing mandatory element (transaction)")];
    }
    if c.destroyed {
        return vec![janus_error(&tx, ERR_SESSION_NOT_FOUND, "Session was destroyed")];
    }
    let mut out = Vec::new();
    let res: Result<(), Value> = (|| {
        match kind {
            "create" => {
                let s = 1000 + st.ids.fetch_add(1, Ordering::SeqCst) as u64;
                c.session = Some(s);
                out.push(json!({"janus": "success", "transaction": tx, "data": {"id": s}}));
            }
            "attach" => {
                let s = c.check_session(req, &tx)?;
                if req["plugin"] != PLUGIN {
                    return Err(janus_error(&tx, ERR_PLUGIN_NOT_FOUND, "No such plugin"));
                }
                if st.opts.fail_attach {
                    return Err(janus_error(&tx, ERR_PLUGIN_ATTACH, "Couldn't attach to plugin (fake)"));
                }
                let h = 2000 + st.ids.fetch_add(1, Ordering::SeqCst) as u64;
                c.handle = Some(h);
                out.push(json!({"janus": "success", "session_id": s, "transaction": tx, "data": {"id": h}}));
            }
            "keepalive" => {
                let s = c.check_session(req, &tx)?;
                out.push(json!({"janus": "ack", "session_id": s, "transaction": tx}));
            }
            "trickle" => {
                let s = c.check_session(req, &tx)?;
                c.check_handle(req, &tx)?;
                out.push(json!({"janus": "ack", "session_id": s, "transaction": tx}));
            }
            "message" => {
                let s = c.check_session(req, &tx)?;
                let h = c.check_handle(req, &tx)?;
                out.push(json!({"janus": "ack", "session_id": s, "transaction": tx}));
                plugin_request(st, c, req, &tx, (s, h), &mut out);
            }
            "hangup" => {
                let s = c.check_session(req, &tx)?;
                c.check_handle(req, &tx)?;
                c.watched = false;
                out.push(json!({"janus": "success", "session_id": s, "transaction": tx}));
            }
            "detach" => {
                let s = c.check_session(req, &tx)?;
                c.check_handle(req, &tx)?;
                c.handle = None;
                c.watched = false;
                out.push(json!({"janus": "success", "session_id": s, "transaction": tx}));
            }
            "destroy" => {
                let s = c.check_session(req, &tx)?;
                c.destroyed = true;
                out.push(json!({"janus": "success", "session_id": s, "transaction": tx}));
            }
            _ => return Err(janus_error(&tx, ERR_UNKNOWN_REQUEST, "Unknown request")),
        }
        Ok(())
    })();
    match res {
        Ok(()) => out,
        Err(e) => vec![e],
    }
}

fn plugin_request(st: &JanusState, c: &mut Conn, req: &Value, tx: &str, (s, h): (u64, u64), out: &mut Vec<Value>) {
    match req["body"]["request"].as_str().unwrap_or("") {
        "features" => out.push(plugin_event(
            tx,
            s,
            h,
            json!({"ustreamer": "event", "result": {"status": "features", "features": {
                "audio": st.opts.audio, "mic": false, "camera": {"enabled": false}, "ice": {"url": STUN},
            }}}),
            None,
        )),
        "watch" if st.opts.stall_watch => {}
        "watch" => {
            c.watched = true;
            let sdp = st.offer_sdp.clone().unwrap_or_else(|| canned_offer(st.opts.audio));
            out.push(plugin_event(tx, s, h, status("started"), Some(json!({"type": "offer", "sdp": sdp}))));
        }
        "start" => {
            if !c.watched {
                out.push(plugin_error(tx, s, h, 400, "start without watch"));
            } else if req["jsep"]["type"] != "answer" || !req["jsep"]["sdp"].is_string() {
                out.push(plugin_error(tx, s, h, 400, "start needs an answer jsep"));
            } else {
                out.push(plugin_event(tx, s, h, status("started"), None));
                let trickle =
                    |cand: Value| json!({"janus": "trickle", "session_id": s, "sender": h, "candidate": cand});
                out.push(trickle(json!({
                    "candidate": "candidate:1 1 udp 2130706431 127.0.0.1 9 typ host",
                    "sdpMid": "0", "sdpMLineIndex": 0,
                })));
                out.push(trickle(json!({"completed": true})));
                // Unsolicited, no transaction: clients must tolerate these.
                out.push(json!({"janus": "webrtcup", "session_id": s, "sender": h}));
            }
        }
        "key_required" => {
            st.key_requests.fetch_add(1, Ordering::SeqCst);
        }
        "stop" => {}
        _ => out.push(plugin_error(tx, s, h, 405, "Unsupported request")),
    }
}

/// Serves one `/janus/ws` socket until it closes.
pub(crate) async fn serve(mut socket: WebSocket, st: &JanusState) {
    st.sessions.fetch_add(1, Ordering::SeqCst);
    let _guard = SessionGuard(st);
    let mut conn = Conn::default();
    while let Some(Ok(msg)) = socket.recv().await {
        let text = match msg {
            Message::Text(t) => t,
            Message::Close(_) => return,
            _ => continue,
        };
        let out = match serde_json::from_str::<Value>(text.as_str()) {
            Ok(req) => {
                st.requests.lock().unwrap().push(req.clone());
                handle_request(st, &mut conn, &req)
            }
            Err(_) => vec![janus_error("", ERR_JSON, "JSON error: not valid JSON")],
        };
        for v in out {
            if socket.send(Message::text(v.to_string())).await.is_err() {
                return;
            }
        }
    }
}
