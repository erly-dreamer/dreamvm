//! The host-table control requests of OTP's `tcp_inet` and `udp_inet` port
//! drivers: service lookup and interface enumeration, read and set.
//!
//! `prim_inet` sends each request through `port_control/3` and decodes the
//! reply payload these functions build. The caller adds the reply status byte
//! and answers a closed port itself. Every function follows its namesake in
//! `erts/emulator/drivers/common/inet_drv.c`: `inet_ctl`'s
//! `INET_REQ_GETSERVBYNAME` and `INET_REQ_GETSERVBYPORT` cases,
//! `inet_ctl_getiflist`, `inet_ctl_ifget`, `inet_ctl_ifset`, and the
//! `getifaddrs(3)` build of `inet_ctl_getifaddrs`. Where the C code would
//! read past the request buffer, these functions answer `einval` instead.

use std::ffi::CString;
use std::io;
#[cfg(any(target_os = "linux", target_vendor = "apple"))]
use std::os::fd::AsRawFd;
use std::os::fd::BorrowedFd;

use crate::net::net_nif::SelectedIfaddrEntry;
use crate::net::net_nif::{
    SelectedIfaddr, SelectedIfaddrsHost, SockAddrOwned, getservbyname_lookup, getservbyport_lookup,
    selected_getifaddrs_host,
};
#[cfg(target_os = "linux")]
use crate::net::raw_sockopt::ioctl_ifconf;
#[cfg(any(target_os = "linux", target_vendor = "apple"))]
use crate::net::raw_sockopt::{IF_REQ_UNION_SIZE, ioctl_ifreq};
#[cfg(any(target_os = "linux", target_vendor = "apple"))]
use crate::net::socket_ioctl::named_request;

#[cfg(target_os = "linux")]
use libc::{
    SIOCGIFADDR, SIOCGIFBRDADDR, SIOCGIFDSTADDR, SIOCGIFFLAGS, SIOCGIFMTU, SIOCGIFNETMASK,
    SIOCSIFADDR, SIOCSIFBRDADDR, SIOCSIFDSTADDR, SIOCSIFFLAGS, SIOCSIFMTU, SIOCSIFNETMASK,
};

#[cfg(target_vendor = "apple")]
use darwin_ifreq::*;

// Darwin <sys/sockio.h>. The request numbers encode the native ifreq size.
// The existing ioctl adapter provides enough storage for its sockaddr union.
#[cfg(target_vendor = "apple")]
mod darwin_ifreq {
    const IFREQ_SIZE: usize = std::mem::size_of::<libc::ifreq>();
    const _: () = assert!(IFREQ_SIZE <= std::mem::size_of::<crate::net::raw_sockopt::IfReq>());

    pub(super) const SIOCGIFADDR: libc::c_ulong =
        nix::request_code_readwrite!(b'i', 33, IFREQ_SIZE);
    pub(super) const SIOCGIFBRDADDR: libc::c_ulong =
        nix::request_code_readwrite!(b'i', 35, IFREQ_SIZE);
    pub(super) const SIOCGIFDSTADDR: libc::c_ulong =
        nix::request_code_readwrite!(b'i', 34, IFREQ_SIZE);
    pub(super) const SIOCGIFFLAGS: libc::c_ulong =
        nix::request_code_readwrite!(b'i', 17, IFREQ_SIZE);
    pub(super) const SIOCGIFMTU: libc::c_ulong = nix::request_code_readwrite!(b'i', 51, IFREQ_SIZE);
    pub(super) const SIOCGIFNETMASK: libc::c_ulong =
        nix::request_code_readwrite!(b'i', 37, IFREQ_SIZE);
    pub(super) const SIOCSIFADDR: libc::c_ulong = nix::request_code_write!(b'i', 12, IFREQ_SIZE);
    pub(super) const SIOCSIFBRDADDR: libc::c_ulong = nix::request_code_write!(b'i', 19, IFREQ_SIZE);
    pub(super) const SIOCSIFDSTADDR: libc::c_ulong = nix::request_code_write!(b'i', 14, IFREQ_SIZE);
    pub(super) const SIOCSIFFLAGS: libc::c_ulong = nix::request_code_write!(b'i', 16, IFREQ_SIZE);
    pub(super) const SIOCSIFMTU: libc::c_ulong = nix::request_code_write!(b'i', 52, IFREQ_SIZE);
    pub(super) const SIOCSIFNETMASK: libc::c_ulong = nix::request_code_write!(b'i', 22, IFREQ_SIZE);
}

