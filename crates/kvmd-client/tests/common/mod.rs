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
        live_nudge_after: ms(500),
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
