//! `inet:getifaddrs/0` -- native host interface enumeration.
//!
//! DREAM creates classic sockets as `Resource` handles, not ports, so OTP's
//! `prim_inet:getifaddrs(Socket)` -- which guards `is_port(Socket)` at
//! `erts/preloaded/src/prim_inet.erl:1108` -- raises a `function_clause` on a
//! DREAM socket. The default `inet` backend (`inet:getifaddrs/0` ->
//! `do_getifaddrs(inet, [])` -> `prim_inet:getifaddrs(S)`,
//! `lib/kernel/src/inet.erl:1675`) cannot operate on that representation.
//! DREAM therefore shadows `inet:getifaddrs/0` with a native walk over the host's `getifaddrs(3)`
//! linked list, producing the identical `{ok, [{Ifname, Ifopts}]}` shape.
//!
//! ## Result shape (matches `prim_inet:comp_ifaddrs/1`)
//!
//! Per interface, in first-appearance order: `{flags, [Flag]}` once, then for
//! each address `{addr, _}` / `{netmask, _}` and `{broadaddr, _}` (IFF_BROADCAST)
//! or `{dstaddr, _}` (IFF_POINTOPOINT), with every `{hwaddr, [byte]}` moved to
//! the end of the interface's option list -- OTP's `hwaddr_last/1`
//! (`prim_inet.erl:1170`).
//!
//! ## Flag list + ordering
//!
//! Follows OTP's `IFGET_FLAGS` (`erts/emulator/drivers/common/inet_drv.c:5451`)
//! composed with `type_ifopt(flags)`'s `bitenumlist` decode order
//! (`prim_inet.erl:2582`): `up` (IFF_UP), `broadcast` (IFF_BROADCAST),
//! `loopback` (IFF_LOOPBACK), `pointtopoint` (IFF_POINTOPOINT), `running`,
//! `multicast` (IFF_MULTICAST). `running` is deliberately driven by IFF_UP, NOT
//! the OS IFF_RUNNING -- `inet_drv.c:5456` emulates it as IFF_UP.
//!
//! ## Unsafe surface
//!
//! The `getifaddrs`/`freeifaddrs` FFI pair and the `sockaddr` pointer walk. No
//! safe Rust wrapper exposes the per-interface flag / hwaddr data (socket2 and
//! rustix only surface typed socket options, not the interface table). See ADR
//! 0021 (necessary-FFI: no safe wrapper, module-isolated `allow`, no
//! benchmark). `#[allow(unsafe_code)]` scopes the exception to this module.
#![allow(unsafe_code)]

use dreamvm_error::Exception;
use dreamvm_term::Term;

/// `inet:getifaddrs() -> {ok, [{Ifname, Ifopts}]} | {error, posix()}`.
///
/// OTP: `lib/kernel/src/inet.erl:1962`.
#[dreamvm_bif_macro::bif(module = "inet", name = "getifaddrs", arity = 0, cost = 30)]
pub fn bif_getifaddrs_0() -> Result<Term, Exception> {
    match collect_interfaces() {
        Ok(ifaces) => {
            let entries: Vec<Term> = ifaces
                .into_iter()
                .map(|iface| {
                    let name = string_to_charlist(&iface.name);
                    let opts = list_from(iface.into_opts());
                    Term::tuple(vec![name, opts])
                })
                .collect();
            Ok(Term::tuple(vec![atom("ok"), list_from(entries)]))
        }
        // `getifaddrs(3)` essentially never fails on a healthy host; mirror
        // OTP's error tuple shape so a caller's `{ok, _} = ...` match raises
        // the same `badmatch` it would against C BEAM rather than a foreign
        // exception. `eafnosupport` matches the enotsup fallback OTP reaches
        // when the driver cannot enumerate.
        Err(_errno) => Ok(Term::tuple(vec![atom("error"), atom("eafnosupport")])),
    }
}

/// One interface's accumulated options, preserving address order.
struct Iface {
    name: String,
    flags: Vec<&'static str>,
    /// addr / netmask / broadaddr / dstaddr options, in kernel order.
    addr_opts: Vec<Term>,
    /// hwaddr options, appended last (OTP `hwaddr_last/1`).
    hwaddrs: Vec<Term>,
}

impl Iface {
    fn into_opts(self) -> Vec<Term> {
        let flags = list_from(self.flags.iter().map(|f| atom(f)).collect());
        let mut opts = Vec::with_capacity(1 + self.addr_opts.len() + self.hwaddrs.len());
        opts.push(Term::tuple(vec![atom("flags"), flags]));
        opts.extend(self.addr_opts);
        opts.extend(self.hwaddrs);
        opts
    }
}

