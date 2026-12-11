//! TLS listener of the fake kvmd.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use std::collections::HashSet;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use anyhow::Context;
use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::DefaultBodyLimit;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{RawQuery, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum_server::Handle;
use axum_server::tls_rustls::RustlsConfig;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};
use sha2::{Digest, Sha256};

use crate::annexb::{AccessUnit, split_access_units};
use crate::device::{DeviceModel, FakeUpload, WriteTicket};
use crate::janus::{self, JanusOptions, JanusState};

/// Credentials the fake accepts. The login password is `password` followed by `totp` (if any).
#[derive(Clone, Debug)]
pub struct FakeAuth {
    pub user: String,
    pub password: String,
    pub totp: Option<String>,
}

#[derive(Clone, Debug)]
pub struct FakeOptions {
    /// `None` means `127.0.0.1:0`.
    pub listen: Option<SocketAddr>,
    /// `None`: fresh certificate each start. `Some(dir)`: `cert.pem`/`key.pem` generated once and reused.
    pub cert_dir: Option<PathBuf>,
    /// `None` disables authentication. Default: `admin`/`admin`, no TOTP.
    pub auth: Option<FakeAuth>,
    /// H.264 clip served on `/api/media/ws`. Default: `testdata("clip-240p.h264")`.
    pub clip: PathBuf,
    /// Frames per second of the media stream. Default 30.
    pub fps: u32,
    /// Whether the media announcement offers H.264. Default true.
    pub offer_h264: bool,
    /// Send access unit 1 (a delta frame) before the first keyframe. Default false.
    pub start_with_delta: bool,
    /// Whether the mouse reports absolute mode. Default true.
    pub mouse_absolute: bool,
    /// Whether the video source is online. Default true.
    pub source_online: bool,
    /// Delay before the `/api/ws` upgrade is answered (a slow handshake). Default zero.
    pub ws_delay: Duration,
    /// Whether `/streamer/stream` parts carry `Content-Length`. Default true.
    pub mjpeg_content_length: bool,
    /// A JPEG served as the only frame of `/streamer/stream` and `/api/streamer/snapshot` (a static screen).
    /// `None`: the test frames in `testdata/mjpeg/`.
    pub mjpeg_image: Option<PathBuf>,
    /// Whether `/api/ws` `streamer` events report `features.h264`. Default true.
    pub features_h264: bool,
    /// Fake Janus switches.
    pub janus: JanusOptions,
    /// SDP the fake Janus offers. `None`: a built-in canned offer.
    pub offer_sdp: Option<String>,
    /// Serve real WebRTC media (the clip, through GStreamer `webrtcbin`) instead of the canned offer. Needs the
    /// `webrtc` cargo feature and is ignored without it. Default false.
    pub webrtc_media: bool,
    /// Whether ATX is present; false is kvmd's `disabled` ATX plugin. Default true.
    pub atx: bool,
    /// Whether MSD is present; false is kvmd's `disabled` MSD plugin. Default true.
    pub msd: bool,
    /// Whether user GPIO is configured; false gives an empty scheme and view. Default true.
    pub gpio: bool,
    /// False: a minimal kvmd-compatible device that sends no `atx`/`msd`/`gpio` events and answers 404 on their
    /// routes. Default true.
    pub device_events: bool,
    /// Whether the device has keyboard layouts: `GET /api/hid/keymaps`, the `hid_keymaps` event and `keymap`
    /// validation on print. False is a kvmd-compatible device without them. Default true.
    pub keymaps: bool,
    /// HID `connected`: `None` (JSON null) is an HID that can't be connected or disconnected, like OTG. Default
    /// `None`.
    pub hid_connected: Option<bool>,
    /// Sleep after each received `/api/msd/write` body chunk. Default zero.
    pub msd_write_delay: Duration,
    /// Whether `/api/ws` starts with kvmd's `loop` event; false is a kvmd-compatible device that never sends it.
    /// Default true.
    pub ws_loop: bool,
    /// Whether the streamer can change the resolution (`features.resolution`, `limits.available_resolutions`).
    /// Default false.
    pub streamer_resolution: bool,
}

impl Default for FakeOptions {
    fn default() -> Self {
        FakeOptions {
            listen: None,
            cert_dir: None,
            auth: Some(FakeAuth { user: "admin".into(), password: "admin".into(), totp: None }),
            clip: crate::testdata("clip-240p.h264"),
            fps: 30,
            offer_h264: true,
            start_with_delta: false,
            mouse_absolute: true,
            source_online: true,
            ws_delay: std::time::Duration::ZERO,
            mjpeg_content_length: true,
            mjpeg_image: None,
            features_h264: true,
            janus: JanusOptions::default(),
            offer_sdp: None,
            webrtc_media: false,
            atx: true,
            msd: true,
            gpio: true,
            device_events: true,
            keymaps: true,
            hid_connected: None,
            msd_write_delay: Duration::ZERO,
            ws_loop: true,
            streamer_resolution: false,
        }
    }
}

