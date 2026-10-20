//! `inet:getifaddrs/0`: native host interface enumeration.
//!
//! DREAM creates classic sockets as `Resource` handles, not ports, so OTP's
//! `prim_inet:getifaddrs(Socket)`, which guards `is_port(Socket)`, raises a
//! `function_clause` on a DREAM socket. The default `inet` backend
//! (`inet:getifaddrs/0` -> `do_getifaddrs(inet, [])` -> `prim_inet:getifaddrs(S)`)
//! cannot operate on that representation. DREAM therefore shadows
//! `inet:getifaddrs/0` with a native walk over the host's `getifaddrs(3)`
//! linked list, producing the identical `{ok, [{Ifname, Ifopts}]}` shape.
//!
//! ## Result shape (matches `prim_inet:comp_ifaddrs/1`)
//!
//! Per interface, in first-appearance order: `{flags, [Flag]}` once, then for
//! each address `{addr, _}` / `{netmask, _}` and `{broadaddr, _}` (IFF_BROADCAST)
//! or `{dstaddr, _}` (IFF_POINTOPOINT), with every `{hwaddr, [byte]}` moved to
//! the end of the interface's option list (OTP's `hwaddr_last/1`).
//!
//! ## Flag list and ordering
//!
//! Follows OTP's `IFGET_FLAGS` composed with `type_ifopt(flags)`'s
//! `bitenumlist` decode order: `up` (IFF_UP), `broadcast` (IFF_BROADCAST),
//! `loopback` (IFF_LOOPBACK), `pointtopoint` (IFF_POINTOPOINT), `running`,
//! `multicast` (IFF_MULTICAST). `running` is deliberately driven by IFF_UP, not
//! the OS IFF_RUNNING; OTP's inet driver emulates it as IFF_UP.
//!
//! ## Unsafe surface
//!
//! The `getifaddrs`/`freeifaddrs` FFI pair and the `sockaddr` pointer walk. No
//! safe Rust wrapper exposes the per-interface flag / hwaddr data (socket2 and
//! rustix only surface typed socket options, not the interface table).
//! `#[allow(unsafe_code)]` scopes the exception to this module.
#![allow(unsafe_code)]

use std::collections::HashMap;
use std::ffi::CStr;

use dreamvm_bif_traits::{
    BifArgs, ExceptionSpec, NativeBuild, NativeBuilt, NativeCall, NativeCallInstallRejection,
};

use dreamvm_term::RegionSetTermBuildRejection;

use erly_symbols::Atom;

/// `inet:getifaddrs() -> {ok, [{Ifname, Ifopts}]} | {error, posix()}`.
///
/// OTP: `inet:getifaddrs/0` and `prim_inet:comp_ifaddrs/1`.

#[dreamvm_bif_macro::bif(module = "inet", name = "getifaddrs", arity = 0, cost = 30)]
pub fn bif_getifaddrs_0_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let interfaces = match collect_interfaces() {
        Ok(interfaces) => Some(interfaces),
        Err(CollectFailure::Io) => None,
        Err(CollectFailure::Storage) => return selected_raise(call, ExceptionSpec::SystemLimit),
    };
    call.return_built(args, &[], move |builder| {
        let (tag, value) = match interfaces {
            Some(interfaces) => {
                let mut entries = builder.nil()?;
                for interface in interfaces.into_iter().rev() {
                    let name = build_charlist(builder, &interface.name)?;
                    let mut options = builder.nil()?;
                    for option in interface.hwaddrs.into_iter().rev() {
                        let option = build_option(builder, option)?;
                        options = builder.cons(option, options)?;
                    }
                    for option in interface.addr_opts.into_iter().rev() {
                        let option = build_option(builder, option)?;
                        options = builder.cons(option, options)?;
                    }
                    let mut flags = builder.nil()?;
                    for flag in interface.flags.into_iter().rev() {
                        let flag = builder.atom(Atom::known(flag))?;
                        flags = builder.cons(flag, flags)?;
                    }
                    let flag_key = builder.atom(Atom::known("flags"))?;
                    let flag_option = builder.tuple(&[flag_key, flags])?;
                    options = builder.cons(flag_option, options)?;
                    let pair = builder.tuple(&[name, options])?;
                    entries = builder.cons(pair, entries)?;
                }
                ("ok", entries)
            }
            // The classic inet driver uses this fallback if enumeration is
            // unavailable. Preserve the existing native intercept's result.
            None => ("error", builder.atom(Atom::known("eafnosupport"))?),
        };
        let tag = builder.atom(Atom::known(tag))?;
        let result = builder.tuple(&[tag, value])?;
        builder.select(result)
    })
    .unwrap_or_else(|failure| selected_raise(call, selected_install_failure(failure)))
}

