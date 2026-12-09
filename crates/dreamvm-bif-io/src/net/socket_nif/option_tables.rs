//! Declarative option tables and option-name lookup.

#[cfg(target_os = "linux")]
use libc::{IP_RECVOPTS, IP_RETOPTS};

// Darwin's <netinet/in.h>. The pinned Rust libc omits these constants.
#[cfg(target_vendor = "apple")]
const IP_RECVOPTS: libc::c_int = 5;
#[cfg(target_vendor = "apple")]
const IP_RETOPTS: libc::c_int = 8;

// ---------------------------------------------------------------------------
// prim_socket:setopt/3, getopt/2
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// The kernel option table
// ---------------------------------------------------------------------------

/// How a plain kernel option's value crosses the `setsockopt(2)` boundary.
///
/// OTP: the four value codecs the option tables in
/// `erts/emulator/nifs/common/prim_socket_nif.c` point at, `esock_setopt_*`
/// and `esock_getopt_*` for `bool_opt`, `int_opt`, `uint_opt`, and `str_opt`.
/// Anything with more structure than these keeps a handler of its own.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum OptShape {
    /// `esock_decode_bool` and `esock_encode_bool` over a `c_int` 0/1. Only
    /// the atoms `true` and `false`; an integer is `{invalid, value}`.
    Bool,
    /// A `c_int`, as `GET_INT` accepts it.
    Int,
    /// An `unsigned int`, as `GET_UINT` accepts it. `TCP_USER_TIMEOUT` is the
    /// only option OTP reads this way.
    #[cfg(target_os = "linux")]
    Uint,
    /// A NUL-padded string written from a charlist or a binary of at most
    /// `write_max - 1` bytes and read back as a charlist from a `read_max`-byte
    /// buffer. OTP gives `SO_BINDTODEVICE` one more byte to read than to write.
    /// `strip_nul` drops a trailing NUL the kernel reported, which OTP does for
    /// `TCP_CONGESTION` and not for `SO_BINDTODEVICE`.
    #[cfg(target_os = "linux")]
    Str {
        write_max: usize,
        read_max: usize,
        strip_nul: bool,
    },
}

/// Whether the kernel option can be written, read, or both.
///
/// A `NULL` setter or getter in OTP's table is `{invalid, {socket_option, _}}`
/// from `esock_setopt` / `esock_getopt`, distinct from the option being
/// unknown, and distinct again from the kernel refusing the call.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum OptAccess {
    ReadWrite,
    ReadOnly,
    WriteOnly,
}

/// One kernel socket option DREAM carries to and from `setsockopt(2)` without
/// interpreting its value.
///
/// The table is the implementation *and* the capability answer: the
/// `options` list of `prim_socket:nif_supports/1` reads it, so an option
/// cannot be hosted without being listed or listed without being hosted.
pub(crate) struct PlainOpt {
    pub(crate) name: &'static str,
    pub(crate) sys_level: libc::c_int,
    pub(crate) sys_opt: libc::c_int,
    pub(crate) shape: OptShape,
    pub(crate) access: OptAccess,
    /// Whether this target has the option at all. A `false` row is invisible
    /// to both the lookup and the capability answer, which is how OTP's own
    /// `#ifdef`-guarded entries behave.
    pub(crate) hosted: bool,
}

/// Build one `PlainOpt` row.
macro_rules! plain_opt {
    ($name:literal, $level:expr, $opt:expr, $shape:expr) => {
        PlainOpt {
            name: $name,
            sys_level: $level,
            sys_opt: $opt,
            shape: $shape,
            access: OptAccess::ReadWrite,
            hosted: true,
        }
    };
    ($name:literal, $level:expr, $opt:expr, $shape:expr, read_only) => {
        PlainOpt {
            name: $name,
            sys_level: $level,
            sys_opt: $opt,
            shape: $shape,
            access: OptAccess::ReadOnly,
            hosted: true,
        }
    };
    ($name:literal, $level:expr, $opt:expr, $shape:expr, write_only) => {
        PlainOpt {
            name: $name,
            sys_level: $level,
            sys_opt: $opt,
            shape: $shape,
            access: OptAccess::WriteOnly,
            hosted: true,
        }
    };
    ($name:literal, $level:expr, $opt:expr, $shape:expr, hosted = $hosted:expr) => {
        PlainOpt {
            name: $name,
            sys_level: $level,
            sys_opt: $opt,
            shape: $shape,
            access: OptAccess::ReadWrite,
            hosted: $hosted,
        }
    };
}

