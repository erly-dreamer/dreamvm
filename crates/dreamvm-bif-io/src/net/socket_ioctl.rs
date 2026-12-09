//! `ioctl(2)` requests for the modern `socket` host: the request and flag
//! tables, and the safe request logic over `raw_sockopt`'s syscalls.

use std::io;

use crate::net::raw_sockopt::{
    IF_NAME_SIZE, IF_REQ_UNION_SIZE, IfReq, ioctl_ifconf, ioctl_ifreq, ioctl_int,
};

/// Whether a named request reads (get) or writes (set) interface state, and
/// what argument shape `socket.erl` hands it.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum IoctlShape {
    /// `ioctl/2`: no argument beyond the request.
    Nullary,
    /// `ioctl/3` with an interface index.
    Index,
    /// `ioctl/3` with an interface name.
    Name,
    /// `ioctl/4` with an interface name and a value.
    Set,
}

/// `SIOCATMARK`: read the out-of-band mark (`<asm-generic/sockios.h>`).
#[cfg(target_os = "linux")]
const SIOCATMARK: libc::c_ulong = 0x8905;

/// Darwin <sys/sockio.h> defines this request as `_IOR('s', 7, int)`.
#[cfg(target_vendor = "apple")]
const SIOCATMARK: libc::c_ulong =
    nix::request_code_read!(b's', 7, std::mem::size_of::<libc::c_int>());

/// Every request DREAM's modern host implements, with its Linux request code
/// and argument shape. `socket:supports(ioctl_requests)` reports these names.
#[cfg(target_os = "linux")]
pub(crate) const IOCTL_REQUESTS: &[(&str, libc::c_ulong, IoctlShape)] = &[
    (
        "nread",
        libc::FIONREAD as libc::c_ulong,
        IoctlShape::Nullary,
    ),
    ("atmark", SIOCATMARK, IoctlShape::Nullary),
    (
        "gifconf",
        libc::SIOCGIFCONF as libc::c_ulong,
        IoctlShape::Nullary,
    ),
    (
        "gifname",
        libc::SIOCGIFNAME as libc::c_ulong,
        IoctlShape::Index,
    ),
    (
        "gifindex",
        libc::SIOCGIFINDEX as libc::c_ulong,
        IoctlShape::Name,
    ),
    (
        "gifflags",
        libc::SIOCGIFFLAGS as libc::c_ulong,
        IoctlShape::Name,
    ),
    (
        "gifaddr",
        libc::SIOCGIFADDR as libc::c_ulong,
        IoctlShape::Name,
    ),
    (
        "gifdstaddr",
        libc::SIOCGIFDSTADDR as libc::c_ulong,
        IoctlShape::Name,
    ),
    (
        "gifbrdaddr",
        libc::SIOCGIFBRDADDR as libc::c_ulong,
        IoctlShape::Name,
    ),
    (
        "gifnetmask",
        libc::SIOCGIFNETMASK as libc::c_ulong,
        IoctlShape::Name,
    ),
    (
        "gifmtu",
        libc::SIOCGIFMTU as libc::c_ulong,
        IoctlShape::Name,
    ),
    (
        "gifhwaddr",
        libc::SIOCGIFHWADDR as libc::c_ulong,
        IoctlShape::Name,
    ),
    (
        "gifmap",
        libc::SIOCGIFMAP as libc::c_ulong,
        IoctlShape::Name,
    ),
    (
        "giftxqlen",
        libc::SIOCGIFTXQLEN as libc::c_ulong,
        IoctlShape::Name,
    ),
    (
        "sifflags",
        libc::SIOCSIFFLAGS as libc::c_ulong,
        IoctlShape::Set,
    ),
    (
        "sifaddr",
        libc::SIOCSIFADDR as libc::c_ulong,
        IoctlShape::Set,
    ),
    (
        "sifdstaddr",
        libc::SIOCSIFDSTADDR as libc::c_ulong,
        IoctlShape::Set,
    ),
    (
        "sifbrdaddr",
        libc::SIOCSIFBRDADDR as libc::c_ulong,
        IoctlShape::Set,
    ),
    ("sifmtu", libc::SIOCSIFMTU as libc::c_ulong, IoctlShape::Set),
    (
        "siftxqlen",
        libc::SIOCSIFTXQLEN as libc::c_ulong,
        IoctlShape::Set,
    ),
];

#[cfg(target_vendor = "apple")]
pub(crate) const IOCTL_REQUESTS: &[(&str, libc::c_ulong, IoctlShape)] = &[
    (
        "nread",
        libc::FIONREAD as libc::c_ulong,
        IoctlShape::Nullary,
    ),
    ("atmark", SIOCATMARK, IoctlShape::Nullary),
];

#[cfg(not(any(target_os = "linux", target_vendor = "apple")))]
pub(crate) const IOCTL_REQUESTS: &[(&str, libc::c_ulong, IoctlShape)] = &[];

