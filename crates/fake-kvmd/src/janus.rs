//! Fake Janus signalling for `janus.plugin.ustreamer` (`/janus/ws`). Canned offer, no media.

use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::extract::ws::{Message, WebSocket};
use serde_json::{Value, json};

const PLUGIN: &str = "janus.plugin.ustreamer";
const STUN: &str = "stun:stun.l.google.com:19302";

/// Error injection and feature switches for the fake Janus.
#[derive(Clone, Debug, Default)]
pub struct JanusOptions {
    /// Answer `attach` with a Janus-level error.
    pub fail_attach: bool,
    /// Report `features.audio` and add an Opus m-line to the canned offer.
    pub audio: bool,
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

/// Serves one `/janus/ws` socket until it closes.
pub(crate) async fn serve(mut socket: WebSocket, st: &JanusState) {
    st.sessions.fetch_add(1, Ordering::SeqCst);
    let _guard = SessionGuard(st);
    let (mut session, mut handle) = (0u64, 0u64);
    while let Some(Ok(msg)) = socket.recv().await {
        let text = match msg {
            Message::Text(t) => t,
            Message::Close(_) => return,
            _ => continue,
        };
        let Ok(req) = serde_json::from_str::<Value>(text.as_str()) else {
            continue;
        };
        st.requests.lock().unwrap().push(req.clone());
        let tx = req["transaction"].as_str().unwrap_or("").to_string();
        let ack = json!({"janus": "ack", "session_id": session, "transaction": tx});
        let mut out: Vec<Value> = Vec::new();
        match req["janus"].as_str().unwrap_or("") {
            "create" => {
                session = 1000 + st.ids.fetch_add(1, Ordering::SeqCst) as u64;
                out.push(json!({"janus": "success", "transaction": tx, "data": {"id": session}}));
            }
            "attach" if st.opts.fail_attach => out.push(json!({
                "janus": "error", "transaction": tx, "session_id": session,
                "error": {"code": 450, "reason": "Plugin attach failed (fake)"},
            })),
            "attach" if req["plugin"] != PLUGIN => out.push(json!({
                "janus": "error", "transaction": tx, "session_id": session,
                "error": {"code": 451, "reason": "No such plugin"},
            })),
            "attach" => {
                handle = 2000 + st.ids.fetch_add(1, Ordering::SeqCst) as u64;
                out.push(json!({"janus": "success", "session_id": session, "transaction": tx, "data": {"id": handle}}));
            }
            "message" => {
                out.push(ack);
                match req["body"]["request"].as_str().unwrap_or("") {
                    "features" => out.push(plugin_event(
                        &tx,
                        session,
                        handle,
                        json!({"ustreamer": "event", "result": {"status": "features", "features": {
                            "audio": st.opts.audio, "mic": false, "camera": {"enabled": false}, "ice": {"url": STUN},
                        }}}),
                        None,
                    )),
                    "watch" => {
                        let sdp = st.offer_sdp.clone().unwrap_or_else(|| canned_offer(st.opts.audio));
                        out.push(plugin_event(
                            &tx,
                            session,
                            handle,
                            status("started"),
                            Some(json!({"type": "offer", "sdp": sdp})),
                        ));
                    }
                    "start" => {
                        out.push(plugin_event(&tx, session, handle, status("started"), None));
                        let trickle = |c: Value| json!({"janus": "trickle", "session_id": session, "sender": handle, "candidate": c});
                        out.push(trickle(json!({
                            "candidate": "candidate:1 1 udp 2130706431 127.0.0.1 9 typ host",
                            "sdpMid": "0", "sdpMLineIndex": 0,
                        })));
                        out.push(trickle(json!({"completed": true})));
                    }
                    "key_required" => {
                        st.key_requests.fetch_add(1, Ordering::SeqCst);
                    }
                    "stop" => {}
                    _ => out.push(plugin_error(&tx, session, handle, 405, "Unsupported request")),
                }
            }
            "trickle" | "keepalive" => out.push(ack),
            "hangup" | "detach" | "destroy" => {
                out.push(json!({"janus": "success", "session_id": session, "transaction": tx}));
            }
            _ => out.push(json!({
                "janus": "error", "transaction": tx,
                "error": {"code": 453, "reason": "Unknown request"},
            })),
        }
        for v in out {
            if socket.send(Message::text(v.to_string())).await.is_err() {
                return;
            }
        }
    }
}
