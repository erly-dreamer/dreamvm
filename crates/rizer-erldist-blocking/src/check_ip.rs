//! Subnet-membership check for the `check_ip` acceptor filter.
//!
//! Mirrors OTP's `check_ip/2` in `inet_tcp_dist.erl:559-589`, which gates
//! inbound distribution connections to peers whose IP falls in the same subnet
//! as any of the listening node's interfaces.  OTP's algorithm
//! (`inet_tcp_dist.erl:583-589`):
//!
//! ```erlang
//! check_ip(Driver, [{OwnIP, _, Netmask}|IFs], PeerIP) ->
//!     case {Driver:mask(Netmask, PeerIP), Driver:mask(Netmask, OwnIP)} of
//!         {M, M} -> true;
//!         _      -> check_ip(Driver, IFs, PeerIP)
//!     end;
//! check_ip(_Driver, [], PeerIP) ->
//!     {false, PeerIP}.
//! ```
//!
//! The recursion scans every interface returned by `inet:getif/1` (the full
//! system interface list) and permits the peer if its IP falls in any
//! interface's subnet, regardless of which interface the listener is bound
//! to. On exhaustion the terminating clause returns `{false, PeerIP}` --
//! reject.  We mirror both: scan all interfaces; permit on any subnet match;
//! reject when no interface matches.
//!
//! Both the plaintext adapter (`rizer-erldist-blocking`) and the TLS adapter
//! (`rizer-erldist-tls-blocking`) implement the same filter.  The helpers live
//! here (the plaintext crate) so the TLS crate can re-export them rather than
//! duplicate the logic.
//!
//! OTP source: `~/github/erlang/otp/lib/kernel/src/inet_tcp_dist.erl:559-589`.
//! The plaintext and TLS dist adapters share the check; OTP's TLS dist
//! eventually delegates to the same netmask comparison.

use std::net::IpAddr;
use std::sync::Arc;

/// Source of the local-interface list the `check_ip` filter scans.
///
/// Production code uses [`SystemIfaceProvider`], which calls
/// `if_addrs::get_if_addrs()`. Integration tests can substitute a fake
/// implementation that returns a scripted interface list -- the only
/// reliable way to exercise the rejection path of the acceptor without
/// being able to spoof the kernel's peer IP. See
/// `tests/check_ip_injection.rs` for the test pattern.
pub trait IfaceProvider: Send + Sync {
    /// Return the list of interfaces the filter should scan.
    ///
    /// An empty list rejects every peer (mirroring OTP's terminating
    /// `check_ip(_Driver, [], PeerIP) -> {false, PeerIP}` clause); a
    /// best-effort `Err` from the underlying enumeration surfaces as
    /// the soft-permit fallback in [`check_ip_for_peer`].
    fn get_ifaces(&self) -> std::io::Result<Vec<if_addrs::Interface>>;
}

/// Default `IfaceProvider` impl that calls `if_addrs::get_if_addrs()`.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemIfaceProvider;

impl IfaceProvider for SystemIfaceProvider {
    fn get_ifaces(&self) -> std::io::Result<Vec<if_addrs::Interface>> {
        if_addrs::get_if_addrs()
    }
}

/// Type alias for the shareable provider held on [`crate::AcceptOptions`].
pub type SharedIfaceProvider = Arc<dyn IfaceProvider>;

/// Construct a `SharedIfaceProvider` backed by the real system enumeration.
///
/// Cheap (one allocation); the resulting `Arc` clones on every accept
/// without re-creating the inner `SystemIfaceProvider`.
pub fn system_iface_provider() -> SharedIfaceProvider {
    Arc::new(SystemIfaceProvider)
}

/// Check whether `peer` falls in the subnet of any interface in `ifaces`.
///
/// Mirrors OTP's `check_ip/3` in `inet_tcp_dist.erl:583-589`: for each
/// interface, applies the bitwise test
/// `PeerIp band Netmask =:= IfaceIp band Netmask`.  Returns `true` on the
/// first matching interface; returns `false` if no interface matches (OTP's
/// terminating clause `check_ip(_Driver, [], PeerIP) -> {false, PeerIP}` at
/// `inet_tcp_dist.erl:588-589`).
///
/// An empty `ifaces` list returns `false` (no interfaces -> no possible
/// subnet match -> reject), matching OTP's terminating clause.
///
/// Mixed address families (a V4 peer against a V6 interface, or vice versa)
/// never match -- OTP's `Driver:mask/2` is family-specific and a mismatched
/// pair drops through to the next interface.
///
/// The `ifaces` parameter enables dependency injection for unit tests.
/// Production callers use [`check_ip_for_peer`], which queries the real
/// system interfaces via `if_addrs::get_if_addrs()`.
pub fn is_same_subnet(peer: IpAddr, ifaces: &[if_addrs::Interface]) -> bool {
    use if_addrs::IfAddr;

    for iface in ifaces {
        let matches = match (&iface.addr, peer) {
            (IfAddr::V4(ifv4), IpAddr::V4(p)) => {
                let netmask = ifv4.netmask.octets();
                let iface_octets = ifv4.ip.octets();
                let peer_octets = p.octets();
                (0..4).all(|i| (iface_octets[i] & netmask[i]) == (peer_octets[i] & netmask[i]))
            }
            (IfAddr::V6(ifv6), IpAddr::V6(p)) => {
                let netmask = ifv6.netmask.octets();
                let iface_octets = ifv6.ip.octets();
                let peer_octets = p.octets();
                (0..16).all(|i| (iface_octets[i] & netmask[i]) == (peer_octets[i] & netmask[i]))
            }
            _ => false,
        };
        if matches {
            return true;
        }
    }
    false
}