/// Whether this target exposes `SO_REUSEPORT`, which OTP guards the same way.
pub(super) const REUSEPORT_HOSTED: bool = cfg!(all(
    unix,
    not(any(
        target_os = "solaris",
        target_os = "illumos",
        target_os = "cygwin"
    ))
));

/// `SOL_SOCKET` options with a plain value.
pub(super) const PLAIN_SOCKET_OPTIONS: &[PlainOpt] = &[
    plain_opt!(
        "acceptconn",
        libc::SOL_SOCKET,
        libc::SO_ACCEPTCONN,
        OptShape::Bool
    ),
    #[cfg(target_os = "linux")]
    plain_opt!(
        "bindtodevice",
        libc::SOL_SOCKET,
        libc::SO_BINDTODEVICE,
        OptShape::Str {
            write_max: libc::IFNAMSIZ,
            read_max: libc::IFNAMSIZ + 1,
            strip_nul: false
        }
    ),
    plain_opt!(
        "broadcast",
        libc::SOL_SOCKET,
        libc::SO_BROADCAST,
        OptShape::Bool
    ),
    // `SO_DEBUG` is an *integer* option on OTP, not a boolean one.
    plain_opt!("debug", libc::SOL_SOCKET, libc::SO_DEBUG, OptShape::Int),
    plain_opt!(
        "dontroute",
        libc::SOL_SOCKET,
        libc::SO_DONTROUTE,
        OptShape::Bool
    ),
    plain_opt!(
        "keepalive",
        libc::SOL_SOCKET,
        libc::SO_KEEPALIVE,
        OptShape::Bool
    ),
    plain_opt!(
        "oobinline",
        libc::SOL_SOCKET,
        libc::SO_OOBINLINE,
        OptShape::Bool
    ),
    #[cfg(target_os = "linux")]
    plain_opt!(
        "passcred",
        libc::SOL_SOCKET,
        libc::SO_PASSCRED,
        OptShape::Bool
    ),
    // Served, but reported unsupported: `prim_socket.erl`'s
    // `prim_socket.erl` itself reports `{socket, peek_off}` unsupported on
    // every host, because `recv` with the `peek` flag can loop forever while
    // a peek offset is set. The option still reads and writes.
    #[cfg(target_os = "linux")]
    plain_opt!(
        "peek_off",
        libc::SOL_SOCKET,
        libc::SO_PEEK_OFF,
        OptShape::Int
    ),
    #[cfg(target_os = "linux")]
    plain_opt!(
        "priority",
        libc::SOL_SOCKET,
        libc::SO_PRIORITY,
        OptShape::Int
    ),
    plain_opt!("rcvbuf", libc::SOL_SOCKET, libc::SO_RCVBUF, OptShape::Int),
    plain_opt!(
        "rcvlowat",
        libc::SOL_SOCKET,
        libc::SO_RCVLOWAT,
        OptShape::Int
    ),
    plain_opt!(
        "reuseaddr",
        libc::SOL_SOCKET,
        libc::SO_REUSEADDR,
        OptShape::Bool
    ),
    plain_opt!(
        "reuseport",
        libc::SOL_SOCKET,
        libc::SO_REUSEPORT,
        OptShape::Bool,
        hosted = REUSEPORT_HOSTED
    ),
    plain_opt!("sndbuf", libc::SOL_SOCKET, libc::SO_SNDBUF, OptShape::Int),
    plain_opt!(
        "sndlowat",
        libc::SOL_SOCKET,
        libc::SO_SNDLOWAT,
        OptShape::Int
    ),
    plain_opt!(
        "timestamp",
        libc::SOL_SOCKET,
        libc::SO_TIMESTAMP,
        OptShape::Bool
    ),
    #[cfg(target_os = "linux")]
    plain_opt!(
        "timestampns",
        libc::SOL_SOCKET,
        libc::SO_TIMESTAMPNS,
        OptShape::Bool
    ),
];