const INET_AF_INET: u8 = 1;
const INET_AF_INET6: u8 = 2;

const INET_IFOPT_ADDR: u8 = 1;
const INET_IFOPT_BROADADDR: u8 = 2;
const INET_IFOPT_DSTADDR: u8 = 3;
#[cfg(any(target_os = "linux", target_vendor = "apple"))]
const INET_IFOPT_MTU: u8 = 4;
const INET_IFOPT_NETMASK: u8 = 5;
const INET_IFOPT_FLAGS: u8 = 6;
const INET_IFOPT_HWADDR: u8 = 7;

const INET_IFF_UP: u32 = 0x0001;
const INET_IFF_BROADCAST: u32 = 0x0002;
const INET_IFF_LOOPBACK: u32 = 0x0004;
const INET_IFF_POINTTOPOINT: u32 = 0x0008;
const INET_IFF_RUNNING: u32 = 0x0010;
const INET_IFF_MULTICAST: u32 = 0x0020;
#[cfg(any(target_os = "linux", target_vendor = "apple"))]
const INET_IFF_DOWN: u32 = 0x0100;
#[cfg(any(target_os = "linux", target_vendor = "apple"))]
const INET_IFF_NBROADCAST: u32 = 0x0200;
#[cfg(any(target_os = "linux", target_vendor = "apple"))]
const INET_IFF_NPOINTTOPOINT: u32 = 0x0800;

/// `BUFSIZ`: the fixed reply buffer `inet_ctl_ifget` fills.
#[cfg(any(target_os = "linux", target_vendor = "apple"))]
const IFGET_BUFSIZ: usize = libc::BUFSIZ as usize;

#[cfg(target_os = "linux")]
/// `IFHWADDRLEN`: the hardware address length `SIOCGIFHWADDR` reports.
const IFHWADDRLEN: u16 = 6;

fn einval() -> io::Error {
    io::Error::from_raw_os_error(libc::EINVAL)
}

/// The C string a `memcpy` into a NUL-terminated buffer reads back: the bytes
/// up to the first NUL.
fn c_string(bytes: &[u8]) -> CString {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    CString::new(&bytes[..end]).expect("the prefix before the first NUL has none")
}

/// `INET_REQ_GETSERVBYNAME`: `[L1, Name, L2, Proto]` answers the service's
/// port as two big-endian bytes.
///
/// # Errors
///
/// `EINVAL` for a malformed request or an unknown service.
pub fn getservbyname(data: &[u8]) -> io::Result<[u8; 2]> {
    let [name_len, rest @ ..] = data else {
        return Err(einval());
    };
    let name_len = usize::from(*name_len);
    // The C length test also covers the protocol length byte after the name.
    if name_len >= rest.len() {
        return Err(einval());
    }
    let (name, rest) = rest.split_at(name_len);
    let [proto_len, rest @ ..] = rest else {
        return Err(einval());
    };
    let proto = rest.get(..usize::from(*proto_len)).ok_or_else(einval)?;
    let port = getservbyname_lookup(&c_string(name), Some(&c_string(proto))).ok_or_else(einval)?;
    Ok(port.to_be_bytes())
}

/// `INET_REQ_GETSERVBYPORT`: `[P1, P0, L1, Proto]` answers the service name.
///
/// # Errors
///
/// `EINVAL` for a malformed request or an unknown service.
pub fn getservbyport(data: &[u8]) -> io::Result<Vec<u8>> {
    let [p1, p0, proto_len, rest @ ..] = data else {
        return Err(einval());
    };
    let proto = rest.get(..usize::from(*proto_len)).ok_or_else(einval)?;
    getservbyport_lookup(u16::from_be_bytes([*p1, *p0]), Some(&c_string(proto))).ok_or_else(einval)
}