/// Query the real system interfaces and check whether `peer` falls in the
/// subnet of any one of them.
///
/// Returns `true` if `if_addrs::get_if_addrs()` fails (best-effort; avoids
/// spurious rejections on systems where interface enumeration is unavailable).
/// This is the only deliberate divergence from OTP -- OTP would call
/// `?shutdown(no_node)` at `inet_tcp_dist.erl:566` on a `get_ifs` failure,
/// which is harsher than we want for a filter that is itself best-effort.
pub fn check_ip_for_peer(peer: IpAddr) -> bool {
    check_ip_for_peer_with_provider(peer, &SystemIfaceProvider)
}

/// Same as [`check_ip_for_peer`] but takes the [`IfaceProvider`]
/// explicitly. The acceptor uses this overload to honour a custom
/// provider attached to [`crate::AcceptOptions`] (production: system;
/// tests: scripted list).
pub fn check_ip_for_peer_with_provider(peer: IpAddr, provider: &dyn IfaceProvider) -> bool {
    match provider.get_ifaces() {
        Ok(ifaces) => is_same_subnet(peer, &ifaces),
        // Interface enumeration failed: permit rather than block.
        Err(_) => true,
    }
}

// ---------------------------------------------------------------------------
// Unit tests for is_same_subnet
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::is_same_subnet;
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

    /// Build a synthetic `if_addrs::Interface` for the given IPv4 address and netmask.
    fn make_iface_v4(ip: Ipv4Addr, netmask: Ipv4Addr) -> if_addrs::Interface {
        if_addrs::Interface {
            name: "test0".to_owned(),
            addr: if_addrs::IfAddr::V4(if_addrs::Ifv4Addr {
                ip,
                netmask,
                prefixlen: netmask.octets().iter().map(|b| b.count_ones() as u8).sum(),
                broadcast: None,
            }),
            index: None,
            oper_status: if_addrs::IfOperStatus::Up,
            is_p2p: false,
        }
    }

    /// Build a synthetic `if_addrs::Interface` for the given IPv6 address and netmask.
    fn make_iface_v6(ip: Ipv6Addr, netmask: Ipv6Addr) -> if_addrs::Interface {
        if_addrs::Interface {
            name: "test0".to_owned(),
            addr: if_addrs::IfAddr::V6(if_addrs::Ifv6Addr {
                ip,
                netmask,
                prefixlen: netmask.octets().iter().map(|b| b.count_ones() as u8).sum(),
                broadcast: None,
            }),
            index: None,
            oper_status: if_addrs::IfOperStatus::Up,
            is_p2p: false,
        }
    }

    fn v4(a: u8, b: u8, c: u8, d: u8) -> IpAddr {
        IpAddr::V4(Ipv4Addr::new(a, b, c, d))
    }

    fn v6(segments: [u16; 8]) -> IpAddr {
        IpAddr::V6(Ipv6Addr::new(
            segments[0],
            segments[1],
            segments[2],
            segments[3],
            segments[4],
            segments[5],
            segments[6],
            segments[7],
        ))
    }

    #[test]
    fn same_subnet_loopback_ipv4() {
        // Loopback: /8 netmask (255.0.0.0).
        let iface = make_iface_v4(Ipv4Addr::new(127, 0, 0, 1), Ipv4Addr::new(255, 0, 0, 0));
        let ifaces = vec![iface];
        assert!(is_same_subnet(v4(127, 0, 0, 1), &ifaces));
        assert!(is_same_subnet(v4(127, 0, 0, 2), &ifaces));
        assert!(is_same_subnet(v4(127, 1, 2, 3), &ifaces));
    }

    #[test]
    fn same_subnet_loopback_ipv6() {
        // IPv6 loopback: /128 netmask (all bits set).
        let netmask = Ipv6Addr::new(
            0xffff, 0xffff, 0xffff, 0xffff, 0xffff, 0xffff, 0xffff, 0xffff,
        );
        let iface = make_iface_v6(Ipv6Addr::LOCALHOST, netmask);
        let ifaces = vec![iface];
        let lo = IpAddr::V6(Ipv6Addr::LOCALHOST);
        assert!(is_same_subnet(lo, &ifaces));
    }

    #[test]
    fn same_subnet_ipv4_same_24() {
        // /24 netmask (255.255.255.0).
        let iface = make_iface_v4(
            Ipv4Addr::new(192, 168, 1, 10),
            Ipv4Addr::new(255, 255, 255, 0),
        );
        let ifaces = vec![iface];
        assert!(is_same_subnet(v4(192, 168, 1, 20), &ifaces));
        assert!(is_same_subnet(v4(192, 168, 1, 254), &ifaces));
    }

    #[test]
    fn different_subnet_ipv4_third_octet_differs() {
        // /24 netmask: .1.x vs .2.x are different subnets.
        let iface = make_iface_v4(
            Ipv4Addr::new(192, 168, 1, 1),
            Ipv4Addr::new(255, 255, 255, 0),
        );
        let ifaces = vec![iface];
        assert!(!is_same_subnet(v4(192, 168, 2, 1), &ifaces));
    }

    #[test]
    fn different_subnet_ipv4_second_octet_differs() {
        // /16 netmask: 10.1.x.x vs 10.2.x.x are different subnets.
        let iface = make_iface_v4(Ipv4Addr::new(10, 1, 0, 1), Ipv4Addr::new(255, 255, 0, 0));
        let ifaces = vec![iface];
        assert!(!is_same_subnet(v4(10, 2, 0, 1), &ifaces));
    }

    #[test]
    fn different_subnet_ipv4_loopback_vs_non_loopback() {
        // Loopback interface with /8 netmask; 192.168.x.x peer is outside.
        let iface = make_iface_v4(Ipv4Addr::new(127, 0, 0, 1), Ipv4Addr::new(255, 0, 0, 0));
        let ifaces = vec![iface];
        assert!(!is_same_subnet(v4(192, 168, 1, 1), &ifaces));
    }

    #[test]
    fn same_subnet_ipv6_same_64() {
        // /64 prefix: first 8 bytes masked, last 8 bytes zero in netmask.
        let netmask = Ipv6Addr::new(0xffff, 0xffff, 0xffff, 0xffff, 0, 0, 0, 0);
        let iface_ip = Ipv6Addr::new(0x2001, 0x0db8, 0x0001, 0x0002, 0, 0, 0, 1);
        let iface = make_iface_v6(iface_ip, netmask);
        let ifaces = vec![iface];
        let peer = v6([0x2001, 0xdb8, 0x1, 0x2, 0xffff, 0xffff, 0xffff, 0xffff]);
        assert!(is_same_subnet(peer, &ifaces));
    }

    #[test]
    fn different_subnet_ipv6_64_differs() {
        // /64 prefix: different 4th segment means different subnet.
        let netmask = Ipv6Addr::new(0xffff, 0xffff, 0xffff, 0xffff, 0, 0, 0, 0);
        let iface_ip = Ipv6Addr::new(0x2001, 0x0db8, 0x0001, 0x0002, 0, 0, 0, 1);
        let iface = make_iface_v6(iface_ip, netmask);
        let ifaces = vec![iface];
        let peer = v6([0x2001, 0xdb8, 0x1, 0x3, 0, 0, 0, 1]);
        assert!(!is_same_subnet(peer, &ifaces));
    }

    #[test]
    fn different_subnet_mixed_v4_v6() {
        // A V4 interface cannot match a V6 peer.
        let iface = make_iface_v4(Ipv4Addr::new(127, 0, 0, 1), Ipv4Addr::new(255, 0, 0, 0));
        let ifaces = vec![iface];
        let v6_addr = IpAddr::V6(Ipv6Addr::LOCALHOST);
        assert!(!is_same_subnet(v6_addr, &ifaces));
    }

    #[test]
    fn empty_iface_list_rejects() {
        // OTP's terminating clause (`inet_tcp_dist.erl:588-589`) returns
        // `{false, PeerIP}` when the interface list is exhausted; we mirror
        // that with `false`.
        let ifaces: Vec<if_addrs::Interface> = Vec::new();
        assert!(!is_same_subnet(v4(10, 0, 0, 1), &ifaces));
    }

    #[test]
    fn second_iface_matches_when_first_does_not() {
        // OTP's recursion falls through to the next interface on a per-iface
        // mismatch; ensure we don't stop at the first non-matching iface.
        let iface_a = make_iface_v4(Ipv4Addr::new(10, 1, 0, 1), Ipv4Addr::new(255, 255, 0, 0));
        let iface_b = make_iface_v4(
            Ipv4Addr::new(192, 168, 1, 1),
            Ipv4Addr::new(255, 255, 255, 0),
        );
        let ifaces = vec![iface_a, iface_b];
        // Peer is in iface_b's subnet but not iface_a's; OTP iterates to
        // the matching iface and permits.
        assert!(is_same_subnet(v4(192, 168, 1, 42), &ifaces));
    }
}
