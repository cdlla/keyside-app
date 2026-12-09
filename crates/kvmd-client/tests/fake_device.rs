//! The fake's device model (ATX, MSD, GPIO, HID and streamer settings), driven with raw requests.

mod common;

use std::time::Duration;

use common::ms;
use fake_kvmd::{FakeKvmd, FakeOptions};
use futures_util::StreamExt;
use http::Method;
use kvmd_client::auth::AuthToken;
use kvmd_client::http::https_request;
use kvmd_client::proto::device::{AtxState, GpioState, MsdState, StreamerSettings};
use kvmd_client::proto::kvmd::{HidState, KvmdEvent, parse_kvmd_text};
use kvmd_client::tls::{Endpoint, Fingerprint};
use kvmd_client::ws::connect_ws;
use serde_json::Value;
use tokio_tungstenite::tungstenite::Message;

struct Dev {
    fake: FakeKvmd,
    ep: Endpoint,
    pin: Fingerprint,
    token: AuthToken,
}

impl Dev {
    async fn start(opts: FakeOptions) -> Dev {
        let (fake, ep, pin) = common::start(opts).await;
        let token = common::token(&ep, &pin).await;
        Dev { fake, ep, pin, token }
    }

    async fn request(&self, method: Method, path: &str, cookie: bool) -> (u16, Vec<u8>) {
        let c = self.token.cookie_header();
        let headers: &[(&str, &str)] = if cookie { &[("Cookie", &c)] } else { &[] };
        let r = https_request(&self.ep, &self.pin, method, path, headers, Vec::new()).await.unwrap();
        (r.status, r.body)
    }

    /// `POST path` with the cookie; the body parsed as JSON (`Null` when empty).
    async fn post(&self, path: &str) -> (u16, Value) {
        let (status, body) = self.request(Method::POST, path, true).await;
        (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
    }

    /// Text events sent on `/api/ws` during the first 500 ms.
    async fn ws_events(&self) -> Vec<(String, Value)> {
        let mut ws = connect_ws(&self.ep, &self.pin, "/api/ws?stream=0", Some(&self.token)).await.unwrap();
        let mut out = Vec::new();
        let deadline = tokio::time::Instant::now() + ms(500);
        while let Ok(Some(Ok(msg))) = tokio::time::timeout_at(deadline, ws.next()).await {
            if let Message::Text(t) = msg {
                let v: Value = serde_json::from_str(&t).unwrap();
                out.push((v["event_type"].as_str().unwrap().to_string(), v["event"].clone()));
            }
        }
        out
    }
}

fn error_of(v: &Value) -> &str {
    v["result"]["error"].as_str().unwrap_or("")
}

fn find<'a>(events: &'a [(String, Value)], ty: &str) -> &'a Value {
    &events.iter().find(|(t, _)| t == ty).unwrap_or_else(|| panic!("no {ty} event")).1
}

#[tokio::test(flavor = "multi_thread")]
async fn fake_sends_full_device_events_on_connect() {
    let d = Dev::start(Default::default()).await;
    let events = d.ws_events().await;
    let types: Vec<&str> = events.iter().map(|(t, _)| t.as_str()).collect();
    for ty in ["loop", "hid", "streamer", "gpio", "atx", "msd"] {
        assert!(types.contains(&ty), "{ty} missing from {types:?}");
    }
    assert_eq!(find(&events, "atx")["enabled"], true);

    // The client's own parsers accept every event.
    let mut atx = AtxState::default();
    atx.apply(find(&events, "atx"));
    assert!(atx.enabled && !atx.busy && !atx.power_led && !atx.hdd_led);

    let mut msd = MsdState::default();
    msd.apply(find(&events, "msd"));
    assert!(msd.enabled && msd.online);
    let storage = msd.storage.as_ref().unwrap();
    assert_eq!(storage.images.keys().collect::<Vec<_>>(), ["debian.iso", "static.img"]);
    assert_eq!(storage.images["debian.iso"].size, 657457152);
    assert!(!storage.images["debian.iso"].writable && storage.images["debian.iso"].removable);
    assert!(storage.images["static.img"].writable && !storage.images["static.img"].removable);
    assert_eq!((storage.parts[""].size, storage.parts[""].free), (30000000000, 20000000000));
    let drive = msd.drive.as_ref().unwrap();
    assert!(drive.image.is_none() && !drive.connected && drive.cdrom && !drive.rw);

    let mut gpio = GpioState::default();
    gpio.apply(find(&events, "gpio"));
    assert_eq!(gpio.model.table.len(), 4, "relay row, separator, led row, Button row");
    assert!(gpio.model.outputs["relay1"].switch);
    assert_eq!(gpio.model.outputs["button1"].pulse_delay, 0.1);
    assert!(!gpio.outputs["relay1"].state);

    let mut streamer = StreamerSettings::default();
    let text = serde_json::json!({"event_type": "streamer", "event": find(&events, "streamer")}).to_string();
    let KvmdEvent::Streamer(patch) = parse_kvmd_text(&text).unwrap() else { panic!("not a streamer event") };
    streamer.apply(patch.settings.as_ref().unwrap());
    assert!(streamer.features.quality && !streamer.features.resolution && streamer.features.h264);
    assert_eq!((streamer.limits.desired_fps.min, streamer.limits.desired_fps.max), (0, 70));
    assert_eq!(streamer.params.quality, Some(80));
    assert_eq!(streamer.params.desired_fps, Some(40));
    assert_eq!(streamer.params.h264_bitrate, Some(5000));
    assert_eq!(streamer.params.h264_gop, Some(30));

    let text = serde_json::json!({"event_type": "hid", "event": find(&events, "hid")}).to_string();
    let KvmdEvent::Hid(patch) = parse_kvmd_text(&text).unwrap() else { panic!("not a hid event") };
    let mut hid = HidState::default();
    hid.apply(&patch);
    assert_eq!(hid.connected, None);
    assert_eq!(hid.mouse_outputs.available, ["usb", "usb_rel"]);
    assert_eq!(hid.mouse_outputs.active, "usb");
    assert!(hid.keyboard_outputs.available.is_empty());
    assert!(hid.jiggler.enabled && !hid.jiggler.active && hid.jiggler.interval == 60);
}

