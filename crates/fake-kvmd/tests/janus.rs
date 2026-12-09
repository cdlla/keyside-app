//! Fake Janus signalling, exercised with a raw tungstenite client (no `kvmd-client`).

// rustls deprecates `ring::default_provider()` in favour of post-quantum providers; the fake pins `ring`
// explicitly (see server.rs), so the tests do the same.
#![allow(deprecated)]

use std::sync::Arc;

use fake_kvmd::{FakeKvmd, FakeOptions, JanusOptions};
use futures_util::{SinkExt, StreamExt};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, SignatureScheme};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

#[derive(Debug)]
struct Pin([u8; 32]);

impl ServerCertVerifier for Pin {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        if Sha256::digest(end_entity.as_ref()).as_slice() == self.0 {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(rustls::Error::General("fingerprint mismatch".into()))
        }
    }

    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        rustls::crypto::ring::default_provider().signature_verification_algorithms.supported_schemes()
    }
}

async fn tls(fake: &FakeKvmd) -> TlsStream<TcpStream> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let cfg = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(Pin(fake.fingerprint())))
        .with_no_client_auth();
    let tcp = TcpStream::connect(fake.addr()).await.unwrap();
    TlsConnector::from(Arc::new(cfg)).connect(ServerName::try_from("localhost").unwrap(), tcp).await.unwrap()
}

