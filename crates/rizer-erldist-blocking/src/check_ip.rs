//! Subnet-membership check for the `check_ip` acceptor filter.
//!
//! Mirrors OTP's `check_ip/2` in `inet_tcp_dist.erl:559-589`, which gates
//! inbound distribution connections to peers whose IP falls in the same subnet
//! as the listening socket.  The OTP algorithm (`inet_tcp_dist.erl:583-589`):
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
//! Both the plaintext adapter (`rizer-erldist-blocking`) and the TLS adapter
//! (`rizer-erldist-tls-blocking`) implement the same filter.  The helpers live
//! here (the plaintext crate) so the TLS crate can re-export them rather than
//! duplicate the logic.
//!
//! OTP source: `~/github/erlang/otp/lib/kernel/src/inet_tcp_dist.erl:559-589`.
//! The plaintext and TLS dist adapters share the check; OTP's TLS dist
//! eventually delegates to the same netmask comparison.

use std::net::IpAddr;

/// Check whether `peer` is in the same subnet as the listener's local IP.
///
/// Walks `ifaces` to find the interface whose IP matches `local`, then applies
/// that interface's exact netmask.  Mirrors OTP's `check_ip/3` in
/// `inet_tcp_dist.erl:583-589` which computes
/// `PeerIp band Netmask =:= ListenIp band Netmask`.
///
/// If no interface matching `local` is found (e.g. the listener is bound to
/// `0.0.0.0` / `::` and `local.ip().is_unspecified()` so no iface owns it
/// verbatim), returns `true` to avoid spurious rejections.
///
/// **Divergence from OTP for wildcard binds.** OTP's `get_ifs/1` calls
/// `inet:getif/1` which returns every interface on the system, and `check_ip/3`
/// scans the full list, rejecting (`{false, PeerIP}`) when no interface
/// matches (`inet_tcp_dist.erl:588-589`). This helper instead does a single
/// `find()` against the configured `local` IP and falls back to permit. For
/// a listener bound to a concrete IP the two algorithms agree; for a
/// wildcard bind rizer is strictly more permissive than OTP. Tightening the
/// wildcard path to scan all interfaces requires reworking the helper
/// signature and is deferred until a consumer surfaces the gap.
///
/// The `ifaces` parameter enables dependency injection for unit tests.
/// Production callers use [`check_ip_for_peer`], which queries the real
/// system interfaces via `if_addrs::get_if_addrs()`.
pub fn is_same_subnet(local: IpAddr, peer: IpAddr, ifaces: &[if_addrs::Interface]) -> bool {
    use if_addrs::IfAddr;

    // Find the interface matching the listener's local IP.
    let matching = ifaces.iter().find(|iface| iface.ip() == local);

    let iface = match matching {
        Some(i) => i,
        // No interface found for this IP (wildcard bind, etc.): permit.
        None => return true,
    };

    match (&iface.addr, peer) {
        (IfAddr::V4(ifv4), IpAddr::V4(p)) => {
            // OTP: PeerIp band Netmask =:= ListenIp band Netmask
            let netmask = ifv4.netmask.octets();
            let local_octets = ifv4.ip.octets();
            let peer_octets = p.octets();
            let mut i = 0;
            while i < 4 {
                if (local_octets[i] & netmask[i]) != (peer_octets[i] & netmask[i]) {
                    return false;
                }
                i += 1;
            }
            true
        }
        (IfAddr::V6(ifv6), IpAddr::V6(p)) => {
            // OTP: PeerIp band Netmask =:= ListenIp band Netmask
            let netmask = ifv6.netmask.octets();
            let local_octets = ifv6.ip.octets();
            let peer_octets = p.octets();
            let mut i = 0;
            while i < 16 {
                if (local_octets[i] & netmask[i]) != (peer_octets[i] & netmask[i]) {
                    return false;
                }
                i += 1;
            }
            true
        }
        // Mixed address families: different subnets.
        _ => false,
    }
}

