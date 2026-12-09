//! Whether this host can carry WebRTC media to itself, for the WebRTC tests against the fake (preflight Ruling V).
//!
//! libnice skips loopback addresses, so a WebRTC leg between a test and the fake runs over UDP between the host's
//! own non-loopback addresses. A VPN kill switch or firewall that drops that traffic makes those tests fail with
//! "network" although nothing in the code is wrong; they skip instead, loudly.

use std::io::Write;
use std::net::{IpAddr, Ipv4Addr, UdpSocket};
use std::sync::{Once, OnceLock};
use std::time::{Duration, Instant};

use crate::skip::{Need, skip};

/// How long the probe waits for its own datagram.
const PROBE_TIMEOUT: Duration = Duration::from_secs(1);

/// Why UDP from this host to its own non-loopback IPv4 address doesn't arrive; `None` when it does, or when it
/// can't be probed (no such address, or the sockets can't be made), so the tests run as before. Probed once per
/// process.
pub fn self_udp_problem() -> Option<String> {
    static RESULT: OnceLock<Option<String>> = OnceLock::new();
    RESULT.get_or_init(probe).clone()
}

/// True, after reporting a skip for `test` (`SKIPPED <test> [self-udp]: …`, see [`crate::skip`]), when a WebRTC
/// test against the fake should skip because this host drops UDP to its own address. The longer explanation is
/// written once per process. Call it first in every such test and return when it says so; without a problem it
/// prints nothing and returns false.
pub fn skip_without_self_udp(test: &str) -> bool {
    let Some(problem) = self_udp_problem() else { return false };
    static EXPLAINED: Once = Once::new();
    EXPLAINED.call_once(|| {
        // Direct write, not `eprintln!`, so libtest doesn't hide it.
        let _ = writeln!(
            std::io::stderr(),
            "\n*** WebRTC tests skip: {problem}.\n*** libnice skips loopback, so WebRTC against fake-kvmd needs UDP \
             between this host's own non-loopback addresses. A VPN (kill switch) or firewall on this host is most \
             likely dropping it. This is the host, not a code regression; the tests run on hosts without that.\n"
        );
    });
    skip(test, Need::SelfUdp, &problem);
    true
}

/// The IPv4 address this host would send from on its default route: the one libnice's host candidates most
/// likely use. Connecting a UDP socket sends nothing.
fn local_ipv4() -> Option<Ipv4Addr> {
    let s = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    s.connect((Ipv4Addr::new(192, 0, 2, 1), 9)).ok()?;
    match s.local_addr().ok()?.ip() {
        IpAddr::V4(ip) if !ip.is_loopback() && !ip.is_unspecified() => Some(ip),
        _ => None,
    }
}

fn probe() -> Option<String> {
    probe_from(local_ipv4()?)
}

/// Sends UDP from one socket on `ip` to another; why it didn't arrive, or `None` when it did or can't be tried.
fn probe_from(ip: Ipv4Addr) -> Option<String> {
    // Two sockets, like two ICE agents: a socket sending to itself can pass where this doesn't.
    let recv = UdpSocket::bind((ip, 0)).ok()?;
    let send = UdpSocket::bind((ip, 0)).ok()?;
    let (to, from) = (recv.local_addr().ok()?, send.local_addr().ok()?);
    recv.set_read_timeout(Some(Duration::from_millis(200))).ok()?;
    let start = Instant::now();
    let mut buf = [0u8; 32];
    // A datagram is resent every 200 ms, so one lost packet doesn't make a normal host skip.
    while start.elapsed() < PROBE_TIMEOUT {
        let _ = send.send_to(b"pikvm-desktop-viewer self-udp probe", to);
        if let Ok((_, src)) = recv.recv_from(&mut buf)
            && src == from
        {
            return None;
        }
    }
    Some(format!("UDP from {from} to {to} (this host's own address) didn't arrive within {PROBE_TIMEOUT:?}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_result_is_cached_and_stable() {
        assert_eq!(self_udp_problem(), self_udp_problem());
    }

    #[test]
    fn probe_passes_on_loopback() {
        // Loopback is never filtered: the probe itself must see its datagram there.
        assert_eq!(probe_from(Ipv4Addr::LOCALHOST), None);
    }
}