/// `INET_REQ_GETIFLIST`: the NUL-terminated names of the `SIOCGIFCONF`
/// entries with an IPv4 or IPv6 address.
///
/// # Errors
///
/// The `SIOCGIFCONF` failure.
#[cfg(target_os = "linux")]
pub fn getiflist(fd: BorrowedFd<'_>) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    for (name, sockaddr) in ioctl_ifconf(fd.as_raw_fd())? {
        let family = i32::from(u16::from_ne_bytes([sockaddr[0], sockaddr[1]]));
        if family == libc::AF_INET || family == libc::AF_INET6 {
            out.extend_from_slice(&name);
            out.push(0);
        }
    }
    Ok(out)
}

/// `INET_REQ_GETIFLIST`: NUL-terminated names of interfaces with IP addresses.
///
/// # Errors
/// A host interface enumeration error.
#[cfg(not(target_os = "linux"))]
pub fn getiflist(_fd: BorrowedFd<'_>) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    for entry in interface_entries()? {
        if matches!(entry.addr, Some(SelectedIfaddr::Inet(_))) {
            out.extend_from_slice(&entry.name);
            out.push(0);
        }
    }
    Ok(out)
}

/// Split `[NameLen, Name, Rest]`, the head of an `IFGET` or `IFSET` request.
#[cfg(any(target_os = "linux", target_vendor = "apple"))]
fn split_ifname(data: &[u8]) -> io::Result<(&[u8], &[u8])> {
    let [name_len, rest @ ..] = data else {
        return Err(einval());
    };
    let name_len = usize::from(*name_len);
    if name_len > rest.len() {
        return Err(einval());
    }
    Ok(rest.split_at(name_len))
}

/// `IFGET_FLAGS`: host interface flags as `INET_IFF_*` bits, with `running`
/// emulated by `up` as OTP does.
fn ifget_flags(flags: i32) -> u32 {
    let mut out = 0;
    if flags & libc::IFF_UP != 0 {
        out |= INET_IFF_UP | INET_IFF_RUNNING;
    }
    if flags & libc::IFF_BROADCAST != 0 {
        out |= INET_IFF_BROADCAST;
    }
    if flags & libc::IFF_LOOPBACK != 0 {
        out |= INET_IFF_LOOPBACK;
    }
    if flags & libc::IFF_POINTOPOINT != 0 {
        out |= INET_IFF_POINTTOPOINT;
    }
    if flags & libc::IFF_MULTICAST != 0 {
        out |= INET_IFF_MULTICAST;
    }
    out
}

/// `sockaddr_to_buf` for the `struct sockaddr` at the start of an `ifreq`
/// union. The address requests only report IPv4 addresses (family zero
/// included) and IPv6 addresses; any other family adds nothing.
#[cfg(any(target_os = "linux", target_vendor = "apple"))]
fn push_ifreq_sockaddr(out: &mut Vec<u8>, data: &[u8; IF_REQ_UNION_SIZE]) {
    #[cfg(target_os = "linux")]
    let family = i32::from(u16::from_ne_bytes([data[0], data[1]]));
    #[cfg(target_vendor = "apple")]
    let family = i32::from(data[1]);
    match family {
        libc::AF_INET | 0 => {
            out.push(INET_AF_INET);
            out.extend_from_slice(&data[4..8]);
        }
        libc::AF_INET6 => {
            out.push(INET_AF_INET6);
            out.extend_from_slice(&data[8..24]);
        }
        _ => {}
    }
}

#[cfg(any(target_os = "linux", target_vendor = "apple"))]
fn ifreq_short(data: &[u8; IF_REQ_UNION_SIZE]) -> i16 {
    i16::from_ne_bytes([data[0], data[1]])
}

