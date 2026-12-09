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
        match tokio::time::timeout(std::time::Duration::from_secs(20), ws.next())
            .await
            .expect("timeout waiting for a Janus message (20 s)")
        {
            Some(Ok(Message::Text(t))) => return serde_json::from_str(t.as_str()).unwrap(),
            Some(Ok(_)) => {}
            other => panic!("socket ended: {other:?}"),
        }
    }
}

/// The next Janus message that isn't a `trickle`: candidates the fake gathers arrive unsolicited and interleave with
/// replies once the offer is out.
async fn recv_reply(ws: &mut Ws) -> Value {
    loop {
        let v = recv(ws).await;
        if v["janus"] != "trickle" {
            return v;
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

/// A `webrtcbin ! rtph264depay ! h264parse ! fakesink` receiver counting the video buffers that reach the sink.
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
            if pad.direction() == gst::PadDirection::Src
                && media_of(pad) != "audio"
                && !is_opus(pad)
                && !depay_sink.is_linked()
            {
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

/// Audio samples a receiver decoded: how many, and the caps of the first.
#[derive(Default)]
struct AudioSeen {
    samples: AtomicUsize,
    first_caps: std::sync::Mutex<Option<gst::Caps>>,
}

/// A receiver with an Opus branch: an audio pad goes to `rtpopusdepay ! opusdec ! appsink`, the video pad to the
/// H.264 chain of [`Receiver::new`].
fn receiver_with_audio() -> (Receiver, Arc<AudioSeen>) {
    let receiver = Receiver::new();
    let seen = Arc::new(AudioSeen::default());
    let (weak, s) = (receiver.pipeline.downgrade(), seen.clone());
    // `Receiver::new`'s handler takes the video pad; this one takes Opus pads.
    receiver.rx.connect_pad_added(move |_, pad| {
        let Some(pipeline) = weak.upgrade() else { return };
        if pad.direction() != gst::PadDirection::Src || pad.is_linked() || !is_opus(pad) {
            return;
        }
        let depay = gst::ElementFactory::make("rtpopusdepay").build().unwrap();
        let dec = gst::ElementFactory::make("opusdec").build().unwrap();
        let sink = gst_app::AppSink::builder().sync(false).build();
        let s = s.clone();
        sink.set_callbacks(
            gst_app::AppSinkCallbacks::builder()
                .new_sample(move |sink| {
                    let sample = sink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                    let mut first = s.first_caps.lock().unwrap();
                    if first.is_none() {
                        *first = sample.caps_owned();
                    }
                    s.samples.fetch_add(1, Ordering::SeqCst);
                    Ok(gst::FlowSuccess::Ok)
                })
                .build(),
        );
        pipeline.add_many([&depay, &dec, sink.upcast_ref()]).unwrap();
        gst::Element::link_many([&depay, &dec, sink.upcast_ref()]).unwrap();
        for e in [&depay, &dec, sink.upcast_ref()] {
            e.sync_state_with_parent().unwrap();
        }
        pad.link(&depay.static_pad("sink").unwrap()).unwrap();
    });
    (receiver, seen)
}

fn rtp_field(pad: &gst::Pad, field: &str) -> String {
    let caps = pad.current_caps().unwrap_or_else(|| pad.query_caps(None));
    caps.structure(0).and_then(|s| s.get::<String>(field).ok()).unwrap_or_default()
}

/// The `media` field of an RTP pad's caps (`video`, `audio`).
fn media_of(pad: &gst::Pad) -> String {
    rtp_field(pad, "media")
}

fn is_opus(pad: &gst::Pad) -> bool {
    rtp_field(pad, "encoding-name").eq_ignore_ascii_case("OPUS")
}

impl Receiver {
    /// Applies the offer and returns the answer SDP. With `mic`, the viewer's order (spec 5.4, preflight A6): after
    /// the remote offer is set, `audiotestsrc ! … ! rtpopuspay pt=111` goes into a `sink_<mline>` pad requested for
    /// the audio m-line, whose transceiver gets a sending direction from the offer's, then the answer is made.
    fn answer_with(&self, offer_sdp: &str, mic: bool) -> String {
        if !mic {
            return self.answer(offer_sdp);
        }
        let sdp = gst_sdp::SDPMessage::parse_buffer(offer_sdp.as_bytes()).unwrap();
        let offer = gst_webrtc::WebRTCSessionDescription::new(gst_webrtc::WebRTCSDPType::Offer, sdp);
        let p = gst::Promise::new();
        self.rx.emit_by_name::<()>("set-remote-description", &[&offer, &p]);
        p.wait();

        let (mline, direction) = audio_section(offer_sdp).expect("the offer has an audio section");
        let src = gst::ElementFactory::make("audiotestsrc").property("is-live", true).build().unwrap();
        let convert = gst::ElementFactory::make("audioconvert").build().unwrap();
        let resample = gst::ElementFactory::make("audioresample").build().unwrap();
        let raw = gst::ElementFactory::make("capsfilter")
            .property("caps", gst::Caps::builder("audio/x-raw").field("rate", 48000i32).field("channels", 1i32).build())
            .build()
            .unwrap();
        let enc = gst::ElementFactory::make("opusenc").build().unwrap();
        let pay = gst::ElementFactory::make("rtpopuspay").property("pt", 111u32).build().unwrap();
        let chain = [&src, &convert, &resample, &raw, &enc, &pay];
        self.pipeline.add_many(chain).unwrap();
        gst::Element::link_many(chain).unwrap();
        let ours = if direction == "recvonly" {
            gst_webrtc::WebRTCRTPTransceiverDirection::Sendonly
        } else {
            gst_webrtc::WebRTCRTPTransceiverDirection::Sendrecv
        };
        // As the viewer's `mic_sink`: newer webrtcbin (1.28) made a `recvonly` transceiver for the m-line when
        // the offer was set and refuses a sink pad for it until the direction allows sending, so the direction
        // goes first, then the pad. GStreamer 1.24 has no transceiver until `create-answer`: the pad brings one,
        // then gets its direction.
        let existing = (0..)
            .map_while(|i: i32| {
                self.rx.emit_by_name::<Option<gst_webrtc::WebRTCRTPTransceiver>>("get-transceiver", &[&i])
            })
            .find(|t| t.mlineindex() == mline);
        if let Some(transceiver) = &existing {
            transceiver.set_property("direction", ours);
        }
        let sink = self.rx.request_pad_simple(&format!("sink_{mline}")).expect("sink_<mline> pad");
        if existing.is_none() {
            let transceiver = sink
                .property::<Option<gst_webrtc::WebRTCRTPTransceiver>>("transceiver")
                .expect("the sink_<mline> pad has a transceiver");
            transceiver.set_property("direction", ours);
        }
        pay.static_pad("src").unwrap().link(&sink).unwrap();
        for e in chain {
            e.sync_state_with_parent().unwrap();
        }

        let p = gst::Promise::new();
        self.rx.emit_by_name::<()>("create-answer", &[&None::<gst::Structure>, &p]);
        p.wait();
        let reply = p.get_reply().unwrap();
        let answer = reply.get::<gst_webrtc::WebRTCSessionDescription>("answer").unwrap();
        self.rx.emit_by_name::<()>("set-local-description", &[&answer, &None::<gst::Promise>]);
        answer.sdp().to_string()
    }
}

/// The audio m-line's index and its direction attribute (`sendrecv` when absent, RFC 4566).
fn audio_section(sdp: &str) -> Option<(u32, String)> {
    let sections: Vec<&str> = sdp.split("\r\nm=").skip(1).collect();
    let (i, section) = sections.iter().enumerate().find(|(_, s)| s.starts_with("audio "))?;
    let direction = section
        .lines()
        .filter_map(|l| l.strip_prefix("a="))
        .find(|a| ["sendrecv", "sendonly", "recvonly", "inactive"].contains(a))
        .unwrap_or("sendrecv");
    Some((i as u32, direction.to_string()))
}

/// The text of the audio m-line's section.
fn audio_text(sdp: &str) -> String {
    sdp.split("\r\nm=").find(|s| s.starts_with("audio ")).unwrap_or_default().to_string()
}

/// True, after printing the skip line, when a GStreamer element the audio tests need is missing.
fn skip_without_audio_elements(test: &str) -> bool {
    gst::init().unwrap();
    let elements = [
        "webrtcbin",
        "nicesrc",
        "rtph264depay",
        "h264parse",
        "opusenc",
        "opusdec",
        "rtpopuspay",
        "rtpopusdepay",
        "audiotestsrc",
        "audioconvert",
        "audioresample",
    ];
    for f in elements {
        if gst::ElementFactory::find(f).is_none() {
            skip(test, Need::GstElements, &format!("GStreamer element `{f}` is missing"));
            return true;
        }
    }
    false
}

fn fake_opts(audio: bool, mic: bool, webrtc_media: bool) -> FakeOptions {
    FakeOptions {
        janus: fake_kvmd::JanusOptions { audio, mic, ..Default::default() },
        webrtc_media,
        ..Default::default()
    }
}

/// Logs in, opens a Janus handle, watches with `params` and returns the socket, the handles and the offer SDP.
async fn watch(fake: &FakeKvmd, params: Value) -> (Ws, Handles, String) {
    let cookie = login(fake).await;
    let mut ws = connect(fake, Some(&cookie), true).await.unwrap();
    let h = open(&mut ws).await;
    send(&mut ws, msg(&h, "w", json!({"request":"watch","params":params}))).await;
    assert_eq!(recv(&mut ws).await["janus"], "ack");
    let ev = recv(&mut ws).await;
    assert_eq!(ev["plugindata"]["data"]["result"]["status"], "started", "{ev}");
    assert_eq!(ev["jsep"]["type"], "offer");
    let offer = ev["jsep"]["sdp"].as_str().unwrap().to_string();
    (ws, h, offer)
}

/// Sends `start` with the answer, then trades candidates with the fake until `done` holds; panics after 10 s with
/// `what()`.
async fn run_until(
    ws: &mut Ws,
    h: &Handles,
    receiver: &mut Receiver,
    answer: &str,
    done: impl Fn() -> bool,
    what: impl Fn() -> String,
) {
    let mut start = msg(h, "s", json!({"request":"start"}));
    start["jsep"] = json!({"type":"answer","sdp":answer});
    send(ws, start).await;
    let deadline = Instant::now() + Duration::from_secs(10);
    while !done() {
        assert!(Instant::now() < deadline, "{}", what());
        tokio::select! {
            Some((mline, cand)) = receiver.candidates.recv() => {
                if !cand.is_empty() {
                    send(ws, json!({"janus":"trickle","session_id":h.s,"handle_id":h.h,"transaction":"c",
                        "candidate":{"candidate":cand,"sdpMid":mline.to_string(),"sdpMLineIndex":mline}})).await;
                }
            }
            v = recv(ws) => {
                let c = &v["candidate"];
                if v["janus"] == "trickle" && c["completed"] != true {
                    let mline = c["sdpMLineIndex"].as_u64().unwrap() as u32;
                    receiver.rx.emit_by_name::<()>("add-ice-candidate", &[&mline, &c["candidate"].as_str().unwrap()]);
                }
            }
            _ = tokio::time::sleep(Duration::from_millis(100)) => {}
        }
    }
}

/// UDP-free: the real offer's audio section has the canned offer's direction for every watch, and carries Opus 111
/// stereo after the video m-line.
#[tokio::test(flavor = "multi_thread")]
async fn real_offer_audio_matches_canned() {
    if skip_without_audio_elements("real_offer_audio_matches_canned") {
        return;
    }
    // (fake audio, fake mic, watch audio, watch mic) -> expected direction of the audio section.
    let cases = [
        ((true, true, true, true), Some("sendrecv")),
        ((true, true, true, false), Some("sendonly")),
        ((true, true, false, true), Some("recvonly")),
        ((true, false, true, true), Some("sendonly")),
        ((false, true, true, true), Some("recvonly")),
        ((true, true, false, false), None),
        ((false, false, true, true), None),
    ];
    for ((fa, fm, wa, wm), want) in cases {
        let params = json!({"audio": wa, "mic": wm, "camera": false});
        let mut directions = Vec::new();
        for real in [true, false] {
            let fake = FakeKvmd::start(fake_opts(fa, fm, real)).await.unwrap();
            let (_ws, _h, offer) = watch(&fake, params.clone()).await;
            assert!(offer.contains("\r\nm=video "), "{offer}");
            if real {
                if want.is_some() {
                    let audio = audio_text(&offer);
                    assert!(audio.contains("OPUS/48000/2"), "case {:?}: {audio}", (fa, fm, wa, wm));
                    // Bundled after video: port 0 with `a=bundle-only`.
                    assert!(audio.contains(" UDP/TLS/RTP/SAVPF 111\r\n"), "{audio}");
                    assert!(offer.find("m=video").unwrap() < offer.find("m=audio").unwrap(), "{offer}");
                }
                assert!(!offer.contains("a=candidate"), "the offer carries no candidates: {offer}");
            }
            directions.push(audio_section(&offer).map(|(_, d)| d));
        }
        let want = want.map(str::to_string);
        assert_eq!(directions, vec![want.clone(), want], "case {:?}", (fa, fm, wa, wm));
    }
}

/// UDP-free (preflight A6): a mic pad requested after the remote offer is set takes the offer's audio m-line, so
/// the answer sends on it: `sendrecv` against a `sendrecv` offer, `sendonly` against `recvonly`. The fake accepts
/// the answer.
#[tokio::test(flavor = "multi_thread")]
async fn mic_pad_after_remote_offer_answers_on_the_audio_line() {
    if skip_without_audio_elements("mic_pad_after_remote_offer_answers_on_the_audio_line") {
        return;
    }
    for ((fa, fm), offered, answered) in
        [((true, true), "sendrecv", "sendrecv"), ((false, true), "recvonly", "sendonly")]
    {
        let fake = FakeKvmd::start(fake_opts(fa, fm, true)).await.unwrap();
        let (mut ws, h, offer) = watch(&fake, json!({"audio": fa, "mic": fm, "camera": false})).await;
        assert_eq!(audio_section(&offer).map(|(_, d)| d).as_deref(), Some(offered), "{offer}");
        let receiver = Receiver::new();
        let answer = receiver.answer_with(&offer, true);
        let (mline, direction) = audio_section(&answer).expect("the answer has an audio section");
        assert_eq!((mline, direction.as_str()), (1, answered), "{answer}");
        assert!(audio_text(&answer).contains("OPUS/48000"), "{answer}");
        let mut start = msg(&h, "s", json!({"request":"start"}));
        start["jsep"] = json!({"type":"answer","sdp":answer});
        send(&mut ws, start).await;
        // The fake's candidates for the offer trickle from its own thread and may come before, between or after
        // the replies to `start`.
        assert_eq!(recv_reply(&mut ws).await["janus"], "ack");
        assert_eq!(recv_reply(&mut ws).await["plugindata"]["data"]["result"]["status"], "started");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn receiver_gets_opus_audio_over_webrtc() {
    if skip_without_audio_elements("receiver_gets_opus_audio_over_webrtc") {
        return;
    }
    if fake_kvmd::netcheck::skip_without_self_udp("receiver_gets_opus_audio_over_webrtc") {
        return;
    }
    let fake = FakeKvmd::start(fake_opts(true, false, true)).await.unwrap();
    let (mut ws, h, offer) = watch(&fake, json!({"audio": true, "mic": false, "camera": false})).await;
    let (mut receiver, seen) = receiver_with_audio();
    let answer = receiver.answer(&offer);
    let samples = || seen.samples.load(Ordering::SeqCst);
    run_until(&mut ws, &h, &mut receiver, &answer, || samples() >= 10, || format!("only {} audio samples", samples()))
        .await;
    let caps = seen.first_caps.lock().unwrap().clone().expect("the first sample has caps");
    let s = caps.structure(0).unwrap();
    assert_eq!(s.get::<i32>("rate").unwrap(), 48000, "{caps}");
    assert_eq!(s.get::<i32>("channels").unwrap(), 2, "{caps}");
}

#[tokio::test(flavor = "multi_thread")]
async fn fake_counts_mic_buffers() {
    if skip_without_audio_elements("fake_counts_mic_buffers") {
        return;
    }
    if fake_kvmd::netcheck::skip_without_self_udp("fake_counts_mic_buffers") {
        return;
    }
    let fake = FakeKvmd::start(fake_opts(false, true, true)).await.unwrap();
    let (mut ws, h, offer) = watch(&fake, json!({"audio": false, "mic": true, "camera": false})).await;
    let mut receiver = Receiver::new();
    let answer = receiver.answer_with(&offer, true);
    run_until(
        &mut ws,
        &h,
        &mut receiver,
        &answer,
        || fake.mic_buffers() >= 10,
        || format!("the fake counted {} mic buffers", fake.mic_buffers()),
    )
    .await;
}