#[tokio::test(flavor = "multi_thread")]
async fn fake_atx_power_on_then_busy() {
    let d = Dev::start(Default::default()).await;
    assert_eq!(d.post("/api/atx/power?action=on").await.0, 200);
    assert!(d.fake.atx_power_led());
    assert_eq!(d.post("/api/atx/power?action=on").await.0, 200);
    assert!(d.fake.atx_power_led(), "on leaves a lit LED alone");
    let (status, v) = d.post("/api/atx/power?action=bogus").await;
    assert_eq!((status, error_of(&v)), (400, "ValidatorError"));

    d.fake.set_atx_busy(true);
    let (status, v) = d.post("/api/atx/click?button=reset").await;
    assert_eq!((status, error_of(&v)), (409, "AtxIsBusyError"));
    d.fake.set_atx_busy(false);
    assert_eq!(d.post("/api/atx/click?button=power_long").await.0, 200);
    assert!(!d.fake.atx_power_led());
    assert_eq!(d.fake.device_requests()[0], ("POST".to_string(), "/api/atx/power?action=on".to_string()));
}

#[tokio::test(flavor = "multi_thread")]
async fn fake_atx_disabled_refuses_actions() {
    let d = Dev::start(FakeOptions { atx: false, ..Default::default() }).await;
    assert_eq!(find(&d.ws_events().await, "atx")["enabled"], false);
    let (status, v) = d.post("/api/atx/click?button=power").await;
    assert_eq!((status, error_of(&v)), (400, "AtxDisabledError"));
    assert_eq!(v["result"]["error_msg"], "ATX is disabled");
}

#[tokio::test(flavor = "multi_thread")]
async fn fake_msd_select_connect_remove_rules() {
    let d = Dev::start(Default::default()).await;
    let (status, v) = d.post("/api/msd/set_connected?connected=1").await;
    assert_eq!((status, error_of(&v)), (400, "MsdImageNotSelected"));

    assert_eq!(d.post("/api/msd/set_params?image=debian.iso&cdrom=1&rw=1").await.0, 200);
    let drive = d.fake.msd_drive();
    assert_eq!(drive["image"]["name"], "debian.iso");
    assert_eq!((drive["cdrom"].clone(), drive["rw"].clone()), (Value::Bool(true), Value::Bool(false)));

    assert_eq!(d.post("/api/msd/set_connected?connected=1").await.0, 200);
    let (status, v) = d.post("/api/msd/remove?image=debian.iso").await;
    assert_eq!((status, error_of(&v)), (400, "MsdConnectedError"));
    assert_eq!(v["result"]["error_msg"], "MSD is connected to Server, but shouldn't for this operation");
    let (status, v) = d.post("/api/msd/set_params?image=").await;
    assert_eq!((status, error_of(&v)), (400, "MsdConnectedError"));
    assert_eq!(d.post("/api/msd/set_connected?connected=0").await.0, 200);
    let (status, v) = d.post("/api/msd/set_connected?connected=0").await;
    assert_eq!((status, error_of(&v)), (400, "MsdDisconnectedError"));

    let (status, v) = d.post("/api/msd/remove?image=static.img").await;
    assert_eq!((status, error_of(&v)), (400, "MsdImageStaticError"));
    let (status, v) = d.post("/api/msd/set_params?image=nope.iso").await;
    assert_eq!((status, error_of(&v)), (400, "MsdUnknownImageError"));

    // static.img is writable but not removable: rw survives when cdrom is off.
    assert_eq!(d.post("/api/msd/set_params?image=static.img&cdrom=0&rw=1").await.0, 200);
    assert_eq!(d.fake.msd_drive()["rw"], true);
    assert_eq!(d.post("/api/msd/set_params?image=debian.iso").await.0, 200);
    assert_eq!(d.post("/api/msd/remove?image=debian.iso").await.0, 200);
    assert_eq!(d.fake.msd_images(), ["static.img"]);
    assert_eq!(d.fake.msd_drive()["image"], Value::Null, "removing the selected image ejects it");
}