/// `IPPROTO_IP` options with a plain value.
pub(super) const PLAIN_IP_OPTIONS: &[PlainOpt] = &[
    #[cfg(target_os = "linux")]
    plain_opt!(
        "freebind",
        libc::IPPROTO_IP,
        libc::IP_FREEBIND,
        OptShape::Bool
    ),
    plain_opt!(
        "hdrincl",
        libc::IPPROTO_IP,
        libc::IP_HDRINCL,
        OptShape::Bool
    ),
    #[cfg(target_os = "linux")]
    plain_opt!("minttl", libc::IPPROTO_IP, libc::IP_MINTTL, OptShape::Int),
    #[cfg(target_os = "linux")]
    plain_opt!(
        "mtu",
        libc::IPPROTO_IP,
        libc::IP_MTU,
        OptShape::Int,
        read_only
    ),
    #[cfg(target_os = "linux")]
    plain_opt!(
        "multicast_all",
        libc::IPPROTO_IP,
        libc::IP_MULTICAST_ALL,
        OptShape::Bool
    ),
    plain_opt!(
        "multicast_loop",
        libc::IPPROTO_IP,
        libc::IP_MULTICAST_LOOP,
        OptShape::Bool
    ),
    plain_opt!(
        "multicast_ttl",
        libc::IPPROTO_IP,
        libc::IP_MULTICAST_TTL,
        OptShape::Int
    ),
    #[cfg(target_os = "linux")]
    plain_opt!(
        "nodefrag",
        libc::IPPROTO_IP,
        libc::IP_NODEFRAG,
        OptShape::Bool
    ),
    plain_opt!(
        "pktinfo",
        libc::IPPROTO_IP,
        libc::IP_PKTINFO,
        OptShape::Bool
    ),
    #[cfg(target_os = "linux")]
    plain_opt!(
        "recverr",
        libc::IPPROTO_IP,
        libc::IP_RECVERR,
        OptShape::Bool
    ),
    #[cfg(any(target_os = "linux", target_vendor = "apple"))]
    plain_opt!("recvopts", libc::IPPROTO_IP, IP_RECVOPTS, OptShape::Bool),
    #[cfg(target_os = "linux")]
    plain_opt!(
        "recvorigdstaddr",
        libc::IPPROTO_IP,
        libc::IP_RECVORIGDSTADDR,
        OptShape::Bool
    ),
    plain_opt!(
        "recvtos",
        libc::IPPROTO_IP,
        libc::IP_RECVTOS,
        OptShape::Bool
    ),
    plain_opt!(
        "recvttl",
        libc::IPPROTO_IP,
        libc::IP_RECVTTL,
        OptShape::Bool
    ),
    #[cfg(any(target_os = "linux", target_vendor = "apple"))]
    plain_opt!("retopts", libc::IPPROTO_IP, IP_RETOPTS, OptShape::Bool),
    #[cfg(target_os = "linux")]
    plain_opt!(
        "router_alert",
        libc::IPPROTO_IP,
        libc::IP_ROUTER_ALERT,
        OptShape::Int
    ),
    #[cfg(target_os = "linux")]
    plain_opt!(
        "transparent",
        libc::IPPROTO_IP,
        libc::IP_TRANSPARENT,
        OptShape::Bool
    ),
    plain_opt!("ttl", libc::IPPROTO_IP, libc::IP_TTL, OptShape::Int),
];

