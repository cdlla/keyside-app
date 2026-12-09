//! Real WebRTC media from the fake: a plain GStreamer `webrtcbin` receiver driven over a raw Janus socket.

// rustls deprecates `ring::default_provider()` in favour of post-quantum providers; the fake pins `ring`
// explicitly (see server.rs), so the tests do the same.
#![cfg(feature = "webrtc")]
#![allow(deprecated)]
#![allow(dead_code)]

use std::sync::Arc;

use fake_kvmd::skip::{Need, skip};
use fake_kvmd::{FakeKvmd, FakeOptions};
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

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use gst::prelude::*;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

fn msg(h: &Handles, tx: &str, body: Value) -> Value {
    json!({"janus":"message","session_id":h.s,"handle_id":h.h,"transaction":tx,"body":body})
}

/// A `webrtcbin ! rtph264depay ! h264parse ! fakesink` receiver counting the buffers that reach the sink.
struct Receiver {
    pipeline: gst::Pipeline,
    rx: gst::Element,
    buffers: Arc<AtomicUsize>,
    candidates: UnboundedReceiver<(u32, String)>,
}

impl Receiver {
    fn new() -> Receiver {
        let pipeline = gst::Pipeline::new();
        let rx =
            gst::ElementFactory::make("webrtcbin").property_from_str("bundle-policy", "max-bundle").build().unwrap();
        let depay = gst::ElementFactory::make("rtph264depay").build().unwrap();
        let parse = gst::ElementFactory::make("h264parse").build().unwrap();
        let sink = gst::ElementFactory::make("fakesink").property("sync", false).build().unwrap();
        pipeline.add_many([&rx, &depay, &parse, &sink]).unwrap();
        gst::Element::link_many([&depay, &parse, &sink]).unwrap();

        let buffers = Arc::new(AtomicUsize::new(0));
        let count = buffers.clone();
        sink.static_pad("sink").unwrap().add_probe(gst::PadProbeType::BUFFER, move |_, _| {
            count.fetch_add(1, Ordering::SeqCst);
            gst::PadProbeReturn::Ok
        });
        let depay_sink = depay.static_pad("sink").unwrap();
        rx.connect_pad_added(move |_, pad| {
            if pad.direction() == gst::PadDirection::Src && !depay_sink.is_linked() {
                pad.link(&depay_sink).unwrap();
            }
        });
        let (tx, candidates) = unbounded_channel();
        rx.connect("on-ice-candidate", false, move |args| {
            let _ = tx.send((args[1].get::<u32>().unwrap(), args[2].get::<String>().unwrap()));
            None
        });
        pipeline.set_state(gst::State::Playing).unwrap();
        Receiver { pipeline, rx, buffers, candidates }
    }

    /// Applies the offer and returns the answer SDP.
    fn answer(&self, offer_sdp: &str) -> String {
        let sdp = gst_sdp::SDPMessage::parse_buffer(offer_sdp.as_bytes()).unwrap();
        let offer = gst_webrtc::WebRTCSessionDescription::new(gst_webrtc::WebRTCSDPType::Offer, sdp);
        let p = gst::Promise::new();
        self.rx.emit_by_name::<()>("set-remote-description", &[&offer, &p]);
        p.wait();
        let p = gst::Promise::new();
        self.rx.emit_by_name::<()>("create-answer", &[&None::<gst::Structure>, &p]);
        p.wait();
        let reply = p.get_reply().unwrap();
        let answer = reply.get::<gst_webrtc::WebRTCSessionDescription>("answer").unwrap();
        self.rx.emit_by_name::<()>("set-local-description", &[&answer, &None::<gst::Promise>]);
        answer.sdp().to_string()
    }
}

impl Drop for Receiver {
    fn drop(&mut self) {
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn receiver_gets_h264_buffers_over_webrtc() {
    gst::init().unwrap();
    for f in ["webrtcbin", "nicesrc", "rtph264depay", "h264parse"] {
        if gst::ElementFactory::find(f).is_none() {
            skip(
                "receiver_gets_h264_buffers_over_webrtc",
                Need::GstElements,
                &format!("GStreamer element `{f}` is missing"),
            );
            return;
        }
    }
    if fake_kvmd::netcheck::skip_without_self_udp("receiver_gets_h264_buffers_over_webrtc") {
        return;
    }
    let fake = FakeKvmd::start(FakeOptions { webrtc_media: true, ..Default::default() }).await.unwrap();
    let cookie = login(&fake).await;
    let mut ws = connect(&fake, Some(&cookie), true).await.unwrap();
    let h = open(&mut ws).await;

    send(&mut ws, msg(&h, "w", json!({"request":"watch","params":{"audio":false,"mic":false,"camera":false}}))).await;
    assert_eq!(recv(&mut ws).await["janus"], "ack");
    let ev = recv(&mut ws).await;
    assert_eq!(ev["plugindata"]["data"]["result"]["status"], "started");
    assert_eq!(ev["jsep"]["type"], "offer");
    let offer = ev["jsep"]["sdp"].as_str().unwrap().to_string();
    assert!(offer.contains("H264/90000") && offer.contains("packetization-mode=1"), "{offer}");
    assert!(offer.contains("profile-level-id=42c0"), "constrained baseline: {offer}");
    assert!(!offer.contains("a=candidate"), "the offer carries no candidates: {offer}");

    // The first message after `watch` was the offer, so no trickle preceded it.
    let offer_mids: Vec<String> =
        offer.lines().filter_map(|l| l.strip_prefix("a=mid:")).map(|m| m.trim().to_string()).collect();
    assert!(!offer_mids.is_empty());
    let mut receiver = Receiver::new();
    let answer = receiver.answer(&offer);
    let mut start = msg(&h, "s", json!({"request":"start"}));
    start["jsep"] = json!({"type":"answer","sdp":answer});
    send(&mut ws, start).await;

    let deadline = Instant::now() + Duration::from_secs(10);
    let (mut server_candidates, mut completed) = (0, false);
    while receiver.buffers.load(Ordering::SeqCst) < 10 {
        assert!(
            Instant::now() < deadline,
            "only {} buffers; server candidates {server_candidates}",
            receiver.buffers.load(Ordering::SeqCst)
        );
        tokio::select! {
            Some((mline, cand)) = receiver.candidates.recv() => {
                if !cand.is_empty() {
                    send(&mut ws, json!({"janus":"trickle","session_id":h.s,"handle_id":h.h,"transaction":"c",
                        "candidate":{"candidate":cand,"sdpMid":mline.to_string(),"sdpMLineIndex":mline}})).await;
                }
            }
            v = recv(&mut ws) => {
                if v["janus"] == "trickle" {
                    let c = &v["candidate"];
                    if c["completed"] == true {
                        completed = true;
                    } else {
                        server_candidates += 1;
                        assert!(
                            offer_mids.iter().any(|m| c["sdpMid"] == m.as_str()),
                            "sdpMid {} is not an m-line mid of the offer {offer_mids:?}", c["sdpMid"]
                        );
                        let mline = c["sdpMLineIndex"].as_u64().unwrap() as u32;
                        receiver.rx.emit_by_name::<()>("add-ice-candidate", &[&mline, &c["candidate"].as_str().unwrap()]);
                    }
                }
            }
            _ = tokio::time::sleep(Duration::from_millis(100)) => {}
        }
    }
    assert!(server_candidates > 0, "no trickled candidates from the server");
    assert!(completed, "no completed marker from the server");
}
