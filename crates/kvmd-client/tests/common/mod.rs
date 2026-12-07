#![allow(dead_code)]
use kvmd_client::tls::{Endpoint, Fingerprint};

pub async fn start(opts: fake_kvmd::FakeOptions) -> (fake_kvmd::FakeKvmd, Endpoint, Fingerprint) {
    let fake = fake_kvmd::FakeKvmd::start(opts).await.unwrap();
    let ep = Endpoint::new("127.0.0.1", fake.addr().port());
    let pin = Fingerprint(fake.fingerprint());
    (fake, ep, pin)
}