/// OTP's `esock_ioctl_flags` table, in declaration order.
#[cfg(target_os = "linux")]
pub(crate) const IOCTL_FLAGS: &[(&str, i32)] = &[
    ("up", libc::IFF_UP),
    ("broadcast", libc::IFF_BROADCAST),
    ("debug", libc::IFF_DEBUG),
    ("loopback", libc::IFF_LOOPBACK),
    ("pointopoint", libc::IFF_POINTOPOINT),
    ("notrailers", libc::IFF_NOTRAILERS),
    ("knowsepoch", 0),
    ("running", libc::IFF_RUNNING),
    ("noarp", libc::IFF_NOARP),
    ("promisc", libc::IFF_PROMISC),
    ("allmulti", libc::IFF_ALLMULTI),
    ("master", libc::IFF_MASTER),
    ("oactive", 0),
    ("slave", libc::IFF_SLAVE),
    ("simplex", 0),
    ("multicast", libc::IFF_MULTICAST),
    ("link0", 0),
    ("link1", 0),
    ("link2", 0),
    ("portsel", libc::IFF_PORTSEL),
    ("automedia", libc::IFF_AUTOMEDIA),
    ("dynamic", libc::IFF_DYNAMIC),
    ("cantconfig", 0),
    ("lower_up", libc::IFF_LOWER_UP),
    ("ppromisc", 0),
    ("dormant", libc::IFF_DORMANT),
    ("monitor", 0),
    ("echo", libc::IFF_ECHO),
    ("staticarp", 0),
    ("dying", 0),
    ("renaming", 0),
    ("nogroup", 0),
    ("dhcprunning", 0),
    ("private", 0),
];

#[cfg(target_vendor = "apple")]
macro_rules! apple_flag {
    ($flag:ident) => {
        libc::$flag
    };
}

#[cfg(not(any(target_os = "linux", target_vendor = "apple")))]
macro_rules! apple_flag {
    ($flag:ident) => {
        0
    };
}

#[cfg(not(target_os = "linux"))]
pub(crate) const IOCTL_FLAGS: &[(&str, i32)] = &[
    ("up", apple_flag!(IFF_UP)),
    ("broadcast", apple_flag!(IFF_BROADCAST)),
    ("debug", apple_flag!(IFF_DEBUG)),
    ("loopback", apple_flag!(IFF_LOOPBACK)),
    ("pointopoint", apple_flag!(IFF_POINTOPOINT)),
    ("notrailers", apple_flag!(IFF_NOTRAILERS)),
    ("knowsepoch", 0),
    ("running", apple_flag!(IFF_RUNNING)),
    ("noarp", apple_flag!(IFF_NOARP)),
    ("promisc", apple_flag!(IFF_PROMISC)),
    ("allmulti", apple_flag!(IFF_ALLMULTI)),
    ("master", 0),
    ("oactive", apple_flag!(IFF_OACTIVE)),
    ("slave", 0),
    ("simplex", apple_flag!(IFF_SIMPLEX)),
    ("multicast", apple_flag!(IFF_MULTICAST)),
    ("link0", apple_flag!(IFF_LINK0)),
    ("link1", apple_flag!(IFF_LINK1)),
    ("link2", apple_flag!(IFF_LINK2)),
    ("portsel", 0),
    ("automedia", 0),
    ("dynamic", 0),
    ("cantconfig", 0),
    ("lower_up", 0),
    ("ppromisc", 0),
    ("dormant", 0),
    ("monitor", 0),
    ("echo", 0),
    ("staticarp", 0),
    ("dying", 0),
    ("renaming", 0),
    ("nogroup", 0),
    ("dhcprunning", 0),
    ("private", 0),
];

/// One device-control read, as host facts the caller encodes.
pub(crate) enum IoctlRead {
    Integer(i32),
    Boolean(bool),
    InterfaceName(Vec<u8>),
    Flags(i16),
    Sockaddr([u8; 16]),
    HardwareAddress([u8; 16]),
    DeviceMap([u8; IF_REQ_UNION_SIZE]),
    Interfaces(Vec<(Vec<u8>, [u8; 16])>),
}

/// A value written by an `ioctl/4` set request.
#[derive(Clone, Copy)]
pub(crate) enum IoctlWrite {
    Integer(i32),
    Sockaddr([u8; 16]),
}

/// A zeroed request naming `interface`, truncated to `IFNAMSIZ - 1` bytes as
/// OTP's `IOCTL_GET_REQUEST3_DECL` does.
pub(crate) fn named_request(interface: &[u8]) -> IfReq {
    let mut req = IfReq {
        name: [0; IF_NAME_SIZE],
        data: [0; IF_REQ_UNION_SIZE],
    };
    let len = interface.len().min(IF_NAME_SIZE - 1);
    req.name[..len].copy_from_slice(&interface[..len]);
    req
}

fn request_int(req: &IfReq) -> i32 {
    i32::from_ne_bytes([req.data[0], req.data[1], req.data[2], req.data[3]])
}