/// Walk `getifaddrs(3)` and group entries by interface name (first-appearance
/// order), matching OTP's per-name aggregation.
fn collect_interfaces() -> Result<Vec<Iface>, i32> {
    let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: `getifaddrs` writes a heap-allocated linked list into `head` and
    // returns 0 on success. We free it via `freeifaddrs` before returning.
    let rc = unsafe { libc::getifaddrs(&mut head) };
    if rc != 0 {
        // SAFETY: reading the thread-local errno is always sound.
        return Err(unsafe { *libc::__errno_location() });
    }

    let mut order: Vec<String> = Vec::new();
    let mut ifaces: std::collections::HashMap<String, Iface> = std::collections::HashMap::new();

    let mut cur = head;
    while !cur.is_null() {
        // SAFETY: `cur` is a non-null node from the `getifaddrs` list, valid
        // until `freeifaddrs`. All field reads below stay within that node and
        // the sockaddr structures it points at (each at least `sa_family`
        // wide before we widen the cast per family).
        let entry = unsafe { &*cur };
        if entry.ifa_name.is_null() {
            cur = entry.ifa_next;
            continue;
        }
        // SAFETY: `ifa_name` is a NUL-terminated C string owned by the node.
        let name = unsafe { std::ffi::CStr::from_ptr(entry.ifa_name) }
            .to_string_lossy()
            .into_owned();

        if !ifaces.contains_key(&name) {
            order.push(name.clone());
            ifaces.insert(
                name.clone(),
                Iface {
                    name: name.clone(),
                    flags: decode_flags(entry.ifa_flags),
                    addr_opts: Vec::new(),
                    hwaddrs: Vec::new(),
                },
            );
        }
        let iface = ifaces.get_mut(&name).expect("inserted above");

        if !entry.ifa_addr.is_null() {
            // SAFETY: every sockaddr begins with `sa_family`; reading it is
            // sound before any family-specific widening.
            let family = unsafe { (*entry.ifa_addr).sa_family } as i32;
            match family {
                libc::AF_INET | libc::AF_INET6 => {
                    if let Some(addr) = sockaddr_to_tuple(entry.ifa_addr) {
                        iface.addr_opts.push(Term::tuple(vec![atom("addr"), addr]));
                    }
                    if !entry.ifa_netmask.is_null()
                        && let Some(mask) = sockaddr_to_tuple(entry.ifa_netmask)
                    {
                        iface
                            .addr_opts
                            .push(Term::tuple(vec![atom("netmask"), mask]));
                    }
                    // `ifa_ifu` aliases broadaddr / dstaddr (a C union). OTP
                    // reports `dstaddr` for point-to-point links, else
                    // `broadaddr` for broadcast links (inet_drv.c:6677-6685).
                    let flags = entry.ifa_flags as i32;
                    if !entry.ifa_ifu.is_null() {
                        if flags & libc::IFF_POINTOPOINT != 0 {
                            if let Some(dst) = sockaddr_to_tuple(entry.ifa_ifu) {
                                iface
                                    .addr_opts
                                    .push(Term::tuple(vec![atom("dstaddr"), dst]));
                            }
                        } else if flags & libc::IFF_BROADCAST != 0
                            && let Some(brd) = sockaddr_to_tuple(entry.ifa_ifu)
                        {
                            iface
                                .addr_opts
                                .push(Term::tuple(vec![atom("broadaddr"), brd]));
                        }
                    }
                }
                libc::AF_PACKET => {
                    if let Some(hw) = hwaddr_list(entry.ifa_addr) {
                        iface.hwaddrs.push(Term::tuple(vec![atom("hwaddr"), hw]));
                    }
                }
                _ => {}
            }
        }

        cur = entry.ifa_next;
    }

    // SAFETY: `head` is the list returned by the matching `getifaddrs` call and
    // has not been freed; no node pointers escape this function.
    unsafe { libc::freeifaddrs(head) };

    Ok(order
        .into_iter()
        .map(|n| ifaces.remove(&n).expect("name in order map"))
        .collect())
}

/// Decode `ifa_flags` into OTP's flag atom list, in OTP's bitenumlist order.
///
/// `running` mirrors `INET_IFF_RUNNING`, which `IFGET_FLAGS` derives from
/// IFF_UP -- NOT the OS IFF_RUNNING (`inet_drv.c:5456`).
fn decode_flags(ifa_flags: libc::c_uint) -> Vec<&'static str> {
    let f = ifa_flags as i32;
    let mut out = Vec::new();
    if f & libc::IFF_UP != 0 {
        out.push("up");
    }
    if f & libc::IFF_BROADCAST != 0 {
        out.push("broadcast");
    }
    if f & libc::IFF_LOOPBACK != 0 {
        out.push("loopback");
    }
    if f & libc::IFF_POINTOPOINT != 0 {
        out.push("pointtopoint");
    }
    if f & libc::IFF_UP != 0 {
        out.push("running");
    }
    if f & libc::IFF_MULTICAST != 0 {
        out.push("multicast");
    }
    out
}