fn selected_install_failure(failure: NativeCallInstallRejection) -> ExceptionSpec {
    match failure {
        NativeCallInstallRejection::Allocation
        | NativeCallInstallRejection::Build(
            RegionSetTermBuildRejection::Allocation | RegionSetTermBuildRejection::Capacity,
        ) => ExceptionSpec::SystemLimit,
        _ => ExceptionSpec::RustPanic,
    }
}

fn selected_raise<'call>(
    call: &mut NativeCall<'call>,
    exception: ExceptionSpec,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.raise(exception)
        .expect("one selected inet:getifaddrs BIF installs at most one terminal")
}

fn build_charlist<'build>(
    builder: &mut NativeBuild<'_, 'build>,
    bytes: &[u8],
) -> Result<NativeBuilt<'build>, RegionSetTermBuildRejection> {
    let mut list = builder.nil()?;
    for byte in bytes.iter().rev().copied() {
        let head = builder.small(i64::from(byte))?;
        list = builder.cons(head, list)?;
    }
    Ok(list)
}

fn build_option<'build>(
    builder: &mut NativeBuild<'_, 'build>,
    option: HostOption,
) -> Result<NativeBuilt<'build>, RegionSetTermBuildRejection> {
    let value = match option.value {
        HostAddress::Ipv4([a, b, c, d]) => {
            let fields = [
                builder.small(i64::from(a))?,
                builder.small(i64::from(b))?,
                builder.small(i64::from(c))?,
                builder.small(i64::from(d))?,
            ];
            builder.tuple(&fields)?
        }
        HostAddress::Ipv6([a, b, c, d, e, f, g, h]) => {
            let fields = [
                builder.small(i64::from(a))?,
                builder.small(i64::from(b))?,
                builder.small(i64::from(c))?,
                builder.small(i64::from(d))?,
                builder.small(i64::from(e))?,
                builder.small(i64::from(f))?,
                builder.small(i64::from(g))?,
                builder.small(i64::from(h))?,
            ];
            builder.tuple(&fields)?
        }
        HostAddress::Hardware(bytes) => build_charlist(builder, &bytes)?,
    };
    let key = builder.atom(Atom::known(option.key))?;
    builder.tuple(&[key, value])
}

/// Plain host values collected before any selected result construction.
struct Iface {
    name: Vec<u8>,
    flags: Vec<&'static str>,
    /// Address options in kernel order.
    addr_opts: Vec<HostOption>,
    /// Hardware address options come last, as OTP's `hwaddr_last/1` does.
    hwaddrs: Vec<HostOption>,
}

struct HostOption {
    key: &'static str,
    value: HostAddress,
}

enum HostAddress {
    Ipv4([u8; 4]),
    Ipv6([u16; 8]),
    Hardware(Vec<u8>),
}

#[derive(Debug)]
enum CollectFailure {
    Io,
    Storage,
}

struct IfaddrsList(*mut libc::ifaddrs);

impl Drop for IfaddrsList {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: this is the list returned by the matching `getifaddrs`
            // call, owned exactly once until this guard drops.
            unsafe { libc::freeifaddrs(self.0) };
        }
    }
}

fn copy_bytes(bytes: &[u8]) -> Result<Vec<u8>, CollectFailure> {
    let mut copied = Vec::new();
    copied
        .try_reserve_exact(bytes.len())
        .map_err(|_| CollectFailure::Storage)?;
    copied.extend_from_slice(bytes);
    Ok(copied)
}

fn push_option(
    options: &mut Vec<HostOption>,
    key: &'static str,
    value: HostAddress,
) -> Result<(), CollectFailure> {
    options
        .try_reserve(1)
        .map_err(|_| CollectFailure::Storage)?;
    options.push(HostOption { key, value });
    Ok(())
}

