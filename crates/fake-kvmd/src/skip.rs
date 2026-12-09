//! Visible test skips. A test that can't run on this host (no self-UDP, missing GStreamer elements, no display)
//! prints one `SKIPPED <test> [<need>]: <reason>` line straight to stderr, which libtest doesn't capture, so a
//! skip never looks like a pass. With `PIKVM_TEST_REQUIRE` naming the need (or `all`), the skip fails instead.

use std::io::Write;

/// What a skipped test needed from the host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Need {
    SelfUdp,
    GstElements,
    Display,
}

impl Need {
    const ALL: [Need; 3] = [Need::SelfUdp, Need::GstElements, Need::Display];

    /// The name used in skip lines and in `PIKVM_TEST_REQUIRE`.
    pub fn name(self) -> &'static str {
        match self {
            Need::SelfUdp => "self-udp",
            Need::GstElements => "gst-elements",
            Need::Display => "display",
        }
    }
}

/// Comma-separated needs that must be met; a skip for one of them fails the test.
pub const REQUIRE_ENV: &str = "PIKVM_TEST_REQUIRE";

/// The needs named in a `PIKVM_TEST_REQUIRE` value: comma-separated, trimmed, `all` for every need; unknown
/// names are ignored.
pub fn required_from(value: &str) -> Vec<Need> {
    let mut out = Vec::new();
    for part in value.split(',').map(str::trim) {
        let found: &[Need] = if part == "all" {
            &Need::ALL
        } else {
            match Need::ALL.iter().find(|n| n.name() == part) {
                Some(n) => std::slice::from_ref(n),
                None => &[],
            }
        };
        for n in found {
            if !out.contains(n) {
                out.push(*n);
            }
        }
    }
    out
}

/// The one line a skip prints.
pub fn skip_line(test: &str, need: Need, reason: &str) -> String {
    format!("SKIPPED {test} [{}]: {reason}", need.name())
}

/// Whether an unmet need skips the test or fails it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    Skip,
    Fail,
}

/// `Fail` when `need` is among the required needs, else `Skip`.
pub fn decide(need: Need, required: &[Need]) -> Decision {
    if required.contains(&need) { Decision::Fail } else { Decision::Skip }
}

/// Reports that `test` can't run here because `need` is unmet: prints the skip line, or panics when
/// `PIKVM_TEST_REQUIRE` requires that need. The caller returns from the test afterwards.
pub fn skip(test: &str, need: Need, reason: &str) {
    let required = required_from(&std::env::var(REQUIRE_ENV).unwrap_or_default());
    match decide(need, &required) {
        Decision::Fail => panic!("{} (required by {REQUIRE_ENV})", skip_line(test, need, reason)),
        // Direct write, not `eprintln!`: libtest captures only the print macros, and this line must show.
        Decision::Skip => {
            let _ = writeln!(std::io::stderr(), "{}", skip_line(test, need, reason));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn required_from_parses_names_and_all() {
        assert!(required_from("").is_empty());
        assert_eq!(required_from("self-udp, display"), vec![Need::SelfUdp, Need::Display]);
        let all = required_from("all");
        assert_eq!(all.len(), 3);
        for n in Need::ALL {
            assert!(all.contains(&n));
        }
        assert_eq!(required_from("bogus,gst-elements"), vec![Need::GstElements]);
    }

    #[test]
    fn skip_line_names_test_need_and_reason() {
        assert_eq!(
            skip_line("webrtc_plays", Need::SelfUdp, "UDP dropped"),
            "SKIPPED webrtc_plays [self-udp]: UDP dropped"
        );
    }

    #[test]
    fn skip_panics_when_required() {
        assert_eq!(decide(Need::Display, &[Need::Display]), Decision::Fail);
        assert_eq!(decide(Need::Display, &[Need::SelfUdp]), Decision::Skip);
    }
}