/// `INET_REQ_IFGET`: `[NameLen, Name, Opt...]` answers each readable option
/// as `Opt, Value`. An option whose read fails is left out, except `flags`,
/// which then reads as no flags.
///
/// # Errors
///
/// `EINVAL` for a malformed request, an unknown option, or a reply past OTP's
/// fixed buffer.
#[cfg(any(target_os = "linux", target_vendor = "apple"))]
pub fn ifget(fd: BorrowedFd<'_>, data: &[u8]) -> io::Result<Vec<u8>> {
    let fd = fd.as_raw_fd();
    let (name, opts) = split_ifname(data)?;
    let mut req = named_request(name);
    #[cfg(target_vendor = "apple")]
    let name = req.name;
    let mut out = Vec::new();
    for &opt in opts {
        match opt {
            INET_IFOPT_ADDR | INET_IFOPT_BROADADDR | INET_IFOPT_DSTADDR | INET_IFOPT_NETMASK => {
                let request = match opt {
                    INET_IFOPT_ADDR => SIOCGIFADDR,
                    INET_IFOPT_BROADADDR => SIOCGIFBRDADDR,
                    INET_IFOPT_DSTADDR => SIOCGIFDSTADDR,
                    _ => SIOCGIFNETMASK,
                };
                if ioctl_ifreq(fd, request, &mut req).is_ok() {
                    out.push(opt);
                    push_ifreq_sockaddr(&mut out, &req.data);
                }
            }
            INET_IFOPT_HWADDR => {
                #[cfg(target_os = "linux")]
                if ioctl_ifreq(fd, libc::SIOCGIFHWADDR as libc::c_ulong, &mut req).is_ok() {
                    push_hwaddr(&mut out, &req.data[2..2 + usize::from(IFHWADDRLEN)]);
                }
                #[cfg(target_vendor = "apple")]
                {
                    let name = name.split(|&byte| byte == 0).next().unwrap_or_default();
                    let entries = interface_entries().map_err(|_| einval())?;
                    if let Some(addr) = entries
                        .iter()
                        .filter(|entry| entry.name == name)
                        .filter_map(|entry| entry.addr.as_ref())
                        .filter_map(SelectedIfaddr::hardware_address)
                        .find(|addr| !addr.is_empty())
                    {
                        push_hwaddr(&mut out, addr);
                    }
                }
            }
            INET_IFOPT_MTU => {
                if ioctl_ifreq(fd, SIOCGIFMTU, &mut req).is_ok() {
                    let mtu =
                        i32::from_ne_bytes([req.data[0], req.data[1], req.data[2], req.data[3]]);
                    out.push(opt);
                    out.extend_from_slice(&mtu.to_be_bytes());
                }
            }
            INET_IFOPT_FLAGS => {
                let flags = match ioctl_ifreq(fd, SIOCGIFFLAGS, &mut req) {
                    Ok(()) => i32::from(ifreq_short(&req.data)),
                    Err(_) => 0,
                };
                out.push(opt);
                out.extend_from_slice(&ifget_flags(flags).to_be_bytes());
            }
            _ => return Err(einval()),
        }
        if out.len() > IFGET_BUFSIZ {
            return Err(einval());
        }
    }
    Ok(out)
}

/// Interface option read on hosts without a supported interface ioctl ABI.
///
/// # Errors
/// Returns `ENOTSUP` on this host.
#[cfg(not(any(target_os = "linux", target_vendor = "apple")))]
pub fn ifget(_fd: BorrowedFd<'_>, _data: &[u8]) -> io::Result<Vec<u8>> {
    Err(io::Error::from_raw_os_error(libc::ENOTSUP))
}

/// Split `n` bytes off the front of `buf`.
#[cfg(any(target_os = "linux", target_vendor = "apple"))]
fn take(buf: &[u8], n: usize) -> io::Result<(&[u8], &[u8])> {
    if buf.len() < n {
        return Err(einval());
    }
    Ok(buf.split_at(n))
}

/// `buf_to_sockaddr`: decode `[Family, Address]` into the `struct sockaddr`
/// at the start of an `ifreq` union, returning the bytes after it.
#[cfg(any(target_os = "linux", target_vendor = "apple"))]
fn sockaddr_from_buf<'a>(
    buf: &'a [u8],
    data: &mut [u8; IF_REQ_UNION_SIZE],
) -> io::Result<&'a [u8]> {
    let [family, rest @ ..] = buf else {
        return Err(einval());
    };
    let (host_family, offset, len) = match *family {
        INET_AF_INET => (libc::AF_INET, 4, 4),
        #[cfg(target_os = "linux")]
        INET_AF_INET6 => (libc::AF_INET6, 8, 16),
        // Darwin's ifreq contains a 16-byte sockaddr.
        _ => return Err(einval()),
    };
    let (addr, rest) = take(rest, len)?;
    data[offset..offset + len].copy_from_slice(addr);
    #[cfg(target_os = "linux")]
    data[..2].copy_from_slice(&(host_family as u16).to_ne_bytes());
    #[cfg(target_vendor = "apple")]
    {
        data[0] = std::mem::size_of::<libc::sockaddr_in>() as u8;
        data[1] = host_family as u8;
    }
    Ok(rest)
}

