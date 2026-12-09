//! Fake PiKVM kvmd server used as an independent cross-check in tests.

pub mod annexb;
mod device;
pub mod janus;
pub mod netcheck;
pub mod skip;
#[cfg(feature = "webrtc")]
mod webrtc;

use std::path::PathBuf;

/// Path of a file in the workspace `testdata` directory.
pub fn testdata(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata").join(name)
}

pub mod server;

pub use device::FakeUpload;
pub use janus::JanusOptions;
pub use server::{FakeAuth, FakeKvmd, FakeOptions};

/// Human-readable description of a binary `/api/ws` input message. Decodes the bytes
/// independently of `kvmd-client`.
pub fn describe_input(msg: &[u8]) -> String {
    let name = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
    let pairs =
        |b: &[u8]| b.as_chunks::<2>().0.iter().map(|p| format!("{} {}", p[0] as i8, p[1] as i8)).collect::<Vec<_>>();
    match msg {
        [1, flags, rest @ ..] => format!("key {} {}", name(rest), if flags & 1 == 1 { "down" } else { "up" }),
        [2, flags, rest @ ..] => format!("button {} {}", name(rest), if flags & 1 == 1 { "down" } else { "up" }),
        [3, x1, x0, y1, y0] => format!("move {} {}", i16::from_be_bytes([*x1, *x0]), i16::from_be_bytes([*y1, *y0])),
        [4, _, rest @ ..] => format!("rel {}", pairs(rest).join(", ")),
        [5, _, rest @ ..] => format!("wheel {}", pairs(rest).join(", ")),
        _ => format!("unknown {msg:?}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn describes_input() {
        assert_eq!(describe_input(&[&[1u8, 1][..], &b"KeyA"[..]].concat()), "key KeyA down");
        assert_eq!(describe_input(&[&[2u8, 0][..], &b"left"[..]].concat()), "button left up");
        assert_eq!(describe_input(&[3, 0x80, 0x00, 0x7F, 0xFF]), "move -32768 32767");
        assert_eq!(describe_input(&[5, 0, 0, 0xFB]), "wheel 0 -5");
        assert_eq!(describe_input(&[9]), "unknown [9]");
    }
}