/// `IPPROTO_IPV6` options with a plain value.
///
/// `unicast_hops` and `multicast_hops` are absent: their setter accepts the
/// atom `default` for the route default, which `esock_setopt_hops` decodes and
/// a plain integer codec cannot.
pub(super) const PLAIN_IPV6_OPTIONS: &[PlainOpt] = &[
    #[cfg(target_os = "linux")]
    plain_opt!(
        "authhdr",
        libc::IPPROTO_IPV6,
        libc::IPV6_AUTHHDR,
        OptShape::Bool
    ),
    #[cfg(target_os = "linux")]
    plain_opt!(
        "dstopts",
        libc::IPPROTO_IPV6,
        libc::IPV6_DSTOPTS,
        OptShape::Bool
    ),
    #[cfg(target_os = "linux")]
    plain_opt!(
        "flowinfo",
        libc::IPPROTO_IPV6,
        libc::IPV6_FLOWINFO,
        OptShape::Bool
    ),
    plain_opt!(
        "hoplimit",
        libc::IPPROTO_IPV6,
        libc::IPV6_HOPLIMIT,
        OptShape::Bool
    ),
    #[cfg(target_os = "linux")]
    plain_opt!(
        "hopopts",
        libc::IPPROTO_IPV6,
        libc::IPV6_HOPOPTS,
        OptShape::Bool
    ),
    #[cfg(target_os = "linux")]
    plain_opt!("mtu", libc::IPPROTO_IPV6, libc::IPV6_MTU, OptShape::Int),
    plain_opt!(
        "multicast_if",
        libc::IPPROTO_IPV6,
        libc::IPV6_MULTICAST_IF,
        OptShape::Int
    ),
    plain_opt!(
        "multicast_loop",
        libc::IPPROTO_IPV6,
        libc::IPV6_MULTICAST_LOOP,
        OptShape::Bool
    ),
    #[cfg(target_os = "linux")]
    plain_opt!(
        "recverr",
        libc::IPPROTO_IPV6,
        libc::IPV6_RECVERR,
        OptShape::Bool
    ),
    plain_opt!(
        "recvhoplimit",
        libc::IPPROTO_IPV6,
        libc::IPV6_RECVHOPLIMIT,
        OptShape::Bool
    ),
    plain_opt!(
        "recvpktinfo",
        libc::IPPROTO_IPV6,
        libc::IPV6_RECVPKTINFO,
        OptShape::Bool
    ),
    plain_opt!(
        "recvtclass",
        libc::IPPROTO_IPV6,
        libc::IPV6_RECVTCLASS,
        OptShape::Bool
    ),
    #[cfg(target_os = "linux")]
    plain_opt!(
        "router_alert",
        libc::IPPROTO_IPV6,
        libc::IPV6_ROUTER_ALERT,
        OptShape::Int
    ),
    #[cfg(target_os = "linux")]
    plain_opt!(
        "rthdr",
        libc::IPPROTO_IPV6,
        libc::IPV6_RTHDR,
        OptShape::Bool
    ),
    plain_opt!(
        "tclass",
        libc::IPPROTO_IPV6,
        libc::IPV6_TCLASS,
        OptShape::Int
    ),
    plain_opt!(
        "v6only",
        libc::IPPROTO_IPV6,
        libc::IPV6_V6ONLY,
        OptShape::Bool
    ),
];