/// `INET_REQ_IFSET`: `[NameLen, Name, Opt, Value...]` applies each option in
/// order. As in OTP, a rejected change is ignored; only a malformed request
/// fails, after the options before it were applied.
///
/// # Errors
///
/// `EINVAL` for a malformed request or an unknown option.
#[cfg(any(target_os = "linux", target_vendor = "apple"))]
pub fn ifset(fd: BorrowedFd<'_>, data: &[u8]) -> io::Result<()> {
    let fd = fd.as_raw_fd();
    let (name, mut buf) = split_ifname(data)?;
    let mut req = named_request(name);
    while let [opt, rest @ ..] = buf {
        buf = rest;
        match *opt {
            INET_IFOPT_ADDR | INET_IFOPT_BROADADDR | INET_IFOPT_DSTADDR | INET_IFOPT_NETMASK => {
                #[cfg(target_vendor = "apple")]
                if let [INET_AF_INET6, rest @ ..] = buf {
                    // The legacy Darwin ioctl uses an IPv4-sized ifreq.
                    (_, buf) = take(rest, 16)?;
                    continue;
                }
                buf = sockaddr_from_buf(buf, &mut req.data)?;
                let request = match *opt {
                    INET_IFOPT_ADDR => SIOCSIFADDR,
                    INET_IFOPT_BROADADDR => SIOCSIFBRDADDR,
                    INET_IFOPT_DSTADDR => SIOCSIFDSTADDR,
                    _ => SIOCSIFNETMASK,
                };
                let _ = ioctl_ifreq(fd, request, &mut req);
            }
            INET_IFOPT_HWADDR => {
                let (len, rest) = take(buf, 2)?;
                let (_hwaddr, rest) =
                    take(rest, usize::from(u16::from_be_bytes([len[0], len[1]])))?;
                buf = rest;
                #[cfg(target_os = "linux")]
                {
                    let hwaddr = _hwaddr;
                    // `ifr_hwaddr.sa_data` follows the two family bytes. OTP's
                    // `memcpy` is unbounded; the copy stops at the union's end.
                    req.data[2..16].fill(0);
                    let copied = hwaddr.len().min(IF_REQ_UNION_SIZE - 2);
                    req.data[2..2 + copied].copy_from_slice(&hwaddr[..copied]);
                    let _ = ioctl_ifreq(fd, libc::SIOCSIFHWADDR as libc::c_ulong, &mut req);
                }
            }
            INET_IFOPT_MTU => {
                let (mtu, rest) = take(buf, 4)?;
                buf = rest;
                let mtu = i32::from_be_bytes([mtu[0], mtu[1], mtu[2], mtu[3]]);
                req.data[..4].copy_from_slice(&mtu.to_ne_bytes());
                let _ = ioctl_ifreq(fd, SIOCSIFMTU, &mut req);
            }
            INET_IFOPT_FLAGS => {
                let (eflags, rest) = take(buf, 4)?;
                buf = rest;
                let eflags = u32::from_be_bytes([eflags[0], eflags[1], eflags[2], eflags[3]]);
                let flags0 = match ioctl_ifreq(fd, SIOCGIFFLAGS, &mut req) {
                    Ok(()) => i32::from(ifreq_short(&req.data)),
                    Err(_) => 0,
                };
                let mut flags = flags0;
                for (set, clear, bit) in [
                    (INET_IFF_UP, INET_IFF_DOWN, libc::IFF_UP),
                    (INET_IFF_BROADCAST, INET_IFF_NBROADCAST, libc::IFF_BROADCAST),
                    (
                        INET_IFF_POINTTOPOINT,
                        INET_IFF_NPOINTTOPOINT,
                        libc::IFF_POINTOPOINT,
                    ),
                ] {
                    if eflags & set != 0 {
                        flags |= bit;
                    }
                    if eflags & clear != 0 {
                        flags &= !bit;
                    }
                }
                if flags != flags0 {
                    req.data[..2].copy_from_slice(&(flags as i16).to_ne_bytes());
                    let _ = ioctl_ifreq(fd, SIOCSIFFLAGS, &mut req);
                }
            }
            _ => return Err(einval()),
        }
    }
    Ok(())
}

