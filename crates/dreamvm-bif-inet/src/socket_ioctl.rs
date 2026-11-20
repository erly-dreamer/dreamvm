//! `ioctl(2)` request and flag metadata tables for the modern `socket` host.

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

#[cfg(not(target_os = "linux"))]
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

#[cfg(not(target_os = "linux"))]
pub(crate) const IOCTL_FLAGS: &[(&str, i32)] = &[
    ("up", 0),
    ("broadcast", 0),
    ("debug", 0),
    ("loopback", 0),
    ("pointopoint", 0),
    ("notrailers", 0),
    ("knowsepoch", 0),
    ("running", 0),
    ("noarp", 0),
    ("promisc", 0),
    ("allmulti", 0),
    ("master", 0),
    ("oactive", 0),
    ("slave", 0),
    ("simplex", 0),
    ("multicast", 0),
    ("link0", 0),
    ("link1", 0),
    ("link2", 0),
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