/// `IPPROTO_TCP` options with a plain value.
pub(super) const PLAIN_TCP_OPTIONS: &[PlainOpt] = &[
    #[cfg(target_os = "linux")]
    plain_opt!(
        "congestion",
        libc::IPPROTO_TCP,
        libc::TCP_CONGESTION,
        OptShape::Str {
            write_max: TCP_CONGESTION_NAME_MAX + 1,
            read_max: TCP_CONGESTION_NAME_MAX + 1,
            strip_nul: true
        }
    ),
    #[cfg(target_os = "linux")]
    plain_opt!("cork", libc::IPPROTO_TCP, libc::TCP_CORK, OptShape::Bool),
    plain_opt!(
        "keepcnt",
        libc::IPPROTO_TCP,
        libc::TCP_KEEPCNT,
        OptShape::Int
    ),
    #[cfg(target_os = "linux")]
    plain_opt!(
        "keepidle",
        libc::IPPROTO_TCP,
        libc::TCP_KEEPIDLE,
        OptShape::Int
    ),
    plain_opt!(
        "keepintvl",
        libc::IPPROTO_TCP,
        libc::TCP_KEEPINTVL,
        OptShape::Int
    ),
    plain_opt!("maxseg", libc::IPPROTO_TCP, libc::TCP_MAXSEG, OptShape::Int),
    plain_opt!(
        "nodelay",
        libc::IPPROTO_TCP,
        libc::TCP_NODELAY,
        OptShape::Bool
    ),
    #[cfg(target_os = "linux")]
    plain_opt!(
        "user_timeout",
        libc::IPPROTO_TCP,
        libc::TCP_USER_TIMEOUT,
        OptShape::Uint
    ),
];

/// `IPPROTO_UDP` options with a plain value.
pub(super) const PLAIN_UDP_OPTIONS: &[PlainOpt] = &[
    #[cfg(target_os = "linux")]
    plain_opt!("cork", libc::IPPROTO_UDP, libc::UDP_CORK, OptShape::Bool),
];

/// `IPPROTO_SCTP` options with a plain value.
pub(super) const PLAIN_SCTP_OPTIONS: &[PlainOpt] = &[
    plain_opt!(
        "autoclose",
        crate::net::sctp_sys::IPPROTO_SCTP,
        crate::net::sctp_sys::SCTP_AUTOCLOSE,
        OptShape::Int
    ),
    plain_opt!(
        "disable_fragments",
        crate::net::sctp_sys::IPPROTO_SCTP,
        crate::net::sctp_sys::SCTP_DISABLE_FRAGMENTS,
        OptShape::Bool
    ),
    plain_opt!(
        "i_want_mapped_v4_addr",
        crate::net::sctp_sys::IPPROTO_SCTP,
        crate::net::sctp_sys::SCTP_I_WANT_MAPPED_V4_ADDR,
        OptShape::Bool,
        write_only
    ),
    plain_opt!(
        "maxseg",
        crate::net::sctp_sys::IPPROTO_SCTP,
        crate::net::sctp_sys::SCTP_MAXSEG,
        OptShape::Int
    ),
    plain_opt!(
        "nodelay",
        crate::net::sctp_sys::IPPROTO_SCTP,
        crate::net::sctp_sys::SCTP_NODELAY,
        OptShape::Bool
    ),
];

/// Options under `IPPROTO_SCTP` defined in OTP's table without implemented
/// structured NIF getters/setters: published as bare atoms so `prim_socket`
/// reports them unsupported instead of falsely advertising support.
pub(crate) const UNIMPLEMENTED_SCTP_OPTIONS: &[&str] = &[
    "adaptation_layer",
    "associnfo",
    "auth_active_key",
    "auth_chunk",
    "auth_delete_key",
    "auth_key",
    "context",
    "default_send_param",
    "delayed_ack_time",
    "events",
    "explicit_eor",
    "fragment_interleave",
    "get_assoc_stats",
    "get_peer_addr_info",
    "hmac_ident",
    "initmsg",
    "local_auth_chunks",
    "maxburst",
    "partial_delivery",
    "peer_addr_params",
    "peer_auth_chunks",
    "primary_addr",
    "reset_streams",
    "rtoinfo",
    "set_peer_primary_addr",
    "status",
    "use_ext_recvinfo",
];

/// OTP's `ESOCK_OPT_TCP_CONGESTION_NAME_MAX`: 256, because `TCP_CA_NAME_MAX` (16) is in
/// `linux/tcp.h`, which `prim_socket_nif.c` does not include. The kernel reads only the
/// first 15 bytes of a longer name.
#[cfg(target_os = "linux")]
pub(super) const TCP_CONGESTION_NAME_MAX: usize = 256;

