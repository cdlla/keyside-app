//! Fake Janus signalling for `janus.plugin.ustreamer` (`/janus/ws`). A canned offer, or with the `webrtc` feature
//! and `FakeOptions.webrtc_media` real media from `webrtcbin`.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use axum::extract::ws::{Message, WebSocket};
use serde_json::{Value, json};
use tokio::sync::broadcast;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use crate::annexb::AccessUnit;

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
    /// Report `features.audio` and add an Opus m-line to the offer (with real media, a 440 Hz tone).
    pub audio: bool,
    /// Report `features.mic` and accept a mic in the offer's audio section (with real media, decoded and counted).
    pub mic: bool,
    /// Acknowledge `watch` but never send the offer.
    pub stall_watch: bool,
    /// Accept the upgrade without selecting the `janus-protocol` subprotocol.
    pub no_subprotocol: bool,
}

/// What the real WebRTC sender needs from the server.
#[cfg_attr(not(feature = "webrtc"), allow(dead_code))]
pub(crate) struct MediaSource {
    pub aus: Arc<Vec<AccessUnit>>,
    pub fps: u32,
    /// The server-wide "static screen" switch.
    pub paused: Arc<AtomicBool>,
    /// Microphone buffers decoded from clients, across all sockets.
    pub mic_buffers: Arc<AtomicUsize>,
}

/// What a sending pipeline reports back to its socket.
#[cfg_attr(not(feature = "webrtc"), allow(dead_code))]
pub(crate) enum RtcEvent {
    Offer(String),
    Candidate { mline: u32, candidate: String },
    Completed,
    Up,
    Failed(String),
}

/// What the fake Janus records and the options it serves with.
pub(crate) struct JanusState {
    pub opts: JanusOptions,
    pub offer_sdp: Option<String>,
    /// `Some`: serve real media (the `webrtc` feature).
    pub media: Option<MediaSource>,
    pub requests: Mutex<Vec<Value>>,
    pub sessions: AtomicUsize,
    pub key_requests: AtomicUsize,
    pub ids: AtomicUsize,
    /// Asks every open socket to hang its handle up, as Janus does when the media path dies.
    pub hangups: broadcast::Sender<()>,
}

impl Default for JanusState {
    fn default() -> Self {
        JanusState {
            opts: JanusOptions::default(),
            offer_sdp: None,
            media: None,
            requests: Mutex::default(),
            sessions: AtomicUsize::default(),
            key_requests: AtomicUsize::default(),
            ids: AtomicUsize::default(),
            hangups: broadcast::channel(4).0,
        }
    }
}

struct SessionGuard<'a>(&'a JanusState);

impl Drop for SessionGuard<'_> {
    fn drop(&mut self) {
        self.0.sessions.fetch_sub(1, Ordering::SeqCst);
    }
}

const ICE_DTLS: &str = "a=ice-ufrag:fakeufrag\r\na=ice-pwd:fakeicepwdfakeicepwdfake\r\n\
     a=fingerprint:sha-256 00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF\r\n\
     a=setup:actpass\r\n";