struct Shared {
    auth: Option<FakeAuth>,
    tokens: Mutex<HashSet<String>>,
    attempts: AtomicUsize,
    counter: AtomicUsize,
    aus: Vec<AccessUnit>,
    fps: u32,
    offer_h264: bool,
    start_with_delta: bool,
    stream_clients: AtomicUsize,
    ws_queries: Mutex<Vec<String>>,
    keyframe_requests: AtomicUsize,
    answer_pings: AtomicBool,
    drop_tx: tokio::sync::broadcast::Sender<()>,
    input_msgs: Mutex<Vec<Vec<u8>>>,
    print_requests: Mutex<Vec<(String, String)>>,
    /// ATX, MSD, GPIO, HID and streamer state, including the mouse mode and source state.
    device: Mutex<DeviceModel>,
    device_requests: Mutex<Vec<(String, String)>>,
    ws_delay: std::time::Duration,
    ws_loop: bool,
    jpegs: Vec<Vec<u8>>,
    mjpeg_content_length: bool,
    mjpeg_clients: AtomicUsize,
    media_clients: AtomicUsize,
    state_tx: tokio::sync::broadcast::Sender<String>,
    janus: JanusState,
    /// When set, no video frames are sent on any stream.
    video_paused: Arc<AtomicBool>,
    msd_write_delay: Duration,
}

impl Shared {
    /// Runs `f` on the device model, then broadcasts the full event of every subsystem whose state changed.
    fn with_device<R>(&self, f: impl FnOnce(&mut DeviceModel) -> R) -> R {
        let mut m = self.device.lock().unwrap();
        let before = m.events();
        let r = f(&mut m);
        for (old, new) in before.iter().zip(m.events()) {
            if *old != new {
                let _ = self.state_tx.send(new);
            }
        }
        r
    }

    fn authorized(&self, headers: &HeaderMap) -> bool {
        self.auth.is_none() || self.cookie_valid(headers)
    }

    fn new_token(&self) -> String {
        use std::hash::{BuildHasher, Hasher};
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_usize(self.counter.fetch_add(1, Ordering::Relaxed));
        let seed = h.finish();
        let digest = Sha256::digest(seed.to_le_bytes());
        digest.iter().map(|b| format!("{b:02x}")).collect()
    }

    fn cookie_valid(&self, headers: &HeaderMap) -> bool {
        let Some(c) = headers.get(header::COOKIE).and_then(|v| v.to_str().ok()) else {
            return false;
        };
        let tokens = self.tokens.lock().unwrap();
        c.split(';').filter_map(|p| p.trim().strip_prefix("auth_token=")).any(|t| tokens.contains(t))
    }
}