/// Every option level the modern host serves, and the plain options at each.
///
/// The order is the one `socket:supports(options)` reports, and the same list
/// drives `supports/2` and `is_supported/2`.
pub(crate) const OPTION_LEVELS: &[(&str, &[PlainOpt])] = &[
    ("socket", PLAIN_SOCKET_OPTIONS),
    ("ip", PLAIN_IP_OPTIONS),
    ("ipv6", PLAIN_IPV6_OPTIONS),
    ("tcp", PLAIN_TCP_OPTIONS),
    ("udp", PLAIN_UDP_OPTIONS),
    ("sctp", PLAIN_SCTP_OPTIONS),
];

/// One structured socket option served by an explicit `setopt`/`getopt` handler,
/// paired with its platform kernel option number in this single authoritative table.
#[derive(Clone, Copy)]
pub(crate) struct StructuredOpt {
    pub(crate) name: &'static str,
    pub(crate) sys_opt: Option<libc::c_int>,
}

macro_rules! structured_opt {
    ($name:literal, $opt:expr, unix) => {
        StructuredOpt {
            name: $name,
            sys_opt: Some($opt),
        }
    };
    ($name:literal, $linux_opt:expr) => {
        StructuredOpt {
            name: $name,
            #[cfg(target_os = "linux")]
            sys_opt: Some($linux_opt),
            #[cfg(not(target_os = "linux"))]
            sys_opt: None,
        }
    };
}

/// Options this host serves with a handler of its own because their value has
/// more structure than a boolean, an integer, or a string.
///
/// Kept beside [`OPTION_LEVELS`] rather than inside it so the capability
/// answer stays derived from the implementation: every name here has a real
/// `setopt`/`getopt` arm, and its kernel option number lives once in this table.
/// `{ip, tos}` decodes OTP's native, legacy-map, and DSCP-atom forms, and its
/// handler carries the same target guard the constant does.
pub(super) const STRUCTURED_SOCKET_OPTIONS: &[StructuredOpt] = &[
    structured_opt!("domain", libc::SO_DOMAIN),
    structured_opt!("linger", libc::SO_LINGER, unix),
    structured_opt!("protocol", libc::SO_PROTOCOL),
    structured_opt!("type", libc::SO_TYPE, unix),
];

#[cfg(not(any(
    target_os = "fuchsia",
    target_os = "redox",
    target_os = "solaris",
    target_os = "illumos",
    target_os = "haiku"
)))]
pub(super) const STRUCTURED_IP_OPTIONS: &[StructuredOpt] = &[
    structured_opt!("add_membership", libc::IP_ADD_MEMBERSHIP, unix),
    structured_opt!("add_source_membership", libc::IP_ADD_SOURCE_MEMBERSHIP),
    structured_opt!("block_source", libc::IP_BLOCK_SOURCE),
    structured_opt!("drop_membership", libc::IP_DROP_MEMBERSHIP, unix),
    structured_opt!("drop_source_membership", libc::IP_DROP_SOURCE_MEMBERSHIP),
    structured_opt!("msfilter", libc::IP_MSFILTER),
    structured_opt!("mtu_discover", libc::IP_MTU_DISCOVER),
    structured_opt!("multicast_if", libc::IP_MULTICAST_IF, unix),
    structured_opt!("pktoptions", libc::IP_PKTOPTIONS),
    structured_opt!("tos", libc::IP_TOS, unix),
    structured_opt!("unblock_source", libc::IP_UNBLOCK_SOURCE),
];