#[tokio::test(flavor = "multi_thread")]
async fn fake_msd_disabled_sends_disabled_plugin_state() {
    let d = Dev::start(FakeOptions { msd: false, ..Default::default() }).await;
    let msd = find(&d.ws_events().await, "msd").clone();
    assert_eq!(
        msd,
        serde_json::json!({"enabled": false, "online": false, "busy": false, "storage": null, "drive": null})
    );
    let (status, v) = d.post("/api/msd/set_connected?connected=1").await;
    assert_eq!((status, error_of(&v)), (400, "MsdDisabledError"));
}

#[tokio::test(flavor = "multi_thread")]
async fn fake_streamer_params_and_h264_absent() {
    let d = Dev::start(Default::default()).await;
    assert_eq!(d.post("/api/streamer/set_params?quality=70").await.0, 200);
    assert_eq!(d.fake.streamer_params()["quality"], 70);
    assert_eq!(d.post("/api/streamer/set_params?desired_fps=100").await.0, 200);
    assert_eq!(d.fake.streamer_params()["desired_fps"], 40, "out of limits is ignored");
    assert_eq!(d.post("/api/streamer/set_params?h264_bitrate=1000").await.0, 200);
    assert_eq!(d.fake.streamer_params()["h264_bitrate"], 1000);
    assert_eq!(d.post("/api/streamer/set_params?quality=0").await.0, 400);
    assert_eq!(d.post("/api/streamer/set_params?quality=abc").await.0, 400);
    let (status, v) = d.post("/api/streamer/set_params?resolution=1920x1080").await;
    assert_eq!((status, error_of(&v)), (400, "StreamerResolutionNotSupported"));

    let d = Dev::start(FakeOptions { features_h264: false, ..Default::default() }).await;
    let (status, v) = d.post("/api/streamer/set_params?h264_bitrate=1000").await;
    assert_eq!((status, error_of(&v)), (400, "StreamerH264NotSupported"));
    assert_eq!(v["result"]["error_msg"], "This streamer does not support H264");
    assert!(d.fake.streamer_params().get("h264_bitrate").is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn fake_hid_settings() {
    let d = Dev::start(Default::default()).await;
    assert_eq!(d.post("/api/hid/set_params?mouse_output=usb_rel&jiggler=1").await.0, 200);
    assert!(d.fake.jiggler_active());
    let events = d.ws_events().await;
    assert_eq!(find(&events, "hid")["mouse"]["absolute"], false);
    assert_eq!(find(&events, "hid")["mouse"]["outputs"]["active"], "usb_rel");
    assert_eq!(d.post("/api/hid/set_params?keyboard_output=ps2&mouse_output=ps2").await.0, 200, "unavailable");
    assert_eq!(find(&d.ws_events().await, "hid")["mouse"]["absolute"], false);
    assert_eq!(d.post("/api/hid/set_params?mouse_output=bogus").await.0, 400);
    assert_eq!(d.post("/api/hid/set_connected?connected=0").await.0, 200);
    assert_eq!(d.post("/api/hid/reset").await.0, 200);

    let d = Dev::start(FakeOptions { hid_connected: Some(true), ..Default::default() }).await;
    assert_eq!(d.post("/api/hid/set_connected?connected=0").await.0, 200);
    assert_eq!(find(&d.ws_events().await, "hid")["connected"], false);
}

#[tokio::test(flavor = "multi_thread")]
async fn fake_gpio_switch_and_pulse() {
    let d = Dev::start(Default::default()).await;
    assert_eq!(d.post("/api/gpio/switch?channel=relay1&state=1").await.0, 200);
    assert_eq!(d.fake.gpio_output("relay1"), Some(true));
    let (status, v) = d.post("/api/gpio/pulse?channel=relay1").await;
    assert_eq!((status, error_of(&v)), (400, "GpioPulseNotSupported"));
    let (status, v) = d.post("/api/gpio/switch?channel=button1&state=1").await;
    assert_eq!((status, error_of(&v)), (400, "GpioSwitchNotSupported"));
    let (status, v) = d.post("/api/gpio/switch?channel=nope&state=1").await;
    assert_eq!((status, error_of(&v)), (400, "GpioChannelNotFoundError"));
    assert_eq!(d.post("/api/gpio/pulse?channel=button1&delay=0.5").await.0, 200);
    assert_eq!(d.fake.gpio_output("button1"), Some(false));
    assert_eq!(d.fake.gpio_output("led1"), None);

    let d = Dev::start(FakeOptions { gpio: false, ..Default::default() }).await;
    assert_eq!(find(&d.ws_events().await, "gpio")["model"]["view"]["table"], serde_json::json!([]));
}

#[tokio::test(flavor = "multi_thread")]
async fn fake_state_changes_broadcast_full_events() {
    let d = Dev::start(Default::default()).await;
    let mut ws = connect_ws(&d.ep, &d.pin, "/api/ws?stream=0", Some(&d.token)).await.unwrap();
    // Skip the initial burst (loop, hid, streamer, gpio, atx, msd, hid_keymaps).
    for _ in 0..7 {
        ws.next().await.unwrap().unwrap();
    }
    d.fake.set_atx_leds(true, true);
    let msg = tokio::time::timeout(Duration::from_secs(2), ws.next()).await.unwrap().unwrap().unwrap();
    let v: Value = serde_json::from_str(msg.to_text().unwrap()).unwrap();
    assert_eq!(v["event_type"], "atx");
    assert_eq!(v["event"]["enabled"], true, "a full event");
    assert_eq!(v["event"]["leds"], serde_json::json!({"power": true, "hdd": true}));

    d.fake.send_event(r#"{"event_type":"atx","event":{"busy":true}}"#);
    let msg = tokio::time::timeout(Duration::from_secs(2), ws.next()).await.unwrap().unwrap().unwrap();
    assert_eq!(msg.to_text().unwrap(), r#"{"event_type":"atx","event":{"busy":true}}"#);
}

#[tokio::test(flavor = "multi_thread")]
async fn fake_minimal_has_no_device_events_and_404s() {
    let d = Dev::start(FakeOptions { device_events: false, ..Default::default() }).await;
    let events = d.ws_events().await;
    let types: Vec<&str> = events.iter().map(|(t, _)| t.as_str()).collect();
    assert!(types.contains(&"hid") && types.contains(&"streamer"), "{types:?}");
    for ty in ["atx", "msd", "gpio"] {
        assert!(!types.contains(&ty), "{ty} sent by a minimal device: {types:?}");
    }
    let (status, body) = d.request(Method::POST, "/api/atx/click?button=power", true).await;
    assert_eq!((status, body.len()), (404, 0));
    assert_eq!(d.post("/api/msd/set_connected?connected=1").await.0, 404);
    assert_eq!(d.post("/api/gpio/switch?channel=relay1&state=1").await.0, 404);
    assert_eq!(d.post("/api/hid/reset").await.0, 200);
}

#[tokio::test(flavor = "multi_thread")]
async fn fake_snapshot_jpeg_or_503() {
    let d = Dev::start(Default::default()).await;
    let (status, body) = d.request(Method::GET, "/api/streamer/snapshot", true).await;
    assert_eq!(status, 200);
    assert_eq!(&body[..2], [0xFF, 0xD8]);
    d.fake.set_source_online(false);
    let (status, body) = d.request(Method::GET, "/api/streamer/snapshot", true).await;
    assert_eq!(status, 503);
    let v: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(error_of(&v), "UnavailableError");
}

#[tokio::test(flavor = "multi_thread")]
async fn fake_mjpeg_image_is_the_snapshot() {
    let image = fake_kvmd::testdata("mjpeg/frame-03.jpg");
    let d = Dev::start(FakeOptions { mjpeg_image: Some(image.clone()), ..Default::default() }).await;
    let (status, body) = d.request(Method::GET, "/api/streamer/snapshot", true).await;
    assert_eq!(status, 200);
    assert_eq!(body, std::fs::read(image).unwrap());
}

#[tokio::test(flavor = "multi_thread")]
async fn fake_set_msd_images_replaces_the_list() {
    let d = Dev::start(Default::default()).await;
    d.fake.set_msd_images(&[("b.iso", 10), ("a.img", 20)]);
    assert_eq!(d.fake.msd_images(), ["a.img", "b.iso"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn fake_device_routes_need_cookie() {
    let d = Dev::start(Default::default()).await;
    for path in [
        "/api/atx/power?action=on",
        "/api/msd/set_connected?connected=0",
        "/api/gpio/switch?channel=relay1&state=1",
        "/api/hid/set_params?jiggler=1",
        "/api/streamer/set_params?quality=50",
    ] {
        assert_eq!(d.request(Method::POST, path, false).await.0, 401, "{path}");
    }
    assert_eq!(d.request(Method::GET, "/api/streamer/snapshot", false).await.0, 401);
    assert!(!d.fake.atx_power_led());
}