async fn login(State(sh): State<Arc<Shared>>, body: Bytes) -> Response {
    sh.attempts.fetch_add(1, Ordering::SeqCst);
    let ok = (StatusCode::OK, [(header::CONTENT_TYPE, "application/json")], r#"{"ok":true,"result":{}}"#);
    let Some(auth) = &sh.auth else {
        return ok.into_response();
    };
    let (mut user, mut passwd) = (None, None);
    for (k, v) in form_urlencoded::parse(&body) {
        match &*k {
            "user" => user = Some(v.into_owned()),
            "passwd" => passwd = Some(v.into_owned()),
            _ => {}
        }
    }
    let expected = format!("{}{}", auth.password, auth.totp.as_deref().unwrap_or(""));
    if user.as_deref() == Some(&auth.user) && passwd.as_deref() == Some(&expected) {
        let token = sh.new_token();
        sh.tokens.lock().unwrap().insert(token.clone());
        let cookie = format!("auth_token={token}; path=/; HttpOnly; SameSite=Strict");
        let mut resp = ok.into_response();
        resp.headers_mut().insert(header::SET_COOKIE, cookie.parse().unwrap());
        resp
    } else {
        (StatusCode::FORBIDDEN, r#"{"ok":false,"result":{"error":"ForbiddenError"}}"#).into_response()
    }
}

async fn check(State(sh): State<Arc<Shared>>, headers: HeaderMap) -> Response {
    if sh.auth.is_none() || sh.cookie_valid(&headers) {
        (StatusCode::OK, "{}").into_response()
    } else {
        StatusCode::UNAUTHORIZED.into_response()
    }
}

async fn hid_print(
    State(sh): State<Arc<Shared>>,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
    body: Bytes,
) -> Response {
    if !sh.authorized(&headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let text = String::from_utf8_lossy(&body).into_owned();
    let query = query.unwrap_or_default();
    // Recorded first: a refused keymap still shows what was asked for.
    sh.print_requests.lock().unwrap().push((query.clone(), text));
    let keymap = form_urlencoded::parse(query.as_bytes()).find(|(k, _)| k == "keymap").map(|(_, v)| v.into_owned());
    if let Some(fail) = sh.device.lock().unwrap().check_keymap(keymap.as_deref()) {
        return json_reply(fail.0, &fail.1);
    }
    (StatusCode::OK, [(header::CONTENT_TYPE, "application/json")], r#"{"ok":true,"result":{}}"#).into_response()
}

/// `GET /api/hid/keymaps`.
async fn hid_keymaps(State(sh): State<Arc<Shared>>, headers: HeaderMap) -> Response {
    if !sh.authorized(&headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    match sh.device.lock().unwrap().keymaps_reply() {
        Some(body) => json_reply(200, &body),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

fn json_reply(status: u16, body: &serde_json::Value) -> Response {
    let status = StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    (status, [(header::CONTENT_TYPE, "application/json")], body.to_string()).into_response()
}

fn record_device_request(sh: &Shared, method: &Method, uri: &Uri) {
    let pq = uri.path_and_query().map_or_else(|| uri.path().to_string(), |p| p.as_str().to_string());
    sh.device_requests.lock().unwrap().push((method.to_string(), pq));
}

/// Every ATX, MSD, GPIO, HID-settings and streamer-settings action. Each takes only query parameters.
async fn device_route(State(sh): State<Arc<Shared>>, method: Method, uri: Uri, headers: HeaderMap) -> Response {
    record_device_request(&sh, &method, &uri);
    if !sh.device.lock().unwrap().has_route(uri.path()) {
        return StatusCode::NOT_FOUND.into_response();
    }
    if !sh.authorized(&headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let (status, body) = sh.with_device(|m| m.handle(uri.path(), uri.query().unwrap_or("")));
    json_reply(status, &body)
}

/// How often a running upload's progress is broadcast, at most.
const UPLOAD_BROADCAST_EVERY: Duration = Duration::from_millis(250);

/// Ends an accepted `/api/msd/write` when dropped. axum drops the handler future when the client goes away, so
/// the end (complete or `remove_incomplete`, `uploading` cleared, `msd` broadcast) runs on every path.
struct WriteGuard {
    sh: Arc<Shared>,
    ticket: WriteTicket,
    written: u64,
    hash: Sha256,
    reply: Option<serde_json::Value>,
}

impl WriteGuard {
    fn end(&mut self) -> serde_json::Value {
        if let Some(reply) = &self.reply {
            return reply.clone();
        }
        let sha: [u8; 32] = std::mem::take(&mut self.hash).finalize().into();
        let reply = self.sh.with_device(|m| m.msd_write_end(&self.ticket, self.written, sha));
        self.reply = Some(reply.clone());
        reply
    }
}

impl Drop for WriteGuard {
    fn drop(&mut self) {
        self.end();
    }
}

/// `POST /api/msd/write`: streams the raw body, counting and hashing it, never holding more than one chunk.
async fn msd_write(
    State(sh): State<Arc<Shared>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response {
    use futures_util::StreamExt;

    record_device_request(&sh, &method, &uri);
    if !sh.device.lock().unwrap().has_route(uri.path()) {
        return StatusCode::NOT_FOUND.into_response();
    }
    if !sh.authorized(&headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let content_length = headers.get(header::CONTENT_LENGTH).and_then(|v| v.to_str().ok());
    let ticket = match sh.with_device(|m| m.msd_write_begin(uri.query().unwrap_or(""), content_length)) {
        Ok(t) => t,
        Err((status, body)) => return json_reply(status, &body),
    };
    let mut guard = WriteGuard { sh: sh.clone(), ticket, written: 0, hash: Sha256::new(), reply: None };
    let mut chunks = body.into_data_stream();
    let mut last_broadcast = tokio::time::Instant::now();
    while guard.written < guard.ticket.size {
        let Some(Ok(chunk)) = chunks.next().await else { break };
        guard.hash.update(&chunk);
        guard.written += chunk.len() as u64;
        {
            let mut m = sh.device.lock().unwrap();
            m.msd_write_progress(guard.written);
            if last_broadcast.elapsed() >= UPLOAD_BROADCAST_EVERY {
                let _ = sh.state_tx.send(m.msd_event());
                last_broadcast = tokio::time::Instant::now();
            }
        }
        if !sh.msd_write_delay.is_zero() {
            tokio::time::sleep(sh.msd_write_delay).await;
        }
    }
    json_reply(200, &guard.end())
}

/// The current frame (the first test JPEG, or the `mjpeg_image`), or 503 while the source is offline.
async fn snapshot(State(sh): State<Arc<Shared>>, method: Method, uri: Uri, headers: HeaderMap) -> Response {
    record_device_request(&sh, &method, &uri);
    if !sh.authorized(&headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    if !sh.device.lock().unwrap().source_online {
        let body = serde_json::json!({"ok": false, "result": {"error": "UnavailableError", "error_msg": "Service Unavailable"}});
        return json_reply(503, &body);
    }
    ([(header::CONTENT_TYPE, "image/jpeg")], sh.jpegs[0].clone()).into_response()
}

struct StreamGuard(Option<Arc<Shared>>);

impl Drop for StreamGuard {
    fn drop(&mut self) {
        if let Some(sh) = &self.0 {
            sh.stream_clients.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

fn wants_stream(query: &str) -> bool {
    !form_urlencoded::parse(query.as_bytes()).any(|(k, v)| k == "stream" && matches!(&*v, "0" | "false" | "no"))
}

async fn ws_events(
    State(sh): State<Arc<Shared>>,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
    ws: WebSocketUpgrade,
) -> Response {
    if sh.auth.is_some() && !sh.cookie_valid(&headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    tokio::time::sleep(sh.ws_delay).await;
    let query = query.unwrap_or_default();
    let guard = if wants_stream(&query) {
        sh.stream_clients.fetch_add(1, Ordering::SeqCst);
        StreamGuard(Some(sh.clone()))
    } else {
        StreamGuard(None)
    };
    sh.ws_queries.lock().unwrap().push(query);
    let mut drop_rx = sh.drop_tx.subscribe();
    let mut state_rx = sh.state_tx.subscribe();
    ws.on_upgrade(move |mut socket: WebSocket| async move {
        let _guard = guard;
        let hello = r#"{"event_type":"loop","event":{"version":{"major":4,"minor":242}}}"#;
        let state = sh.device.lock().unwrap().events();
        let hello = sh.ws_loop.then(|| hello.to_string());
        for text in hello.into_iter().chain(state) {
            if socket.send(Message::text(text)).await.is_err() {
                return;
            }
        }
        loop {
            tokio::select! {
                _ = drop_rx.recv() => return,
                ev = state_rx.recv() => {
                    if let Ok(text) = ev
                        && socket.send(Message::text(text)).await.is_err()
                    {
                        return;
                    }
                }
                msg = socket.recv() => match msg {
                    Some(Ok(Message::Binary(b))) if b.first() == Some(&0) => {
                        if sh.answer_pings.load(Ordering::SeqCst)
                            && socket.send(Message::Binary(Bytes::from_static(&[255]))).await.is_err()
                        {
                            return;
                        }
                    }
                    Some(Ok(Message::Binary(b))) => sh.input_msgs.lock().unwrap().push(b.to_vec()),
                    Some(Ok(Message::Text(t))) if t.contains("\"ping\"") => {
                        if socket.send(Message::text(r#"{"event_type":"pong","event":{}}"#)).await.is_err() {
                            return;
                        }
                    }
                    Some(Ok(Message::Close(_))) | Some(Err(_)) | None => return,
                    Some(Ok(_)) => {}
                },
            }
        }
    })
}

async fn ws_media(State(sh): State<Arc<Shared>>, headers: HeaderMap, ws: WebSocketUpgrade) -> Response {
    if sh.auth.is_some() && !sh.cookie_valid(&headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let mut drop_rx = sh.drop_tx.subscribe();
    sh.media_clients.fetch_add(1, Ordering::SeqCst);
    let guard = MediaGuard(sh.clone());
    ws.on_upgrade(move |mut socket: WebSocket| async move {
        let _guard = guard;
        let announce = if sh.offer_h264 {
            r#"{"event_type":"media","event":{"video":{"h264":{"profile_level_id":"42E01F"},"jpeg":{}}}}"#
        } else {
            r#"{"event_type":"media","event":{"video":{"jpeg":{}}}}"#
        };
        if socket.send(Message::text(announce)).await.is_err() {
            return;
        }
        let mut tick = tokio::time::interval(Duration::from_millis(1000 / u64::from(sh.fps)));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let (mut started, mut paused) = (false, true);
        let mut next = 0usize;
        // A fresh client gets AU 1 (a delta) first when requested.
        let mut pending_delta = sh.start_with_delta && sh.aus.len() > 1;
        loop {
            tokio::select! {
                _ = drop_rx.recv() => return,
                _ = tick.tick() => {
                    if !started || sh.video_paused.load(Ordering::SeqCst) {
                        continue;
                    }
                    if sh.stream_clients.load(Ordering::SeqCst) == 0 {
                        // No capture: stop, and resume at the first keyframe.
                        paused = true;
                        continue;
                    }
                    if paused {
                        paused = false;
                        next = 0;
                    }
                    let au = if pending_delta {
                        pending_delta = false;
                        &sh.aus[1]
                    } else {
                        let au = &sh.aus[next];
                        next = (next + 1) % sh.aus.len();
                        au
                    };
                    let mut buf = Vec::with_capacity(au.data.len() + 2);
                    buf.extend_from_slice(&[1, u8::from(au.key)]);
                    buf.extend_from_slice(&au.data);
                    if socket.send(Message::Binary(buf.into())).await.is_err() {
                        return;
                    }
                }
                msg = socket.recv() => match msg {
                    Some(Ok(Message::Text(t))) if t.contains("\"start\"") => started = true,
                    Some(Ok(Message::Binary(b))) => match b.first() {
                        Some(0) => {
                            if sh.answer_pings.load(Ordering::SeqCst)
                                && socket.send(Message::Binary(Bytes::from_static(&[255]))).await.is_err()
                            {
                                return;
                            }
                        }
                        Some(1) => {
                            sh.keyframe_requests.fetch_add(1, Ordering::SeqCst);
                            next = 0;
                        }
                        _ => {}
                    },
                    Some(Ok(Message::Close(_))) | Some(Err(_)) | None => return,
                    Some(Ok(_)) => {}
                },
            }
        }
    })
}

async fn ws_janus(State(sh): State<Arc<Shared>>, headers: HeaderMap, ws: WebSocketUpgrade) -> Response {
    if sh.auth.is_some() && !sh.cookie_valid(&headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let offers_janus = headers
        .get_all(header::SEC_WEBSOCKET_PROTOCOL)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .any(|v| v.split(',').any(|p| p.trim() == "janus-protocol"));
    if !offers_janus {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let ws = if sh.janus.opts.no_subprotocol { ws } else { ws.protocols(["janus-protocol"]) };
    ws.on_upgrade(move |socket| async move { janus::serve(socket, &sh.janus).await })
}

/// `testdata/mjpeg/*.jpg`, sorted by name.
fn load_jpegs() -> anyhow::Result<Vec<Vec<u8>>> {
    let mut paths: Vec<PathBuf> = std::fs::read_dir(crate::testdata("mjpeg"))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "jpg"))
        .collect();
    paths.sort();
    anyhow::ensure!(!paths.is_empty(), "no testdata/mjpeg/*.jpg");
    Ok(paths.iter().map(std::fs::read).collect::<Result<_, _>>()?)
}

struct MediaGuard(Arc<Shared>);

impl Drop for MediaGuard {
    fn drop(&mut self) {
        self.0.media_clients.fetch_sub(1, Ordering::SeqCst);
    }
}

struct MjpegGuard(Arc<Shared>);

impl Drop for MjpegGuard {
    fn drop(&mut self) {
        self.0.mjpeg_clients.fetch_sub(1, Ordering::SeqCst);
    }
}

const MJPEG_BOUNDARY: &str = "boundarydonotcross";

async fn mjpeg_stream(State(sh): State<Arc<Shared>>, headers: HeaderMap) -> Response {
    if sh.auth.is_some() && !sh.cookie_valid(&headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    sh.mjpeg_clients.fetch_add(1, Ordering::SeqCst);
    let guard = MjpegGuard(sh.clone());
    let mut tick = tokio::time::interval(Duration::from_millis(1000 / u64::from(sh.fps)));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // The guard lives in the stream state, so dropping the response body releases it.
    let stream = futures_util::stream::unfold((guard, tick, 0usize), |(guard, mut tick, n)| async move {
        tick.tick().await;
        let sh = &guard.0;
        while sh.video_paused.load(Ordering::SeqCst) {
            tick.tick().await;
        }
        let jpeg = &sh.jpegs[n % sh.jpegs.len()];
        let mut part = format!("--{MJPEG_BOUNDARY}\r\nContent-Type: image/jpeg\r\n").into_bytes();
        if sh.mjpeg_content_length {
            part.extend_from_slice(format!("Content-Length: {}\r\n", jpeg.len()).as_bytes());
        }
        part.extend_from_slice(format!("X-Timestamp: {n}.0\r\n\r\n").as_bytes());
        part.extend_from_slice(jpeg);
        part.extend_from_slice(b"\r\n");
        Some((Ok::<_, std::convert::Infallible>(Bytes::from(part)), (guard, tick, n + 1)))
    });
    let ct = format!("multipart/x-mixed-replace;boundary={MJPEG_BOUNDARY}");
    ([(header::CONTENT_TYPE, ct)], axum::body::Body::from_stream(stream)).into_response()
}

pub struct FakeKvmd {
    addr: SocketAddr,
    fingerprint: [u8; 32],
    task: tokio::task::JoinHandle<()>,
    shared: Arc<Shared>,
}

struct Identity {
    cert: CertificateDer<'static>,
    key: PrivateKeyDer<'static>,
}

fn generate(dir: Option<&Path>) -> anyhow::Result<Identity> {
    if let Some(dir) = dir {
        let (c, k) = (dir.join("cert.pem"), dir.join("key.pem"));
        if c.exists() && k.exists() {
            return Ok(Identity { cert: CertificateDer::from_pem_file(&c)?, key: PrivateKeyDer::from_pem_file(&k)? });
        }
    }
    let mut params = rcgen::CertificateParams::new(vec!["localhost".to_string()])?;
    params.subject_alt_names.push(rcgen::SanType::IpAddress("127.0.0.1".parse()?));
    let key = rcgen::KeyPair::generate()?;
    let cert = params.self_signed(&key)?;
    if let Some(dir) = dir {
        std::fs::create_dir_all(dir)?;
        std::fs::write(dir.join("cert.pem"), cert.pem())?;
        std::fs::write(dir.join("key.pem"), key.serialize_pem())?;
    }
    Ok(Identity {
        cert: cert.der().clone(),
        key: PrivateKeyDer::try_from(key.serialize_der()).map_err(|e| anyhow::anyhow!(e))?,
    })
}

impl FakeKvmd {
    pub async fn start(opts: FakeOptions) -> anyhow::Result<FakeKvmd> {
        let id = generate(opts.cert_dir.as_deref())?;
        let fingerprint: [u8; 32] = Sha256::digest(id.cert.as_ref()).into();
        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let cfg = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()?
            .with_no_client_auth()
            .with_single_cert(vec![id.cert], id.key)?;
        let mut cfg = cfg;
        cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
        let tls = RustlsConfig::from_config(Arc::new(cfg));

        let video_paused = Arc::new(AtomicBool::new(false));
        let aus = split_access_units(&std::fs::read(&opts.clip)?);
        let media = (cfg!(feature = "webrtc") && opts.webrtc_media).then(|| janus::MediaSource {
            aus: Arc::new(aus.clone()),
            fps: opts.fps.max(1),
            paused: video_paused.clone(),
            mic_buffers: Arc::default(),
        });
        let shared = Arc::new(Shared {
            auth: opts.auth.clone(),
            tokens: Mutex::new(HashSet::new()),
            attempts: AtomicUsize::new(0),
            counter: AtomicUsize::new(0),
            aus,
            fps: opts.fps.max(1),
            offer_h264: opts.offer_h264,
            start_with_delta: opts.start_with_delta,
            stream_clients: AtomicUsize::new(0),
            ws_queries: Mutex::new(Vec::new()),
            keyframe_requests: AtomicUsize::new(0),
            answer_pings: AtomicBool::new(true),
            drop_tx: tokio::sync::broadcast::channel(1).0,
            input_msgs: Mutex::new(Vec::new()),
            print_requests: Mutex::new(Vec::new()),
            device: Mutex::new(DeviceModel::new(&opts)),
            device_requests: Mutex::new(Vec::new()),
            ws_delay: opts.ws_delay,
            ws_loop: opts.ws_loop,
            jpegs: match &opts.mjpeg_image {
                Some(path) => vec![std::fs::read(path).with_context(|| format!("reading {}", path.display()))?],
                None => load_jpegs()?,
            },
            mjpeg_content_length: opts.mjpeg_content_length,
            mjpeg_clients: AtomicUsize::new(0),
            media_clients: AtomicUsize::new(0),
            state_tx: tokio::sync::broadcast::channel(16).0,
            janus: JanusState {
                opts: opts.janus.clone(),
                offer_sdp: opts.offer_sdp.clone(),
                media,
                ..Default::default()
            },
            video_paused,
            msd_write_delay: opts.msd_write_delay,
        });
        let app = Router::new()
            .route("/api/auth/check", get(check))
            .route("/api/auth/login", post(login))
            .route("/api/hid/print", post(hid_print))
            .route("/api/atx/power", post(device_route))
            .route("/api/atx/click", post(device_route))
            .route("/api/msd/set_params", post(device_route))
            .route("/api/msd/set_connected", post(device_route))
            .route("/api/msd/remove", post(device_route))
            .route("/api/msd/write", post(msd_write).layer(DefaultBodyLimit::disable()))
            .route("/api/gpio/switch", post(device_route))
            .route("/api/gpio/pulse", post(device_route))
            .route("/api/hid/set_params", post(device_route))
            .route("/api/hid/set_connected", post(device_route))
            .route("/api/hid/reset", post(device_route))
            .route("/api/hid/keymaps", get(hid_keymaps))
            .route("/api/streamer/reset", post(device_route))
            .route("/api/msd/reset", post(device_route))
            .route("/api/streamer/set_params", post(device_route))
            .route("/api/streamer/snapshot", get(snapshot))
            .route("/api/ws", get(ws_events))
            .route("/api/media/ws", get(ws_media))
            .route("/streamer/stream", get(mjpeg_stream))
            .route("/janus/ws", get(ws_janus))
            .with_state(shared.clone());
        let handle = Handle::new();
        let listen = opts.listen.unwrap_or_else(|| ([127, 0, 0, 1], 0).into());
        let server = axum_server::bind_rustls(listen, tls).handle(handle.clone());
        let task = tokio::spawn(async move {
            let _ = server.serve(app.into_make_service()).await;
        });
        let addr = handle.listening().await.ok_or_else(|| anyhow::anyhow!("fake kvmd failed to bind"))?;
        Ok(FakeKvmd { addr, fingerprint, task, shared })
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// Number of `POST /api/auth/login` requests received.
    pub fn login_attempts(&self) -> usize {
        self.shared.attempts.load(Ordering::SeqCst)
    }

    /// Invalidates every issued token, so `/api/auth/check` returns 401 until the next login.
    pub fn revoke_tokens(&self) {
        self.shared.tokens.lock().unwrap().clear();
    }

    /// Number of connected `/api/ws` clients that did not disable streaming.
    pub fn stream_clients(&self) -> usize {
        self.shared.stream_clients.load(Ordering::SeqCst)
    }

    /// Raw query string of every `/api/ws` connection so far.
    pub fn ws_queries(&self) -> Vec<String> {
        self.shared.ws_queries.lock().unwrap().clone()
    }

    /// Number of connected `/api/media/ws` clients.
    pub fn media_clients(&self) -> usize {
        self.shared.media_clients.load(Ordering::SeqCst)
    }

    /// Number of `/streamer/stream` responses currently open.
    pub fn mjpeg_clients(&self) -> usize {
        self.shared.mjpeg_clients.load(Ordering::SeqCst)
    }

    /// Number of keyframe requests (`[1]`) received on `/api/media/ws`.
    pub fn keyframe_requests(&self) -> usize {
        self.shared.keyframe_requests.load(Ordering::SeqCst)
    }

    /// Every JSON frame the client sent on `/janus/ws`, in order.
    pub fn janus_requests(&self) -> Vec<serde_json::Value> {
        self.shared.janus.requests.lock().unwrap().clone()
    }

    /// Number of `/janus/ws` sockets currently open.
    pub fn janus_sessions(&self) -> usize {
        self.shared.janus.sessions.load(Ordering::SeqCst)
    }

    /// Number of `key_required` plugin requests received on `/janus/ws`.
    pub fn janus_key_requests(&self) -> usize {
        self.shared.janus.key_requests.load(Ordering::SeqCst)
    }

    /// Number of microphone buffers the real WebRTC sender decoded from clients (the `webrtc` feature).
    pub fn mic_buffers(&self) -> usize {
        self.shared.janus.media.as_ref().map_or(0, |m| m.mic_buffers.load(Ordering::SeqCst))
    }

    /// Sends Janus's unsolicited `hangup` for the current handle on every open `/janus/ws` socket.
    pub fn janus_hangup(&self) {
        let _ = self.shared.janus.hangups.send(());
    }

    /// When false, binary pings on both websockets go unanswered.
    pub fn set_answer_pings(&self, answer: bool) {
        self.shared.answer_pings.store(answer, Ordering::SeqCst);
    }

    /// Every binary `/api/ws` message received so far, except pings (`[0]`).
    pub fn input_messages(&self) -> Vec<Vec<u8>> {
        self.shared.input_msgs.lock().unwrap().clone()
    }

    /// `(query, body)` of every `POST /api/hid/print` accepted so far.
    pub fn print_requests(&self) -> Vec<(String, String)> {
        self.shared.print_requests.lock().unwrap().clone()
    }

    /// Changes the video source state and broadcasts `streamer` and `hid` events.
    pub fn set_source_online(&self, online: bool) {
        self.shared.device.lock().unwrap().source_online = online;
        self.broadcast_state();
    }

    /// Stops (`true`) or resumes video frames on every stream, like a static screen.
    pub fn set_paused(&self, paused: bool) {
        self.shared.video_paused.store(paused, Ordering::SeqCst);
    }

    /// Changes the mouse mode and broadcasts `streamer` and `hid` events.
    pub fn set_mouse_absolute(&self, absolute: bool) {
        self.shared.device.lock().unwrap().mouse_absolute = absolute;
        self.broadcast_state();
    }

    fn broadcast_state(&self) {
        let m = self.shared.device.lock().unwrap();
        let _ = self.shared.state_tx.send(m.streamer_event());
        let _ = self.shared.state_tx.send(m.hid_event());
    }

    /// `(method, path and query)` of every device request (ATX, MSD, GPIO, HID settings, streamer settings,
    /// snapshot) received so far, including refused ones.
    pub fn device_requests(&self) -> Vec<(String, String)> {
        self.shared.device_requests.lock().unwrap().clone()
    }

    /// Broadcasts `json` as is on every open `/api/ws`, for partial-diff tests.
    pub fn send_event(&self, json: &str) {
        let _ = self.shared.state_tx.send(json.to_string());
    }

    /// Replaces the images on the mass storage drive with complete, removable ones of the given names and sizes
    /// (an `.iso` is read-only, like kvmd's), and broadcasts `msd`. Ejects the drive's image if it is gone.
    pub fn set_msd_images(&self, images: &[(&str, u64)]) {
        self.shared.with_device(|m| m.set_msd_images(images));
    }

    /// Sets the ATX power and HDD LEDs, as the host would, and broadcasts `atx` if they changed.
    pub fn set_atx_leds(&self, power: bool, hdd: bool) {
        self.shared.with_device(|m| m.set_atx_leds(power, hdd));
    }

    /// Marks ATX busy (another operation running): clicks then fail with 409.
    pub fn set_atx_busy(&self, busy: bool) {
        self.shared.with_device(|m| m.set_atx_busy(busy));
    }

    pub fn atx_power_led(&self) -> bool {
        self.shared.device.lock().unwrap().atx_power_led()
    }

    /// The `msd` state's `drive` object (`Null` when MSD is disabled).
    pub fn msd_drive(&self) -> serde_json::Value {
        self.shared.device.lock().unwrap().msd_drive()
    }

    /// Every `/api/msd/write` the fake accepted, in order, with what it received and how it ended.
    pub fn uploads(&self) -> Vec<FakeUpload> {
        self.shared.device.lock().unwrap().uploads()
    }

    /// Names of the images in MSD storage, sorted.
    pub fn msd_images(&self) -> Vec<String> {
        self.shared.device.lock().unwrap().msd_images()
    }

    /// State of a GPIO output channel; `None` for an unknown channel.
    pub fn gpio_output(&self, channel: &str) -> Option<bool> {
        self.shared.device.lock().unwrap().gpio_output(channel)
    }

    pub fn jiggler_active(&self) -> bool {
        self.shared.device.lock().unwrap().jiggler_active()
    }

    /// The `streamer` state's `params` object.
    pub fn streamer_params(&self) -> serde_json::Value {
        self.shared.device.lock().unwrap().streamer_params()
    }

    /// Closes every open `/api/ws` and `/api/media/ws` socket.
    pub fn drop_connections(&self) {
        let _ = self.shared.drop_tx.send(());
    }

    pub fn fingerprint(&self) -> [u8; 32] {
        self.fingerprint
    }

    /// Uppercase colon hex, like `openssl x509 -fingerprint -sha256`.
    pub fn fingerprint_colon_hex(&self) -> String {
        self.fingerprint.iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(":")
    }
}

impl Drop for FakeKvmd {
    fn drop(&mut self) {
        self.task.abort();
    }
}