#[cfg(any(
    target_os = "fuchsia",
    target_os = "redox",
    target_os = "solaris",
    target_os = "illumos",
    target_os = "haiku"
))]
const STRUCTURED_IP_OPTIONS: &[StructuredOpt] = &[
    structured_opt!("add_membership", libc::IP_ADD_MEMBERSHIP, unix),
    structured_opt!("add_source_membership", libc::IP_ADD_SOURCE_MEMBERSHIP),
    structured_opt!("block_source", libc::IP_BLOCK_SOURCE),
    structured_opt!("drop_membership", libc::IP_DROP_MEMBERSHIP, unix),
    structured_opt!("drop_source_membership", libc::IP_DROP_SOURCE_MEMBERSHIP),
    structured_opt!("msfilter", libc::IP_MSFILTER),
    structured_opt!("mtu_discover", libc::IP_MTU_DISCOVER),
    structured_opt!("multicast_if", libc::IP_MULTICAST_IF, unix),
    structured_opt!("pktoptions", libc::IP_PKTOPTIONS),
    structured_opt!("unblock_source", libc::IP_UNBLOCK_SOURCE),
];

pub(super) const STRUCTURED_IPV6_OPTIONS: &[StructuredOpt] = &[
    #[cfg(target_vendor = "apple")]
    structured_opt!("add_membership", libc::IPV6_JOIN_GROUP, unix),
    #[cfg(not(target_vendor = "apple"))]
    structured_opt!("add_membership", libc::IPV6_ADD_MEMBERSHIP, unix),
    structured_opt!("addrform", libc::IPV6_ADDRFORM),
    #[cfg(target_vendor = "apple")]
    structured_opt!("drop_membership", libc::IPV6_LEAVE_GROUP, unix),
    #[cfg(not(target_vendor = "apple"))]
    structured_opt!("drop_membership", libc::IPV6_DROP_MEMBERSHIP, unix),
    structured_opt!("mtu_discover", libc::IPV6_MTU_DISCOVER),
    structured_opt!("multicast_hops", libc::IPV6_MULTICAST_HOPS, unix),
    structured_opt!("unicast_hops", libc::IPV6_UNICAST_HOPS, unix),
];

pub(crate) const STRUCTURED_OPTIONS: &[(&str, &[StructuredOpt])] = &[
    ("socket", STRUCTURED_SOCKET_OPTIONS),
    ("ip", STRUCTURED_IP_OPTIONS),
    ("ipv6", STRUCTURED_IPV6_OPTIONS),
];

/// Look up a plain kernel option by its public level and name.
#[cfg(test)]
pub(crate) fn find_plain_option(level: &str, name: &str) -> Option<&'static PlainOpt> {
    OPTION_LEVELS
        .iter()
        .find(|(candidate, _)| *candidate == level)
        .and_then(|(_, options)| {
            options
                .iter()
                .find(|option| option.hosted && option.name == name)
        })
}

/// Look up the host option number for any implemented plain or structured option.
/// Returns `None` for unimplemented options so `prim_socket:nif_supports(options)`
/// never advertises an unimplemented option as supported.
#[cfg(test)]
pub(crate) fn find_option_number(level: &str, name: &str) -> Option<libc::c_int> {
    if let Some(option) = find_plain_option(level, name) {
        return Some(option.sys_opt);
    }
    STRUCTURED_OPTIONS
        .iter()
        .find(|(candidate, _)| *candidate == level)
        .and_then(|(_, options)| options.iter().find(|opt| opt.name == name))
        .and_then(|opt| opt.sys_opt)
}

/// Look up a plain kernel option by its numeric `(sys_level, sys_opt)` pair.
pub(crate) fn find_plain_option_by_numbers(
    sys_level: libc::c_int,
    sys_opt: libc::c_int,
) -> Option<&'static PlainOpt> {
    OPTION_LEVELS
        .iter()
        .flat_map(|(_, options)| options.iter())
        .find(|option| option.hosted && option.sys_level == sys_level && option.sys_opt == sys_opt)
}

/// OTP's `mtu_discover` names and their `IPV6_PMTUDISC_*` values.
pub(crate) const IPV6_MTU_DISCOVER_MODES: &[(&str, i32)] = &[
    #[cfg(target_os = "linux")]
    ("want", libc::IPV6_PMTUDISC_WANT),
    #[cfg(target_os = "linux")]
    ("dont", libc::IPV6_PMTUDISC_DONT),
    #[cfg(target_os = "linux")]
    ("do", libc::IPV6_PMTUDISC_DO),
    #[cfg(target_os = "linux")]
    ("probe", libc::IPV6_PMTUDISC_PROBE),
];