/// Query the real system interfaces and check whether `peer` is in the same
/// subnet as the listener's local IP.
///
/// Returns `true` if `if_addrs::get_if_addrs()` fails (best-effort; avoids
/// spurious rejections on systems where interface enumeration is unavailable).
pub fn check_ip_for_peer(local: IpAddr, peer: IpAddr) -> bool {
    match if_addrs::get_if_addrs() {
        Ok(ifaces) => is_same_subnet(local, peer, &ifaces),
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
        assert!(is_same_subnet(v4(127, 0, 0, 1), v4(127, 0, 0, 1), &ifaces));
        assert!(is_same_subnet(v4(127, 0, 0, 1), v4(127, 0, 0, 2), &ifaces));
        assert!(is_same_subnet(v4(127, 0, 0, 1), v4(127, 1, 2, 3), &ifaces));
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
        assert!(is_same_subnet(lo, lo, &ifaces));
    }

    #[test]
    fn same_subnet_ipv4_same_24() {
        // /24 netmask (255.255.255.0).
        let iface = make_iface_v4(
            Ipv4Addr::new(192, 168, 1, 10),
            Ipv4Addr::new(255, 255, 255, 0),
        );
        let ifaces = vec![iface];
        assert!(is_same_subnet(
            v4(192, 168, 1, 10),
            v4(192, 168, 1, 20),
            &ifaces
        ));
        assert!(is_same_subnet(
            v4(192, 168, 1, 10),
            v4(192, 168, 1, 254),
            &ifaces
        ));
    }

    #[test]
    fn different_subnet_ipv4_third_octet_differs() {
        // /24 netmask: .1.x vs .2.x are different subnets.
        let iface = make_iface_v4(
            Ipv4Addr::new(192, 168, 1, 1),
            Ipv4Addr::new(255, 255, 255, 0),
        );
        let ifaces = vec![iface];
        assert!(!is_same_subnet(
            v4(192, 168, 1, 1),
            v4(192, 168, 2, 1),
            &ifaces
        ));
    }

    #[test]
    fn different_subnet_ipv4_second_octet_differs() {
        // /16 netmask: 10.1.x.x vs 10.2.x.x are different subnets.
        let iface = make_iface_v4(Ipv4Addr::new(10, 1, 0, 1), Ipv4Addr::new(255, 255, 0, 0));
        let ifaces = vec![iface];
        assert!(!is_same_subnet(v4(10, 1, 0, 1), v4(10, 2, 0, 1), &ifaces));
    }

    #[test]
    fn different_subnet_ipv4_loopback_vs_non_loopback() {
        // Loopback listener with /8 netmask; 192.168.x.x peer is outside.
        let iface = make_iface_v4(Ipv4Addr::new(127, 0, 0, 1), Ipv4Addr::new(255, 0, 0, 0));
        let ifaces = vec![iface];
        assert!(!is_same_subnet(
            v4(127, 0, 0, 1),
            v4(192, 168, 1, 1),
            &ifaces
        ));
    }

    #[test]
    fn same_subnet_ipv6_same_64() {
        // /64 prefix: first 8 bytes masked, last 8 bytes zero in netmask.
        let netmask = Ipv6Addr::new(0xffff, 0xffff, 0xffff, 0xffff, 0, 0, 0, 0);
        let local_ip = Ipv6Addr::new(0x2001, 0x0db8, 0x0001, 0x0002, 0, 0, 0, 1);
        let iface = make_iface_v6(local_ip, netmask);
        let ifaces = vec![iface];
        let a = v6([0x2001, 0xdb8, 0x1, 0x2, 0, 0, 0, 1]);
        let b = v6([0x2001, 0xdb8, 0x1, 0x2, 0xffff, 0xffff, 0xffff, 0xffff]);
        assert!(is_same_subnet(a, b, &ifaces));
    }

    #[test]
    fn different_subnet_ipv6_64_differs() {
        // /64 prefix: different 4th segment means different subnet.
        let netmask = Ipv6Addr::new(0xffff, 0xffff, 0xffff, 0xffff, 0, 0, 0, 0);
        let local_ip = Ipv6Addr::new(0x2001, 0x0db8, 0x0001, 0x0002, 0, 0, 0, 1);
        let iface = make_iface_v6(local_ip, netmask);
        let ifaces = vec![iface];
        let a = v6([0x2001, 0xdb8, 0x1, 0x2, 0, 0, 0, 1]);
        let b = v6([0x2001, 0xdb8, 0x1, 0x3, 0, 0, 0, 1]);
        assert!(!is_same_subnet(a, b, &ifaces));
    }

    #[test]
    fn different_subnet_mixed_v4_v6() {
        // A V4 interface cannot match a V6 peer.
        let iface = make_iface_v4(Ipv4Addr::new(127, 0, 0, 1), Ipv4Addr::new(255, 0, 0, 0));
        let ifaces = vec![iface];
        let v4_addr = v4(127, 0, 0, 1);
        let v6_addr = IpAddr::V6(Ipv6Addr::LOCALHOST);
        assert!(!is_same_subnet(v4_addr, v6_addr, &ifaces));
    }

    #[test]
    fn no_matching_interface_permits() {
        // When no interface matches `local`, is_same_subnet returns true (permissive).
        let ifaces: Vec<if_addrs::Interface> = Vec::new();
        // No interface for 10.0.0.1 -- permit rather than block.
        assert!(is_same_subnet(v4(10, 0, 0, 1), v4(192, 168, 1, 1), &ifaces));
    }
}