/// Walk `getifaddrs(3)` and group entries by interface name in first-seen
/// order. Every kernel pointer is retired before returning host-only data.
fn collect_interfaces() -> Result<Vec<Iface>, CollectFailure> {
    let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: `getifaddrs` writes a list into `head` on success.
    let rc = unsafe { libc::getifaddrs(&mut head) };
    if rc != 0 {
        return Err(CollectFailure::Io);
    }
    let list = IfaddrsList(head);
    let mut positions: HashMap<&[u8], usize> = HashMap::new();
    let mut interfaces: Vec<Iface> = Vec::new();
    let mut cur = list.0;
    while !cur.is_null() {
        // SAFETY: `cur` is a live node of the owned libc list. All
        // family-specific reads below follow the node's address family.
        let entry = unsafe { &*cur };
        cur = entry.ifa_next;
        if entry.ifa_name.is_null() {
            continue;
        }
        // SAFETY: `ifa_name` is a NUL-terminated string owned by this node.
        let name = unsafe { CStr::from_ptr(entry.ifa_name) }.to_bytes();
        let index = if let Some(index) = positions.get(name).copied() {
            index
        } else {
            positions
                .try_reserve(1)
                .map_err(|_| CollectFailure::Storage)?;
            interfaces
                .try_reserve(1)
                .map_err(|_| CollectFailure::Storage)?;
            let index = interfaces.len();
            let owned_name = copy_bytes(name)?;
            let flags = decode_flags(entry.ifa_flags)?;
            positions.insert(name, index);
            interfaces.push(Iface {
                name: owned_name,
                flags,
                addr_opts: Vec::new(),
                hwaddrs: Vec::new(),
            });
            index
        };
        let iface = &mut interfaces[index];
        if entry.ifa_addr.is_null() {
            continue;
        }
        // SAFETY: every sockaddr starts with `sa_family`.
        let family = unsafe { (*entry.ifa_addr).sa_family } as i32;
        match family {
            libc::AF_INET | libc::AF_INET6 => {
                if let Some(addr) = sockaddr_to_host(entry.ifa_addr) {
                    push_option(&mut iface.addr_opts, "addr", addr)?;
                }
                if !entry.ifa_netmask.is_null()
                    && let Some(mask) = sockaddr_to_host(entry.ifa_netmask)
                {
                    push_option(&mut iface.addr_opts, "netmask", mask)?;
                }
                let flags = entry.ifa_flags as i32;
                if !entry.ifa_ifu.is_null() {
                    if flags & libc::IFF_POINTOPOINT != 0 {
                        if let Some(dst) = sockaddr_to_host(entry.ifa_ifu) {
                            push_option(&mut iface.addr_opts, "dstaddr", dst)?;
                        }
                    } else if flags & libc::IFF_BROADCAST != 0
                        && let Some(brd) = sockaddr_to_host(entry.ifa_ifu)
                    {
                        push_option(&mut iface.addr_opts, "broadaddr", brd)?;
                    }
                }
            }
            libc::AF_PACKET => {
                if let Some(hwaddr) = hwaddr_bytes(entry.ifa_addr)? {
                    push_option(&mut iface.hwaddrs, "hwaddr", HostAddress::Hardware(hwaddr))?;
                }
            }
            _ => {}
        }
    }
    drop(list);
    Ok(interfaces)
}

/// Decode `ifa_flags` into OTP's `bitenumlist` order. `running` is driven by
/// IFF_UP, following OTP's classic inet driver's emulation.
fn decode_flags(ifa_flags: libc::c_uint) -> Result<Vec<&'static str>, CollectFailure> {
    let f = ifa_flags as i32;
    let mut out = Vec::new();
    out.try_reserve_exact(6)
        .map_err(|_| CollectFailure::Storage)?;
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
    Ok(out)
}

/// Decode the kernel sockaddr into an IPv4 or IPv6 host value.
fn sockaddr_to_host(sa: *const libc::sockaddr) -> Option<HostAddress> {
    if sa.is_null() {
        return None;
    }
    // SAFETY: `sa` starts with `sa_family`; only the matching family widens
    // the pointer to its concrete libc sockaddr shape.
    let family = unsafe { (*sa).sa_family } as i32;
    match family {
        libc::AF_INET => {
            let sin = sa as *const libc::sockaddr_in;
            // SAFETY: this sockaddr carries AF_INET.
            let octets = unsafe { (*sin).sin_addr.s_addr }.to_ne_bytes();
            Some(HostAddress::Ipv4(octets))
        }
        libc::AF_INET6 => {
            let sin6 = sa as *const libc::sockaddr_in6;
            // SAFETY: this sockaddr carries AF_INET6.
            let bytes = unsafe { (*sin6).sin6_addr.s6_addr };
            let mut segs = [0u16; 8];
            for (i, seg) in segs.iter_mut().enumerate() {
                *seg = (u16::from(bytes[2 * i]) << 8) | u16::from(bytes[2 * i + 1]);
            }
            Some(HostAddress::Ipv6(segs))
        }
        _ => None,
    }
}

/// Copy an AF_PACKET link-layer address before the libc list is freed.
fn hwaddr_bytes(sa: *const libc::sockaddr) -> Result<Option<Vec<u8>>, CollectFailure> {
    let sll = sa as *const libc::sockaddr_ll;
    // SAFETY: caller verified AF_PACKET, so this is a `sockaddr_ll`.
    let (halen, addr) = unsafe { ((*sll).sll_halen as usize, (*sll).sll_addr) };
    if halen == 0 {
        return Ok(None);
    }
    let n = halen.min(addr.len());
    Ok(Some(copy_bytes(&addr[..n])?))
}