/// The offer without real media. `audio`/`mic` are what the watch asked for, ANDed with the options; the audio
/// section mirrors ustreamer's sdp.c (mid `a`, Opus 111 stereo, direction from the plugin's side).
fn canned_offer(audio: bool, mic: bool) -> String {
    let with_audio = audio || mic;
    let bundle = if with_audio { "0 a" } else { "0" };
    let mut sdp = format!(
        "v=0\r\no=- 1 1 IN IP4 127.0.0.1\r\ns=PiKVM Fake\r\nt=0 0\r\na=group:BUNDLE {bundle}\r\n\
         m=video 9 UDP/TLS/RTP/SAVPF 96\r\nc=IN IP4 0.0.0.0\r\na=mid:0\r\na=sendonly\r\na=rtcp-mux\r\n\
         {ICE_DTLS}a=rtpmap:96 H264/90000\r\n\
         a=fmtp:96 profile-level-id=42E01F;packetization-mode=1\r\n\
         a=rtcp-fb:96 nack\r\na=rtcp-fb:96 nack pli\r\na=rtcp-fb:96 ccm fir\r\na=rtcp-fb:96 goog-remb\r\n",
    );
    if with_audio {
        let direction = match (audio, mic) {
            (true, true) => "sendrecv",
            (true, false) => "sendonly",
            _ => "recvonly",
        };
        sdp.push_str(&format!(
            "m=audio 9 UDP/TLS/RTP/SAVPF 111\r\nc=IN IP4 0.0.0.0\r\na=mid:a\r\na={direction}\r\na=rtcp-mux\r\n\
             {ICE_DTLS}a=rtpmap:111 OPUS/48000/2\r\na=fmtp:111 sprop-stereo=1\r\n",
        ));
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
struct Conn {
    session: Option<u64>,
    handle: Option<u64>,
    destroyed: bool,
    watched: bool,
    #[cfg_attr(not(feature = "webrtc"), allow(dead_code))]
    /// Where the sending pipeline reports to this socket.
    events: UnboundedSender<RtcEvent>,
    /// Transaction of the pending `watch`, answered when the offer is ready.
    watch_tx: String,
    /// `a=mid` of each m-line of the real offer.
    mids: Vec<String>,
    #[cfg(feature = "webrtc")]
    rtc: Option<crate::webrtc::Sender>,
}

impl Conn {
    fn new(events: UnboundedSender<RtcEvent>) -> Conn {
        Conn {
            session: None,
            handle: None,
            destroyed: false,
            watched: false,
            events,
            watch_tx: String::new(),
            mids: Vec::new(),
            #[cfg(feature = "webrtc")]
            rtc: None,
        }
    }

    /// Hands the answer to the real sender. False when there is none or it refuses the SDP.
    fn apply_answer(&mut self, sdp: &str) -> bool {
        #[cfg(feature = "webrtc")]
        if let Some(rtc) = &self.rtc {
            return rtc.set_answer(sdp).is_ok();
        }
        let _ = sdp;
        false
    }

    /// Stops the real media, if any.
    fn stop_media(&mut self) {
        #[cfg(feature = "webrtc")]
        {
            self.rtc = None;
        }
    }

    /// Janus frame for a pipeline event.
    fn frame_for(&mut self, ev: RtcEvent) -> Option<Value> {
        let (s, h) = (self.session?, self.handle?);
        let trickle = |cand: Value| json!({"janus": "trickle", "session_id": s, "sender": h, "candidate": cand});
        Some(match ev {
            RtcEvent::Offer(sdp) => {
                self.mids =
                    sdp.lines().filter_map(|l| l.strip_prefix("a=mid:")).map(|m| m.trim().to_string()).collect();
                plugin_event(&self.watch_tx, s, h, status("started"), Some(json!({"type": "offer", "sdp": sdp})))
            }
            RtcEvent::Candidate { mline, candidate } => {
                let mid = self.mids.get(mline as usize).cloned().unwrap_or_else(|| mline.to_string());
                trickle(json!({"candidate": candidate, "sdpMid": mid, "sdpMLineIndex": mline}))
            }
            RtcEvent::Completed => trickle(json!({"completed": true})),
            // Unsolicited, no transaction: clients must tolerate these.
            RtcEvent::Up => json!({"janus": "webrtcup", "session_id": s, "sender": h}),
            RtcEvent::Failed(e) => plugin_error(&self.watch_tx, s, h, 500, &e),
        })
    }
}

impl Conn {
    /// Janus's unsolicited `hangup` for the current handle, stopping its media.
    fn hangup(&mut self) -> Option<Value> {
        let (s, h) = (self.session?, self.handle?);
        self.watched = false;
        self.stop_media();
        Some(json!({"janus": "hangup", "session_id": s, "sender": h, "reason": "Close PC"}))
    }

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
                #[cfg(feature = "webrtc")]
                if let (Some(rtc), Some(cand)) = (&c.rtc, req["candidate"]["candidate"].as_str()) {
                    rtc.add_candidate(req["candidate"]["sdpMLineIndex"].as_u64().unwrap_or(0) as u32, cand);
                }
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
                c.stop_media();
                out.push(json!({"janus": "success", "session_id": s, "transaction": tx}));
            }
            "detach" => {
                let s = c.check_session(req, &tx)?;
                c.check_handle(req, &tx)?;
                c.handle = None;
                c.watched = false;
                c.stop_media();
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
                "audio": st.opts.audio, "mic": st.opts.mic, "camera": {"enabled": false}, "ice": {"url": STUN},
            }}}),
            None,
        )),
        "watch" if st.opts.stall_watch => {}
        "watch" => {
            c.watched = true;
            // ustreamer ANDs each flag with its probe; a missing flag means the probe alone. Computed once here
            // for both the canned and the real offer.
            let params = &req["body"]["params"];
            let audio = params["audio"].as_bool().unwrap_or(true) && st.opts.audio;
            let mic = params["mic"].as_bool().unwrap_or(true) && st.opts.mic;
            #[cfg(feature = "webrtc")]
            if let Some(media) = &st.media {
                c.stop_media();
                match crate::webrtc::Sender::start(media, (audio, mic), c.events.clone()) {
                    // The offer arrives as an event once `webrtcbin` has made it.
                    Ok(sender) => {
                        c.rtc = Some(sender);
                        c.watch_tx = tx.to_string();
                    }
                    Err(e) => {
                        c.watched = false;
                        out.push(plugin_error(tx, s, h, 500, &format!("{e:#}")));
                    }
                }
                return;
            }
            let sdp = st.offer_sdp.clone().unwrap_or_else(|| canned_offer(audio, mic));
            out.push(plugin_event(tx, s, h, status("started"), Some(json!({"type": "offer", "sdp": sdp}))));
        }
        "start" => {
            if !c.watched {
                out.push(plugin_error(tx, s, h, 400, "start without watch"));
            } else if req["jsep"]["type"] != "answer" || !req["jsep"]["sdp"].is_string() {
                out.push(plugin_error(tx, s, h, 400, "start needs an answer jsep"));
            } else if c.apply_answer(req["jsep"]["sdp"].as_str().unwrap_or("")) {
                out.push(plugin_event(tx, s, h, status("started"), None));
            } else if st.media.is_some() {
                out.push(plugin_error(tx, s, h, 400, "answer rejected"));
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
            #[cfg(feature = "webrtc")]
            if let Some(rtc) = &c.rtc {
                rtc.request_key();
            }
        }
        "stop" => {}
        _ => out.push(plugin_error(tx, s, h, 405, "Unsupported request")),
    }
}

