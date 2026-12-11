#![allow(dead_code)]
use kvmd_client::tls::{Endpoint, Fingerprint};

pub async fn start(opts: fake_kvmd::FakeOptions) -> (fake_kvmd::FakeKvmd, Endpoint, Fingerprint) {
    let fake = fake_kvmd::FakeKvmd::start(opts).await.unwrap();
    let ep = Endpoint::new("127.0.0.1", fake.addr().port());
    let pin = Fingerprint(fake.fingerprint());
    (fake, ep, pin)
}

use std::time::Duration;

use kvmd_client::auth::{AuthToken, Credentials, Password, login};
use kvmd_client::timing::Timing;

pub fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

pub fn secs(n: u64) -> Duration {
    Duration::from_secs(n)
}

pub fn fast() -> Timing {
    Timing {
        ping_every: ms(50),
        media_max_missed: 5,
        input_max_missed: 15,
        move_flush_every: ms(10),
        backoff_unit: ms(20),
        stable_after: ms(300),
        janus_keepalive: ms(100),
        first_frame_timeout: ms(500),
        webrtc_first_frame_timeout: ms(1000),
        webrtc_key_every: ms(250),
        live_nudge_after: ms(500),
        streamer_reset_settle: ms(200),
    }
}

pub fn admin() -> Credentials {
    Credentials { user: "admin".into(), password: Password::new("admin".into()), totp: None }
}

pub async fn token(ep: &Endpoint, pin: &Fingerprint) -> AuthToken {
    login(ep, pin, &admin()).await.unwrap().unwrap()
}

pub async fn wait_until(cond: impl Fn() -> bool, timeout: Duration) {
    let start = std::time::Instant::now();
    while !cond() {
        if start.elapsed() > timeout {
            panic!("condition not met within {timeout:?}");
        }
        tokio::time::sleep(ms(10)).await;
    }
}

use std::sync::{Arc, Mutex};

use bytes::Bytes;
use kvmd_client::media::FrameSink;
use kvmd_client::session::{FrameReporter, LegId, SessionHandle};
use kvmd_client::stream::FrameKind;

/// A frame sink that reports every frame to the session's `FrameReporter`, tagged with the current leg,
/// standing in for the viewer's video-sink pad probe. Fill it with [`ReportingSink::attach`] once the session
/// is spawned, and tell it each new leg with [`ReportingSink::set_leg`] (from `StreamStarting`).
#[derive(Clone, Default)]
pub struct ReportingSink(Arc<Mutex<(Option<FrameReporter>, Option<LegId>)>>);

impl ReportingSink {
    pub fn boxed(&self) -> Box<dyn FrameSink> {
        Box::new(self.clone())
    }

    pub fn attach(&self, h: &SessionHandle) {
        self.0.lock().unwrap().0 = Some(h.frame_reporter());
    }

    pub fn set_leg(&self, leg: LegId) {
        self.0.lock().unwrap().1 = Some(leg);
    }

    /// Reports a frame of the current leg by hand (a WebRTC frame in tests, where the fake sends no media).
    pub fn seen(&self) {
        let g = self.0.lock().unwrap();
        if let (Some(r), Some(leg)) = (&g.0, g.1) {
            r.seen(leg);
        }
    }

    /// Reports that the viewer fell behind on `leg`, current or not.
    pub fn behind_leg(&self, leg: LegId) {
        if let Some(r) = &self.0.lock().unwrap().0 {
            r.behind(leg);
        }
    }

    /// Reports a frame of `leg`, current or not.
    pub fn seen_leg(&self, leg: LegId) {
        if let Some(r) = &self.0.lock().unwrap().0 {
            r.seen(leg);
        }
    }
}

impl FrameSink for ReportingSink {
    fn frame(&mut self, _kind: FrameKind, _data: Bytes) {
        self.seen();
    }
}