/// Interface option write on hosts without a supported interface ioctl ABI.
///
/// # Errors
/// Returns `ENOTSUP` on this host.
#[cfg(not(any(target_os = "linux", target_vendor = "apple")))]
pub fn ifset(_fd: BorrowedFd<'_>, _data: &[u8]) -> io::Result<()> {
    Err(io::Error::from_raw_os_error(libc::ENOTSUP))
}

/// `SOCKADDR_TO_BUF`: `Opt` and the encoded address, or nothing for an
/// address family OTP does not encode.
fn push_ifaddr(out: &mut Vec<u8>, opt: u8, addr: &SelectedIfaddr) {
    match addr {
        SelectedIfaddr::Inet(SockAddrOwned::V4 { octets, .. }) => {
            out.extend_from_slice(&[opt, INET_AF_INET]);
            out.extend_from_slice(octets);
        }
        SelectedIfaddr::Inet(SockAddrOwned::V6 { segs, .. }) => {
            out.extend_from_slice(&[opt, INET_AF_INET6]);
            for seg in segs {
                out.extend_from_slice(&seg.to_be_bytes());
            }
        }
        _ => {}
    }
}

fn push_hwaddr(out: &mut Vec<u8>, addr: &[u8]) {
    out.push(INET_IFOPT_HWADDR);
    out.extend_from_slice(&(addr.len() as u16).to_be_bytes());
    out.extend_from_slice(addr);
}

/// `INET_REQ_GETIFADDRS`: one record per `getifaddrs(3)` entry, each its
/// UTF-8 name, `NUL`, the `flags` option, its address options, and `NUL`.
///
/// # Errors
///
/// The `getifaddrs(3)` failure.
pub fn getifaddrs() -> io::Result<Vec<u8>> {
    let entries = interface_entries()?;
    let mut out = Vec::new();
    for entry in entries {
        // `utf8_encode`: the name's Latin-1 bytes as UTF-8.
        for &byte in &entry.name {
            if byte < 0x80 {
                out.push(byte);
            } else {
                out.extend_from_slice(&[0xC0 | (byte >> 6), 0x80 | (byte & 0x3F)]);
            }
        }
        out.extend_from_slice(&[0, INET_IFOPT_FLAGS]);
        out.extend_from_slice(&ifget_flags(entry.flags as i32).to_be_bytes());
        match &entry.addr {
            Some(addr @ SelectedIfaddr::Inet(_)) => {
                push_ifaddr(&mut out, INET_IFOPT_ADDR, addr);
                if let Some(netmask) = &entry.netmask {
                    push_ifaddr(&mut out, INET_IFOPT_NETMASK, netmask);
                }
                if let Some((kind, peer)) = &entry.peer {
                    let opt = if *kind == "dstaddr" {
                        INET_IFOPT_DSTADDR
                    } else {
                        INET_IFOPT_BROADADDR
                    };
                    push_ifaddr(&mut out, opt, peer);
                }
            }
            // `sockaddr_bufsz_need` above three: at least two address bytes.
            Some(link) => {
                if let Some(addr) = link.hardware_address().filter(|addr| addr.len() >= 2) {
                    push_hwaddr(&mut out, addr);
                }
            }
            None => {}
        }
        out.push(0);
    }
    Ok(out)
}

fn interface_entries() -> io::Result<Vec<SelectedIfaddrEntry>> {
    match selected_getifaddrs_host() {
        SelectedIfaddrsHost::Entries(entries) => Ok(entries),
        SelectedIfaddrsHost::Error(error) => Err(error),
        SelectedIfaddrsHost::SystemLimit => Err(io::Error::from_raw_os_error(libc::ENOMEM)),
    }
}

#[cfg(test)]
mod tests {
    use std::os::fd::AsFd;

    use super::*;

    #[cfg(target_os = "linux")]
    const LOOPBACK: &[u8] = b"lo";
    #[cfg(not(target_os = "linux"))]
    const LOOPBACK: &[u8] = b"lo0";