fn request_short(req: &IfReq) -> i16 {
    i16::from_ne_bytes([req.data[0], req.data[1]])
}

fn request_sockaddr(req: &IfReq) -> [u8; 16] {
    let mut sockaddr = [0u8; 16];
    sockaddr.copy_from_slice(&req.data[..16]);
    sockaddr
}

/// `ioctl/2`: `nread`, `atmark`, or `gifconf`.
pub(crate) fn ioctl_nullary(fd: i32, name: &str, request: libc::c_ulong) -> io::Result<IoctlRead> {
    if name == "gifconf" {
        return ioctl_ifconf(fd).map(IoctlRead::Interfaces);
    }
    let value = ioctl_int(fd, request)?;
    Ok(if name == "atmark" {
        IoctlRead::Boolean(value != 0)
    } else {
        IoctlRead::Integer(value)
    })
}

/// `ioctl/3` `gifname`: the name of the interface with `index`.
pub(crate) fn ioctl_by_index(fd: i32, request: libc::c_ulong, index: i32) -> io::Result<IoctlRead> {
    let mut req = named_request(&[]);
    req.data[..4].copy_from_slice(&index.to_ne_bytes());
    ioctl_ifreq(fd, request, &mut req)?;
    let end = req
        .name
        .iter()
        .position(|b| *b == 0)
        .unwrap_or(IF_NAME_SIZE);
    Ok(IoctlRead::InterfaceName(req.name[..end].to_vec()))
}

/// `ioctl/3` read requests on a named interface.
pub(crate) fn ioctl_by_name(
    fd: i32,
    name: &str,
    request: libc::c_ulong,
    interface: &[u8],
) -> io::Result<IoctlRead> {
    let mut req = named_request(interface);
    ioctl_ifreq(fd, request, &mut req)?;
    Ok(match name {
        "gifindex" | "gifmtu" | "giftxqlen" => IoctlRead::Integer(request_int(&req)),
        "gifflags" => IoctlRead::Flags(request_short(&req)),
        "gifhwaddr" => IoctlRead::HardwareAddress(request_sockaddr(&req)),
        "gifmap" => IoctlRead::DeviceMap(req.data),
        _ => IoctlRead::Sockaddr(request_sockaddr(&req)),
    })
}

/// `ioctl/4` integer and address set requests.
pub(crate) fn ioctl_set(
    fd: i32,
    request: libc::c_ulong,
    interface: &[u8],
    value: IoctlWrite,
) -> io::Result<()> {
    let mut req = named_request(interface);
    match value {
        IoctlWrite::Integer(value) => req.data[..4].copy_from_slice(&value.to_ne_bytes()),
        IoctlWrite::Sockaddr(value) => req.data[..16].copy_from_slice(&value),
    }
    ioctl_ifreq(fd, request, &mut req)
}

/// `ioctl/4` `sifflags`: read the current flags, then apply `decode`'s
/// `(mask, set)` changes in order, keeping OTP's get-before-validate order.
#[cfg(target_os = "linux")]
pub(crate) fn ioctl_set_flags<E>(
    fd: i32,
    request: libc::c_ulong,
    interface: &[u8],
    decode: impl FnOnce() -> Result<Vec<(i32, bool)>, E>,
) -> io::Result<Result<(), E>> {
    let mut req = named_request(interface);
    ioctl_ifreq(fd, libc::SIOCGIFFLAGS as libc::c_ulong, &mut req)?;
    let changes = match decode() {
        Ok(changes) => changes,
        Err(error) => return Ok(Err(error)),
    };
    let mut flags = i32::from(request_short(&req)) & 0xffff;
    for (bit, set) in changes {
        if set {
            flags |= bit;
        } else {
            flags &= !bit;
        }
    }
    req.data[..2].copy_from_slice(&(flags as i16).to_ne_bytes());
    ioctl_ifreq(fd, request, &mut req)?;
    Ok(Ok(()))
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn ioctl_set_flags<E>(
    _fd: i32,
    _request: libc::c_ulong,
    _interface: &[u8],
    _decode: impl FnOnce() -> Result<Vec<(i32, bool)>, E>,
) -> io::Result<Result<(), E>> {
    Err(io::Error::from_raw_os_error(libc::ENOTSUP))
}

/// The OTP name of a hardware address family, `esock_encode_hwsockaddr`.
pub(crate) fn hardware_family(family: u16) -> Option<&'static str> {
    #[cfg(target_os = "linux")]
    {
        match family {
            libc::ARPHRD_NETROM => Some("netrom"),
            libc::ARPHRD_ETHER => Some("ether"),
            libc::ARPHRD_IEEE802 => Some("ieee802"),
            libc::ARPHRD_DLCI => Some("dlci"),
            libc::ARPHRD_IEEE1394 => Some("ieee1394"),
            libc::ARPHRD_LOOPBACK => Some("loopback"),
            519 => Some("rawip"),
            libc::ARPHRD_NONE => Some("none"),
            _ => None,
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = family;
        None
    }
}