/// OTP's `mtu_discover` names and their `IP_PMTUDISC_*` values.
///
/// OTP: `decode_ip_pmtudisc` / `encode_ip_pmtudisc` in `prim_socket_nif.c`.
/// The IPv4 and IPv6 constants happen to share their numeric values on Linux,
/// but they are distinct option namespaces, so each level names its own.
pub(crate) const IP_MTU_DISCOVER_MODES: &[(&str, i32)] = &[
    #[cfg(target_os = "linux")]
    ("want", libc::IP_PMTUDISC_WANT),
    #[cfg(target_os = "linux")]
    ("dont", libc::IP_PMTUDISC_DONT),
    #[cfg(target_os = "linux")]
    ("do", libc::IP_PMTUDISC_DO),
    #[cfg(target_os = "linux")]
    ("probe", libc::IP_PMTUDISC_PROBE),
];

pub(crate) const IP_TOS_DSCP_CODES: &[(&str, i32)] = &[
    ("cs0", 0),
    ("le", 1),
    ("cs1", 8),
    ("af11", 10),
    ("af12", 12),
    ("af13", 14),
    ("cs2", 16),
    ("af21", 18),
    ("af22", 20),
    ("af23", 22),
    ("cs3", 24),
    ("af31", 26),
    ("af32", 28),
    ("af33", 30),
    ("cs4", 32),
    ("af41", 34),
    ("af42", 36),
    ("af43", 38),
    ("cs5", 40),
    ("voice_admit", 44),
    ("nqb", 45),
    ("ef", 46),
    ("cs6", 48),
    ("cs7", 56),
];

pub(crate) const IP_TOS_LEGACY_CODES: &[(&str, i32)] = &[
    ("default", 0),
    ("mincost", 1),
    ("reliability", 2),
    ("throughput", 4),
    ("lowdelay", 8),
];

// OTP aliases these constants to DSCP CS values, while applying a five-bit
// precedence shift. Preserve that observable mapping rather than normalizing
// the names to three-bit ordinals (prim_socket_nif.c::decode_iptos_tos_value).
pub(crate) const IP_TOS_PRECEDENCE_CODES: &[(&str, i32)] = &[
    ("routine", 0),
    ("priority", 8),
    ("immediate", 16),
    ("flash", 24),
    ("flashoverride", 32),
    ("critical_ecp", 40),
    ("internetcontrol", 48),
    ("netcontrol", 56),
];

pub(crate) fn ip_tos_code(codes: &[(&str, i32)], name: &str) -> Option<i32> {
    codes
        .iter()
        .find_map(|(candidate, value)| (*candidate == name).then_some(*value))
}

pub(crate) fn ip_tos_name(
    codes: &'static [(&'static str, i32)],
    value: i32,
) -> Option<&'static str> {
    codes
        .iter()
        .find_map(|(name, candidate)| (*candidate == value).then_some(*name))
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    /// `esock_setopt_so_bindtodevice` admits `IFNAMSIZ - 1` bytes plus the NUL,
    /// while `esock_getopt_so_bindtodevice` reads into `IFNAMSIZ + 1` bytes.
    #[test]
    fn bind_to_device_reads_one_byte_more_than_it_writes() {
        let row = PLAIN_SOCKET_OPTIONS
            .iter()
            .find(|opt| opt.name == "bindtodevice")
            .expect("bindtodevice row");
        let OptShape::Str {
            write_max,
            read_max,
            strip_nul,
        } = row.shape
        else {
            panic!("bindtodevice is a string option");
        };
        assert_eq!((write_max, read_max), (libc::IFNAMSIZ, libc::IFNAMSIZ + 1));
        assert!(!strip_nul);
    }
}