    fn udp_socket() -> socket2::Socket {
        socket2::Socket::new(socket2::Domain::IPV4, socket2::Type::DGRAM, None)
            .expect("an IPv4 UDP socket")
    }

    #[test]
    fn getservbyname_reads_the_services_table_and_rejects_short_requests() {
        assert_eq!(
            getservbyname(b"\x04echo\x03udp").expect("echo/udp"),
            7u16.to_be_bytes()
        );
        // The name length must leave room for the protocol length byte.
        assert_eq!(
            getservbyname(b"\x04echo").map_err(|e| e.raw_os_error()),
            Err(Some(libc::EINVAL))
        );
        // `any` is not special to the driver, unlike `net:getservbyname/2`.
        assert!(getservbyname(b"\x04echo\x03any").is_err());
    }

    #[test]
    fn getservbyport_reads_the_services_table_and_rejects_short_requests() {
        assert_eq!(getservbyport(b"\x00\x07\x03udp").expect("7/udp"), b"echo");
        assert!(getservbyport(b"\x00\x07\x04udp").is_err());
    }

    /// The `flags` option of an `IFGET` or `GETIFADDRS` reply for `lo`.
    fn loopback_flags(reply: &[u8], at: usize) -> u32 {
        assert_eq!(reply[at], INET_IFOPT_FLAGS);
        u32::from_be_bytes([reply[at + 1], reply[at + 2], reply[at + 3], reply[at + 4]])
    }

    #[cfg(target_vendor = "apple")]
    #[test]
    fn ifset_skips_ipv6_and_parses_following_options() {
        let socket = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        for opt in [
            INET_IFOPT_ADDR,
            INET_IFOPT_NETMASK,
            INET_IFOPT_BROADADDR,
            INET_IFOPT_DSTADDR,
        ] {
            let mut request = b"\x06nosuch".to_vec();
            request.extend([opt, INET_AF_INET6]);
            request.extend([0; 16]);
            request.extend([INET_IFOPT_MTU, 0, 0, 5, 220]);
            assert!(ifset(socket.as_fd(), &request).is_ok());
            assert!(ifset(socket.as_fd(), &request[..request.len() - 1]).is_err());
        }
    }

    #[test]
    fn interface_requests_report_loopback() {
        let socket = udp_socket();
        let names = getiflist(socket.as_fd()).expect("getiflist");
        assert!(names.split(|&b| b == 0).any(|name| name == LOOPBACK));

        let mut request = vec![LOOPBACK.len() as u8];
        request.extend_from_slice(LOOPBACK);
        request.extend_from_slice(&[INET_IFOPT_FLAGS, INET_IFOPT_ADDR]);
        let reply = ifget(socket.as_fd(), &request).expect("ifget loopback");
        assert_ne!(loopback_flags(&reply, 0) & INET_IFF_LOOPBACK, 0);
        assert_eq!(reply[5..], [INET_IFOPT_ADDR, INET_AF_INET, 127, 0, 0, 1]);
        assert!(ifget(socket.as_fd(), b"\x02lo\x09").is_err());
        assert!(ifget(socket.as_fd(), b"\x03lo").is_err());
    }

    #[test]
    fn ifset_validates_every_option_shape() {
        let socket = udp_socket();
        // A change the host rejects is ignored, as in OTP.
        assert!(ifset(socket.as_fd(), b"\x06nosuch\x04\x00\x00\x05\xdc").is_ok());
        assert!(ifset(socket.as_fd(), b"\x06nosuch\x04\x00\x00").is_err());
        assert!(ifset(socket.as_fd(), b"\x06nosuch\x01\x03").is_err());
        assert!(ifset(socket.as_fd(), b"\x06nosuch\x09").is_err());
    }

    #[test]
    fn getifaddrs_lists_loopback_with_its_address() {
        let reply = getifaddrs().expect("getifaddrs(3)");
        let name = [LOOPBACK, b"\0"].concat();
        let at = reply
            .windows(name.len())
            .position(|window| window == name)
            .expect("a record for loopback");
        assert_ne!(
            loopback_flags(&reply, at + name.len()) & INET_IFF_LOOPBACK,
            0
        );
        let address = [INET_IFOPT_ADDR, INET_AF_INET, 127, 0, 0, 1];
        assert!(reply.windows(address.len()).any(|window| window == address));
    }
}
