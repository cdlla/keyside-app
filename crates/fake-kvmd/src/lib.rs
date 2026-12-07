//! Fake PiKVM kvmd server used as an independent cross-check in tests.

pub mod annexb;

use std::path::PathBuf;

/// Path of a file in the workspace `testdata` directory.
pub fn testdata(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata").join(name)
}

pub mod server;

pub use server::{FakeAuth, FakeKvmd, FakeOptions};