/// Logs in as admin/admin and returns the `auth_token=...` cookie pair.
async fn login(fake: &FakeKvmd) -> String {
    let mut s = tls(fake).await;
    let body = "user=admin&passwd=admin";
    let req = format!(
        "POST /api/auth/login HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/x-www-form-urlencoded\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    s.write_all(req.as_bytes()).await.unwrap();
    let mut out = Vec::new();
    let _ = s.read_to_end(&mut out).await;
    let text = String::from_utf8_lossy(&out).into_owned();
    let line = text.lines().find(|l| l.to_ascii_lowercase().starts_with("set-cookie:")).expect("set-cookie");
    line.split_once(':').unwrap().1.trim().split(';').next().unwrap().to_string()
}

type Ws = WebSocketStream<TlsStream<TcpStream>>;

async fn connect(
    fake: &FakeKvmd,
    cookie: Option<&str>,
    subprotocol: bool,
) -> Result<Ws, tokio_tungstenite::tungstenite::Error> {
    let mut req = format!("wss://localhost:{}/janus/ws", fake.addr().port()).into_client_request().unwrap();
    if subprotocol {
        req.headers_mut().insert("Sec-WebSocket-Protocol", "janus-protocol".parse().unwrap());
    }
    if let Some(c) = cookie {
        req.headers_mut().insert("Cookie", c.parse().unwrap());
    }
    let (ws, resp) = tokio_tungstenite::client_async(req, tls(fake).await).await?;
    if subprotocol {
        assert_eq!(resp.headers().get("Sec-WebSocket-Protocol").unwrap(), "janus-protocol");
    }
    Ok(ws)
}

fn status_of(e: tokio_tungstenite::tungstenite::Error) -> u16 {
    match e {
        tokio_tungstenite::tungstenite::Error::Http(r) => r.status().as_u16(),
        e => panic!("expected an HTTP error, got {e:?}"),
    }
}

async fn send(ws: &mut Ws, v: Value) {
    ws.send(Message::text(v.to_string())).await.unwrap();
}

async fn recv(ws: &mut Ws) -> Value {
    loop {
        match tokio::time::timeout(std::time::Duration::from_secs(5), ws.next()).await.expect("timeout") {
            Some(Ok(Message::Text(t))) => return serde_json::from_str(t.as_str()).unwrap(),
            Some(Ok(_)) => {}
            other => panic!("socket ended: {other:?}"),
        }
    }
}

struct Handles {
    s: u64,
    h: u64,
}

/// create + attach.
async fn open(ws: &mut Ws) -> Handles {
    send(ws, json!({"janus":"create","transaction":"t1"})).await;
    let r = recv(ws).await;
    assert_eq!(r["janus"], "success");
    assert_eq!(r["transaction"], "t1");
    let s = r["data"]["id"].as_u64().unwrap();
    send(
        ws,
        json!({"janus":"attach","plugin":"janus.plugin.ustreamer","opaque_id":"oid-abcdefabcdef","session_id":s,"transaction":"t2"}),
    )
    .await;
    let r = recv(ws).await;
    assert_eq!(r["janus"], "success");
    assert_eq!(r["transaction"], "t2");
    Handles { s, h: r["data"]["id"].as_u64().unwrap() }
}

fn msg(h: &Handles, tx: &str, body: Value) -> Value {
    json!({"janus":"message","session_id":h.s,"handle_id":h.h,"transaction":tx,"body":body})
}

/// Sends a plugin request, expects `ack`, returns the following event.
async fn plugin(ws: &mut Ws, h: &Handles, tx: &str, body: Value) -> Value {
    send(ws, msg(h, tx, body)).await;
    let ack = recv(ws).await;
    assert_eq!(ack["janus"], "ack");
    assert_eq!(ack["transaction"], tx);
    let ev = recv(ws).await;
    assert_eq!(ev["janus"], "event");
    assert_eq!(ev["transaction"], tx);
    ev
}

async fn start(opts: FakeOptions) -> (FakeKvmd, Ws, Handles) {
    let fake = FakeKvmd::start(opts).await.unwrap();
    let cookie = login(&fake).await;
    let mut ws = connect(&fake, Some(&cookie), true).await.unwrap();
    let h = open(&mut ws).await;
    (fake, ws, h)
}

#[tokio::test]
async fn janus_sequence_yields_offer() {
    let (fake, mut ws, h) = start(FakeOptions::default()).await;
    let f = plugin(&mut ws, &h, "t3", json!({"request":"features"})).await;
    let d = &f["plugindata"]["data"];
    assert_eq!(f["plugindata"]["plugin"], "janus.plugin.ustreamer");
    assert_eq!(d["ustreamer"], "event");
    assert_eq!(d["result"]["status"], "features");
    assert_eq!(d["result"]["features"]["audio"], false);
    assert_eq!(d["result"]["features"]["mic"], false);
    assert_eq!(d["result"]["features"]["camera"]["enabled"], false);
    assert_eq!(d["result"]["features"]["ice"]["url"], "stun:stun.l.google.com:19302");

    let w = plugin(
        &mut ws,
        &h,
        "t4",
        json!({"request":"watch","params":{"orientation":0,"audio":false,"mic":false,"camera":false}}),
    )
    .await;
    assert_eq!(w["plugindata"]["data"]["result"]["status"], "started");
    assert_eq!(w["jsep"]["type"], "offer");
    let sdp = w["jsep"]["sdp"].as_str().unwrap();
    assert!(sdp.contains("H264/90000"), "{sdp}");
    assert!(sdp.contains("packetization-mode=1"), "{sdp}");
    assert!(sdp.contains("profile-level-id=42E01F"), "{sdp}");
    assert!(sdp.contains("a=sendonly"), "{sdp}");
    assert!(sdp.contains("a=fingerprint:sha-256"), "{sdp}");
    assert!(!sdp.contains("m=audio"), "{sdp}");
    assert_eq!(fake.janus_sessions(), 1);

    send(&mut ws, json!({"janus":"keepalive","session_id":h.s,"transaction":"k1"})).await;
    let r = recv(&mut ws).await;
    assert_eq!((r["janus"].as_str(), r["transaction"].as_str()), (Some("ack"), Some("k1")));

    drop(ws);
    for _ in 0..50 {
        if fake.janus_sessions() == 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(fake.janus_sessions(), 0);
}

#[tokio::test]
async fn janus_requires_subprotocol() {
    let fake = FakeKvmd::start(FakeOptions::default()).await.unwrap();
    let cookie = login(&fake).await;
    let err = connect(&fake, Some(&cookie), false).await.expect_err("must fail");
    assert_eq!(status_of(err), 400);
}

#[tokio::test]
async fn janus_requires_cookie() {
    let fake = FakeKvmd::start(FakeOptions::default()).await.unwrap();
    let err = connect(&fake, None, true).await.expect_err("must fail");
    assert_eq!(status_of(err), 401);
}

#[tokio::test]
async fn janus_attach_failure() {
    let fake = FakeKvmd::start(FakeOptions {
        janus: JanusOptions { fail_attach: true, ..Default::default() },
        ..Default::default()
    })
    .await
    .unwrap();
    let cookie = login(&fake).await;
    let mut ws = connect(&fake, Some(&cookie), true).await.unwrap();
    send(&mut ws, json!({"janus":"create","transaction":"t1"})).await;
    let s = recv(&mut ws).await["data"]["id"].as_u64().unwrap();
    send(
        &mut ws,
        json!({"janus":"attach","plugin":"janus.plugin.ustreamer","opaque_id":"oid-x","session_id":s,"transaction":"t2"}),
    )
    .await;
    let r = recv(&mut ws).await;
    assert_eq!(r["janus"], "error");
    assert_eq!(r["transaction"], "t2");
    assert_eq!(r["error"]["code"], 461);
    assert!(r["error"]["reason"].is_string());
}

#[tokio::test]
async fn janus_attach_wrong_plugin_is_error() {
    let fake = FakeKvmd::start(FakeOptions::default()).await.unwrap();
    let cookie = login(&fake).await;
    let mut ws = connect(&fake, Some(&cookie), true).await.unwrap();
    send(&mut ws, json!({"janus":"create","transaction":"t1"})).await;
    let s = recv(&mut ws).await["data"]["id"].as_u64().unwrap();
    send(&mut ws, json!({"janus":"attach","plugin":"janus.plugin.other","session_id":s,"transaction":"t2"})).await;
    let r = recv(&mut ws).await;
    assert_eq!((r["janus"].as_str(), r["error"]["code"].as_u64()), (Some("error"), Some(460)));
}

#[tokio::test]
async fn janus_unknown_request_is_405() {
    let (_fake, mut ws, h) = start(FakeOptions::default()).await;
    let ev = plugin(&mut ws, &h, "t3", json!({"request":"bogus"})).await;
    let d = &ev["plugindata"]["data"];
    assert_eq!(d["ustreamer"], "event");
    assert_eq!(d["error_code"], 405);
    assert!(d["error"].is_string());
}

#[tokio::test]
async fn janus_records_answer_and_trickle() {
    let (fake, mut ws, h) = start(FakeOptions::default()).await;
    plugin(&mut ws, &h, "t3", json!({"request":"watch","params":{"audio":false}})).await;

    let answer = json!({"type":"answer","sdp":"v=0\r\n"});
    let mut m = msg(&h, "t4", json!({"request":"start"}));
    m["jsep"] = answer.clone();
    send(&mut ws, m).await;
    assert_eq!(recv(&mut ws).await["janus"], "ack");
    let ev = recv(&mut ws).await;
    assert_eq!(ev["plugindata"]["data"]["result"]["status"], "started");

    // One canned server candidate, then completed.
    let c = recv(&mut ws).await;
    assert_eq!(c["janus"], "trickle");
    assert!(c["candidate"]["candidate"].as_str().unwrap().starts_with("candidate:"));
    let done = recv(&mut ws).await;
    assert_eq!(done["janus"], "trickle");
    assert_eq!(done["candidate"]["completed"], true);
    // Unsolicited event, no transaction.
    let up = recv(&mut ws).await;
    assert_eq!(up["janus"], "webrtcup");
    assert_eq!(up["sender"], h.h);
    assert_eq!(up["session_id"], h.s);
    assert!(up.get("transaction").is_none());

    let cand = json!({"candidate":"candidate:1 1 udp 1 127.0.0.1 9 typ host","sdpMid":"0","sdpMLineIndex":0});
    send(&mut ws, json!({"janus":"trickle","session_id":h.s,"handle_id":h.h,"transaction":"t5","candidate":cand}))
        .await;
    assert_eq!(recv(&mut ws).await["janus"], "ack");
    send(
        &mut ws,
        json!({"janus":"trickle","session_id":h.s,"handle_id":h.h,"transaction":"t6","candidate":{"completed":true}}),
    )
    .await;
    assert_eq!(recv(&mut ws).await["janus"], "ack");

    send(&mut ws, msg(&h, "t7", json!({"request":"key_required"}))).await;
    let ack = recv(&mut ws).await;
    assert_eq!((ack["janus"].as_str(), ack["transaction"].as_str()), (Some("ack"), Some("t7")));
    assert_eq!(fake.janus_key_requests(), 1);
    send(&mut ws, json!({"janus":"hangup","session_id":h.s,"handle_id":h.h,"transaction":"t8"})).await;
    assert_eq!(recv(&mut ws).await["transaction"], "t8");
    send(&mut ws, json!({"janus":"destroy","session_id":h.s,"transaction":"t9"})).await;
    assert_eq!(recv(&mut ws).await["transaction"], "t9");

    let reqs = fake.janus_requests();
    let kinds: Vec<&str> = reqs.iter().map(|r| r["janus"].as_str().unwrap()).collect();
    assert_eq!(kinds, ["create", "attach", "message", "message", "trickle", "trickle", "message", "hangup", "destroy"]);
    assert_eq!(reqs[3]["jsep"], answer);
    assert_eq!(reqs[4]["candidate"], cand);
    assert_eq!(reqs[5]["candidate"]["completed"], true);
}

#[tokio::test]
async fn janus_audio_offer() {
    let (_fake, mut ws, h) =
        start(FakeOptions { janus: JanusOptions { audio: true, ..Default::default() }, ..Default::default() }).await;
    let f = plugin(&mut ws, &h, "t3", json!({"request":"features"})).await;
    assert_eq!(f["plugindata"]["data"]["result"]["features"]["audio"], true);
    let w =
        plugin(&mut ws, &h, "t4", json!({"request":"watch","params":{"audio":true,"mic":false,"camera":false}})).await;
    let sdp = w["jsep"]["sdp"].as_str().unwrap();
    assert!(sdp.contains("m=audio"), "{sdp}");
    assert!(sdp.contains("opus/48000/2") || sdp.contains("OPUS/48000/2"), "{sdp}");
    assert!(sdp.contains("H264/90000"), "{sdp}");
}

fn av_opts(audio: bool, mic: bool) -> FakeOptions {
    FakeOptions { janus: JanusOptions { audio, mic, ..Default::default() }, ..Default::default() }
}

async fn watch_offer(ws: &mut Ws, h: &Handles, tx: &str, audio: bool, mic: bool) -> String {
    let body = json!({"request":"watch","params":{"orientation":0,"audio":audio,"mic":mic,"camera":false}});
    let w = plugin(ws, h, tx, body).await;
    w["jsep"]["sdp"].as_str().unwrap().to_string()
}

fn audio_section(sdp: &str) -> Option<&str> {
    sdp.find("m=audio").map(|i| &sdp[i..])
}

#[tokio::test]
async fn janus_mic_feature() {
    for mic in [true, false] {
        let (_fake, mut ws, h) = start(av_opts(false, mic)).await;
        let f = plugin(&mut ws, &h, "t3", json!({"request":"features"})).await;
        assert_eq!(f["plugindata"]["data"]["result"]["features"]["mic"], mic);
    }
}

#[tokio::test]
async fn canned_offer_direction_follows_watch() {
    let (_fake, mut ws, h) = start(av_opts(true, true)).await;
    for (i, (audio, mic, dir)) in
        [(true, true, "a=sendrecv"), (true, false, "a=sendonly"), (false, true, "a=recvonly")].into_iter().enumerate()
    {
        let sdp = watch_offer(&mut ws, &h, &format!("w{i}"), audio, mic).await;
        let section = audio_section(&sdp).unwrap_or_else(|| panic!("no m=audio for ({audio}, {mic}): {sdp}"));
        assert!(section.contains(dir), "({audio}, {mic}) wants {dir}: {sdp}");
        assert!(sdp.contains("a=group:BUNDLE 0 a\r\n"), "{sdp}");
    }
    let sdp = watch_offer(&mut ws, &h, "w3", false, false).await;
    assert!(!sdp.contains("m=audio"), "{sdp}");
    assert!(sdp.contains("a=group:BUNDLE 0\r\n"), "{sdp}");
}

#[tokio::test]
async fn canned_audio_section_mirrors_ustreamer() {
    let (_fake, mut ws, h) = start(av_opts(true, false)).await;
    let sdp = watch_offer(&mut ws, &h, "t3", true, false).await;
    let section = audio_section(&sdp).unwrap_or_else(|| panic!("no m=audio: {sdp}"));
    for line in ["a=mid:a", "a=rtpmap:111 OPUS/48000/2", "a=fmtp:111 sprop-stereo=1"] {
        assert!(section.contains(line), "{line}: {sdp}");
    }
    // The video section keeps mid 0 and comes first.
    assert!(sdp.find("a=mid:0").unwrap() < sdp.find("m=audio").unwrap(), "{sdp}");
}

#[tokio::test]
async fn custom_offer_sdp_is_used() {
    let (_fake, mut ws, h) =
        start(FakeOptions { offer_sdp: Some("v=0\r\ncustom\r\n".into()), ..Default::default() }).await;
    let w = plugin(&mut ws, &h, "t3", json!({"request":"watch","params":{}})).await;
    assert_eq!(w["jsep"]["sdp"], "v=0\r\ncustom\r\n");
}

async fn expect_error(ws: &mut Ws, tx: &str, code: u64) {
    let r = recv(ws).await;
    assert_eq!(r["janus"], "error", "{r}");
    assert_eq!(r["transaction"], tx);
    assert_eq!(r["error"]["code"], code, "{r}");
    assert!(r["error"]["reason"].is_string());
}

#[tokio::test]
async fn janus_rejects_wrong_or_missing_handle() {
    let (_fake, mut ws, h) = start(FakeOptions::default()).await;
    let mut m = msg(&h, "e1", json!({"request":"features"}));
    m["handle_id"] = json!(h.h + 1);
    send(&mut ws, m).await;
    expect_error(&mut ws, "e1", 459).await;
    let mut m = msg(&h, "e2", json!({"request":"features"}));
    m.as_object_mut().unwrap().remove("handle_id");
    send(&mut ws, m).await;
    expect_error(&mut ws, "e2", 459).await;
    send(
        &mut ws,
        json!({"janus":"trickle","session_id":h.s,"handle_id":h.h+1,"transaction":"e3","candidate":{"completed":true}}),
    )
    .await;
    expect_error(&mut ws, "e3", 459).await;
    send(&mut ws, json!({"janus":"hangup","session_id":h.s,"transaction":"e4"})).await;
    expect_error(&mut ws, "e4", 459).await;
    // A wrong session is 458.
    let mut m = msg(&h, "e5", json!({"request":"features"}));
    m["session_id"] = json!(h.s + 1);
    send(&mut ws, m).await;
    expect_error(&mut ws, "e5", 458).await;
    send(&mut ws, json!({"janus":"keepalive","session_id":h.s+1,"transaction":"e6"})).await;
    expect_error(&mut ws, "e6", 458).await;
    // The real ids still work.
    plugin(&mut ws, &h, "ok", json!({"request":"features"})).await;
}

#[tokio::test]
async fn janus_rejects_requests_before_create() {
    let fake = FakeKvmd::start(FakeOptions::default()).await.unwrap();
    let cookie = login(&fake).await;
    let mut ws = connect(&fake, Some(&cookie), true).await.unwrap();
    send(
        &mut ws,
        json!({"janus":"message","session_id":1,"handle_id":2,"transaction":"b1","body":{"request":"features"}}),
    )
    .await;
    expect_error(&mut ws, "b1", 458).await;
    send(&mut ws, json!({"janus":"attach","plugin":"janus.plugin.ustreamer","transaction":"b2"})).await;
    expect_error(&mut ws, "b2", 458).await;
}

#[tokio::test]
async fn janus_rejects_requests_after_detach_and_destroy() {
    let (_fake, mut ws, h) = start(FakeOptions::default()).await;
    send(&mut ws, json!({"janus":"detach","session_id":h.s,"handle_id":h.h,"transaction":"d1"})).await;
    assert_eq!(recv(&mut ws).await["janus"], "success");
    send(&mut ws, msg(&h, "d2", json!({"request":"features"}))).await;
    expect_error(&mut ws, "d2", 459).await;
    send(&mut ws, json!({"janus":"destroy","session_id":h.s,"transaction":"d3"})).await;
    assert_eq!(recv(&mut ws).await["janus"], "success");
    send(&mut ws, json!({"janus":"keepalive","session_id":h.s,"transaction":"d4"})).await;
    expect_error(&mut ws, "d4", 458).await;
    send(&mut ws, json!({"janus":"create","transaction":"d5"})).await;
    expect_error(&mut ws, "d5", 458).await;
}

#[tokio::test]
async fn janus_start_needs_answer_jsep_and_watch() {
    let (_fake, mut ws, h) = start(FakeOptions::default()).await;
    // No jsep.
    let ev = plugin(&mut ws, &h, "s1", json!({"request":"start"})).await;
    assert_eq!(ev["plugindata"]["data"]["error_code"], 400);
    // Answer without a prior watch.
    let mut m = msg(&h, "s2", json!({"request":"start"}));
    m["jsep"] = json!({"type":"answer","sdp":"v=0\r\n"});
    send(&mut ws, m).await;
    assert_eq!(recv(&mut ws).await["janus"], "ack");
    assert_eq!(recv(&mut ws).await["plugindata"]["data"]["error_code"], 400);
    // After watch, a jsep of the wrong type is still refused.
    plugin(&mut ws, &h, "s3", json!({"request":"watch","params":{}})).await;
    let mut m = msg(&h, "s4", json!({"request":"start"}));
    m["jsep"] = json!({"type":"offer","sdp":"v=0\r\n"});
    send(&mut ws, m).await;
    assert_eq!(recv(&mut ws).await["janus"], "ack");
    assert_eq!(recv(&mut ws).await["plugindata"]["data"]["error_code"], 400);
    // Nothing was accepted: the next frame is the reply to this keepalive, not a trickle.
    send(&mut ws, json!({"janus":"keepalive","session_id":h.s,"transaction":"s5"})).await;
    let r = recv(&mut ws).await;
    assert_eq!((r["janus"].as_str(), r["transaction"].as_str()), (Some("ack"), Some("s5")));
}

#[tokio::test]
async fn janus_malformed_frames() {
    let fake = FakeKvmd::start(FakeOptions::default()).await.unwrap();
    let cookie = login(&fake).await;
    let mut ws = connect(&fake, Some(&cookie), true).await.unwrap();
    ws.send(Message::text("not json")).await.unwrap();
    let r = recv(&mut ws).await;
    assert_eq!((r["janus"].as_str(), r["error"]["code"].as_u64()), (Some("error"), Some(454)));
    send(&mut ws, json!({"janus":"create"})).await;
    let r = recv(&mut ws).await;
    assert_eq!((r["janus"].as_str(), r["error"]["code"].as_u64()), (Some("error"), Some(456)));
    send(&mut ws, json!({"transaction":"m1"})).await;
    expect_error(&mut ws, "m1", 456).await;
    send(&mut ws, json!({"janus":"bogus","transaction":"m2"})).await;
    expect_error(&mut ws, "m2", 453).await;
}