pub(crate) fn encode_inet_drv_getifaddrs() -> Result<Vec<u8>, i32> {
    let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: getifaddrs allocates the linked list into head
    let rc = unsafe { libc::getifaddrs(&mut head) };
    if rc != 0 {
        return Err(std::io::Error::last_os_error()
            .raw_os_error()
            .unwrap_or(libc::EINVAL));
    }
    let list = IfaddrsList(head);
    let mut out = Vec::new();
    out.push(1u8); // INET_REP_OK
    let mut cur = list.0;
    while !cur.is_null() {
        let entry = unsafe { &*cur };
        cur = entry.ifa_next;
        if entry.ifa_name.is_null() {
            continue;
        }
        let name = unsafe { CStr::from_ptr(entry.ifa_name) }.to_bytes();
        out.extend_from_slice(name);
        out.push(0u8);
        out.push(6u8); // INET_IFOPT_FLAGS
        let flags = crate::socket_ioctl::ifget_flags(entry.ifa_flags as i32);
        out.extend_from_slice(&flags.to_be_bytes());
        if !entry.ifa_addr.is_null() {
            let family = unsafe { (*entry.ifa_addr).sa_family } as i32;
            if family == libc::AF_INET || family == 0 || family == libc::AF_INET6 {
                push_opt_sockaddr(&mut out, 1u8, entry.ifa_addr); // INET_IFOPT_ADDR
                push_opt_sockaddr(&mut out, 5u8, entry.ifa_netmask); // INET_IFOPT_NETMASK
                let ifa_flags = entry.ifa_flags as i32;
                if !entry.ifa_ifu.is_null() {
                    if ifa_flags & libc::IFF_POINTOPOINT != 0 {
                        push_opt_sockaddr(&mut out, 3u8, entry.ifa_ifu); // INET_IFOPT_DSTADDR
                    } else if ifa_flags & libc::IFF_BROADCAST != 0 {
                        push_opt_sockaddr(&mut out, 2u8, entry.ifa_ifu); // INET_IFOPT_BROADADDR
                    }
                }
            } else if family == libc::AF_PACKET {
                let sll = entry.ifa_addr as *const libc::sockaddr_ll;
                let halen = unsafe { (*sll).sll_halen as usize };
                if halen > 1 {
                    let addr = unsafe { (*sll).sll_addr };
                    let n = halen.min(addr.len());
                    out.push(7u8); // INET_IFOPT_HWADDR
                    out.extend_from_slice(&(n as u16).to_be_bytes());
                    out.extend_from_slice(&addr[..n]);
                }
            }
        }
        out.push(0u8);
    }
    drop(list);
    Ok(out)
}

fn push_opt_sockaddr(out: &mut Vec<u8>, opt_tag: u8, sa: *const libc::sockaddr) {
    if sa.is_null() {
        return;
    }
    let prev_len = out.len();
    out.push(opt_tag);
    encode_ifa_sockaddr(out, sa);
    if out.len() == prev_len + 1 {
        out.pop();
    }
}

fn encode_ifa_sockaddr(out: &mut Vec<u8>, sa: *const libc::sockaddr) {
    let family = unsafe { (*sa).sa_family } as i32;
    if family == libc::AF_INET || family == 0 {
        let sin = sa as *const libc::sockaddr_in;
        let octets = unsafe { (*sin).sin_addr.s_addr }.to_ne_bytes();
        out.push(1u8); // INET_AF_INET
        out.extend_from_slice(&octets);
    } else if family == libc::AF_INET6 {
        let sin6 = sa as *const libc::sockaddr_in6;
        let bytes = unsafe { (*sin6).sin6_addr.s6_addr };
        out.push(2u8); // INET_AF_INET6
        out.extend_from_slice(&bytes);
    }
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
            .find(|i| i.name.as_slice() == b"lo")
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
            decode_flags(f).expect("small flag list"),
            vec!["up", "broadcast", "running", "multicast"]
        );

        // loopback (no broadcast, no multicast) -- matches OTP's `lo`.
        let lo = (libc::IFF_UP | libc::IFF_LOOPBACK) as libc::c_uint;
        assert_eq!(
            decode_flags(lo).expect("small flag list"),
            vec!["up", "loopback", "running"]
        );

        // A down interface: no up => no running.
        assert_eq!(
            decode_flags(libc::IFF_BROADCAST as libc::c_uint).expect("small flag list"),
            vec!["broadcast"]
        );
    }
}