/// Serves one `/janus/ws` socket until it closes.
pub(crate) async fn serve(mut socket: WebSocket, st: &JanusState) {
    st.sessions.fetch_add(1, Ordering::SeqCst);
    let _guard = SessionGuard(st);
    let (events_tx, mut events): (_, UnboundedReceiver<RtcEvent>) = unbounded_channel();
    let mut conn = Conn::new(events_tx);
    let mut hangups = st.hangups.subscribe();
    loop {
        let out = tokio::select! {
            msg = socket.recv() => {
                let text = match msg {
                    Some(Ok(Message::Text(t))) => t,
                    Some(Ok(Message::Close(_)) | Err(_)) | None => return,
                    Some(Ok(_)) => continue,
                };
                match serde_json::from_str::<Value>(text.as_str()) {
                    Ok(req) => {
                        st.requests.lock().unwrap().push(req.clone());
                        handle_request(st, &mut conn, &req)
                    }
                    Err(_) => vec![janus_error("", ERR_JSON, "JSON error: not valid JSON")],
                }
            }
            // The sender lives in `conn`, so the channel never closes while this loop runs.
            Some(ev) = events.recv() => conn.frame_for(ev).into_iter().collect(),
            Ok(()) = hangups.recv() => conn.hangup().into_iter().collect(),
        };
        for v in out {
            if socket.send(Message::text(v.to_string())).await.is_err() {
                return;
            }
        }
    }
}