/// Decode an AF_INET (4-tuple of octets) or AF_INET6 (8-tuple of big-endian
/// u16 segments) sockaddr into the OTP address tuple. Returns `None` for any
/// other family.
fn sockaddr_to_tuple(sa: *const libc::sockaddr) -> Option<Term> {
    if sa.is_null() {
        return None;
    }
    // SAFETY: `sa` is non-null and points at a sockaddr at least wide enough
    // for `sa_family`; we widen to the family-specific struct only after
    // matching the family, and each such struct is what the kernel stored here.
    let family = unsafe { (*sa).sa_family } as i32;
    match family {
        libc::AF_INET => {
            let sin = sa as *const libc::sockaddr_in;
            // SAFETY: family is AF_INET, so the kernel stored a sockaddr_in.
            let octets = unsafe { (*sin).sin_addr.s_addr }.to_ne_bytes();
            Some(Term::tuple(
                octets.iter().map(|&b| Term::from(b as i64)).collect(),
            ))
        }
        libc::AF_INET6 => {
            let sin6 = sa as *const libc::sockaddr_in6;
            // SAFETY: family is AF_INET6, so the kernel stored a sockaddr_in6.
            let bytes = unsafe { (*sin6).sin6_addr.s6_addr };
            let segs: Vec<Term> = (0..8)
                .map(|i| {
                    let seg = (u16::from(bytes[2 * i]) << 8) | u16::from(bytes[2 * i + 1]);
                    Term::from(seg as i64)
                })
                .collect();
            Some(Term::tuple(segs))
        }
        _ => None,
    }
}

/// Decode an AF_PACKET sockaddr's link-layer address into the OTP `hwaddr`
/// byte list. Returns `None` when the interface has no hardware address.
fn hwaddr_list(sa: *const libc::sockaddr) -> Option<Term> {
    let sll = sa as *const libc::sockaddr_ll;
    // SAFETY: caller verified family AF_PACKET, so the kernel stored a
    // sockaddr_ll; `sll_halen` bounds the readable `sll_addr` prefix.
    let (halen, addr) = unsafe { ((*sll).sll_halen as usize, (*sll).sll_addr) };
    if halen == 0 {
        return None;
    }
    let n = halen.min(addr.len());
    Some(list_from(
        addr[..n].iter().map(|&b| Term::from(b as i64)).collect(),
    ))
}

/// Build a proper Erlang list from a vector of terms.
fn list_from(items: Vec<Term>) -> Term {
    items
        .into_iter()
        .rev()
        .fold(Term::nil(), |tail, head| Term::cons(head, tail))
}

/// Encode a string as an OTP charlist (the interface name shape OTP's `inet`
/// backend returns -- a list of integer code points, not a binary).
fn string_to_charlist(s: &str) -> Term {
    s.bytes().rev().fold(Term::nil(), |tail, b| {
        Term::cons(Term::from(b as i64), tail)
    })
}

/// Intern a static atom string.
fn atom(name: &str) -> Term {
    let a: erly_symbols::Atom = name.parse().expect("valid static atom");
    Term::atom(a)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The native walk enumerates the host's interfaces and the loopback
    /// interface is always present with the `loopback` + `up` + `running`
    /// flags. Exact addresses are host-specific (covered by the DREAM-vs-OTP
    /// escript differential); here we pin the structural invariants the OTP
    /// shape guarantees on any Linux host.
    #[test]
    fn loopback_is_enumerated_with_loopback_flag() {
        let ifaces = collect_interfaces().expect("getifaddrs(3) succeeds on a healthy host");
        assert!(
            !ifaces.is_empty(),
            "expected at least the loopback interface"
        );

        let lo = ifaces
            .iter()
            .find(|i| i.name == "lo")
            .expect("loopback interface 'lo' present");
        assert!(
            lo.flags.contains(&"loopback"),
            "lo flags should include loopback: {:?}",
            lo.flags
        );
        // `running` is OTP's IFF_UP-emulated flag (inet_drv.c:5456): whenever
        // `up` is set, `running` follows. lo is up on any live host.
        if lo.flags.contains(&"up") {
            assert!(
                lo.flags.contains(&"running"),
                "running must accompany up (OTP IFF_UP emulation): {:?}",
                lo.flags
            );
        }
        // lo carries 127.0.0.1, so at least one address option is present.
        assert!(
            !lo.addr_opts.is_empty(),
            "lo should carry at least one address option"
        );
    }

    /// `decode_flags` emits OTP's bitenumlist order and the IFF_UP-driven
    /// `running` emulation -- not the OS IFF_RUNNING.
    #[test]
    fn decode_flags_order_and_running_emulation() {
        // up + broadcast + multicast (a typical ethernet interface).
        let f = (libc::IFF_UP | libc::IFF_BROADCAST | libc::IFF_MULTICAST) as libc::c_uint;
        assert_eq!(
            decode_flags(f),
            vec!["up", "broadcast", "running", "multicast"]
        );

        // loopback (no broadcast, no multicast) -- matches OTP's `lo`.
        let lo = (libc::IFF_UP | libc::IFF_LOOPBACK) as libc::c_uint;
        assert_eq!(decode_flags(lo), vec!["up", "loopback", "running"]);

        // A down interface: no up => no running.
        assert_eq!(
            decode_flags(libc::IFF_BROADCAST as libc::c_uint),
            vec!["broadcast"]
        );
    }
}
