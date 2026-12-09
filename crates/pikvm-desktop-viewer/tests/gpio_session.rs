//! The GPIO menu's flow against the fake, through a running session: the view built from the fake's `gpio` state
//! and a switch following the device's reported state after the call (Task 12's smoke, as a test: ruling R14).

use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use bytes::Bytes;
use fake_kvmd::{FakeKvmd, FakeOptions};
use kvmd_client::auth::{Credentials, Password};
use kvmd_client::device::DeviceCall;
use kvmd_client::media::FrameSink;
use kvmd_client::proto::device::GpioState;
use kvmd_client::session::{SessionConfig, SessionEvent, SessionHandle, spawn_session};
use kvmd_client::stream::{FrameKind, LocalSupport, StreamMode};
use kvmd_client::timing::Timing;
use kvmd_client::tls::{Endpoint, Fingerprint};
use pikvm_desktop_viewer::ui::gpio::{GpioCell, GpioRowView, gpio_action, gpio_view};

struct NoFrames;

impl FrameSink for NoFrames {
    fn frame(&mut self, _kind: FrameKind, _data: Bytes) {}
}

const WAIT: Duration = Duration::from_secs(5);

type LastGpio = Arc<Mutex<Option<GpioState>>>;

fn wait(last: &LastGpio, what: &str, pred: impl Fn(&GpioState) -> bool) -> GpioState {
    let start = Instant::now();
    loop {
        if let Some(g) = last.lock().unwrap().as_ref().filter(|g| pred(g)) {
            return g.clone();
        }
        assert!(start.elapsed() < WAIT, "no gpio state with {what}; last: {:#?}", last.lock().unwrap());
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn session(rt: &tokio::runtime::Runtime, fake: &FakeKvmd) -> (SessionHandle, LastGpio) {
    let cfg = SessionConfig {
        endpoint: Endpoint::new("127.0.0.1", fake.addr().port()),
        pin: Fingerprint(fake.fingerprint()),
        credentials: Credentials { user: "admin".into(), password: Password::new("admin".into()), totp: None },
        timing: Timing::default(),
        stream: StreamMode::Auto,
        local: LocalSupport { webrtc: false, mjpeg: true },
        audio: false,
    };
    let last = LastGpio::default();
    let seen = last.clone();
    let h = spawn_session(
        rt.handle(),
        cfg,
        Box::new(NoFrames),
        Box::new(move |e| {
            if let SessionEvent::Gpio(g) = e {
                *seen.lock().unwrap() = Some(g);
            }
        }),
    );
    (h, last)
}

fn call(h: &SessionHandle, c: DeviceCall) -> Result<(), kvmd_client::Error> {
    let (tx, rx) = mpsc::channel();
    h.device_call(
        c,
        Box::new(move |r| {
            let _ = tx.send(r);
        }),
    );
    rx.recv_timeout(WAIT).expect("the call answers")
}

/// The output cell in row `row` of `g`'s view.
fn output(g: &GpioState, row: usize) -> GpioCell {
    let (_, rows) = gpio_view(g);
    let GpioRowView::Cells(cells) = &rows[row] else { panic!("row {row} is a separator") };
    cells.iter().find(|c| matches!(c, GpioCell::Output { .. })).expect("an output cell").clone()
}

#[test]
fn gpio_flow_against_fake() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let fake = rt.block_on(FakeKvmd::start(FakeOptions::default())).unwrap();
    let (h, last) = session(&rt, &fake);

    let g = wait(&last, "the table", |g| g.model.table.len() == 4 && g.outputs.contains_key("relay1"));
    let (title, rows) = gpio_view(&g);
    assert_eq!(title, "GPIO");
    assert_eq!(rows[1], GpioRowView::Separator);
    let relay = output(&g, 0);
    assert!(matches!(&relay, GpioCell::Output { switch: Some(false), sensitive: true, .. }));
    let button = output(&g, 3);
    assert!(matches!(&button, GpioCell::Output { button: Some(_), confirm: true, hide: true, .. }));

    // A switch shows the state the device reports after the call, not the click.
    call(&h, gpio_action(&relay, Some(true)).unwrap()).unwrap();
    let g = wait(&last, "relay1 on", |g| g.outputs.get("relay1").is_some_and(|c| c.state));
    assert!(matches!(output(&g, 0), GpioCell::Output { switch: Some(true), .. }));

    call(&h, gpio_action(&button, None).unwrap()).unwrap();
    rt.block_on(h.shutdown());
}

#[test]
fn no_gpio_without_the_feature() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let opts = FakeOptions { gpio: false, ..FakeOptions::default() };
    let fake = rt.block_on(FakeKvmd::start(opts)).unwrap();
    let (h, last) = session(&rt, &fake);
    let g = wait(&last, "a gpio event", |_| true);
    assert!(gpio_view(&g).1.is_empty());
    assert!(!pikvm_desktop_viewer::ui::device::gpio_has_rows(&g), "GPIO is hidden");
    rt.block_on(h.shutdown());
}
