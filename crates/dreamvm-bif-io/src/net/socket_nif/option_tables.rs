//! Declarative option tables and option-name lookup.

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
    Uint,
    /// A NUL-padded string of at most `max - 1` bytes, written from a charlist
    /// or a binary and read back as a charlist. `strip_nul` drops a trailing
    /// NUL the kernel reported, which OTP does for `TCP_CONGESTION` and not
    /// for `SO_BINDTODEVICE`.
    Str { max: usize, strip_nul: bool },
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
/// The table is the implementation *and* the capability answer: `supports/1,2`
/// and `is_supported/2` read it, so an option cannot be hosted without being
/// advertised or advertised without being hosted. The per-option `match` arm
/// this replaces let that pair drift.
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
    /// Whether the capability queries name it. `prim_socket.erl` serves
    /// `{socket, peek_off}` and reports it *unsupported* on every host, so
    /// hosting and advertising are separate facts.
    pub(crate) advertised: bool,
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
            advertised: true,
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
            advertised: true,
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
            advertised: true,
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
            advertised: true,
        }
    };
    ($name:literal, $level:expr, $opt:expr, $shape:expr, unadvertised) => {
        PlainOpt {
            name: $name,
            sys_level: $level,
            sys_opt: $opt,
            shape: $shape,
            access: OptAccess::ReadWrite,
            hosted: true,
            advertised: false,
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
    plain_opt!(
        "bindtodevice",
        libc::SOL_SOCKET,
        libc::SO_BINDTODEVICE,
        OptShape::Str {
            max: libc::IFNAMSIZ,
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
    plain_opt!(
        "passcred",
        libc::SOL_SOCKET,
        libc::SO_PASSCRED,
        OptShape::Bool
    ),
    // Served, but reported unsupported: `prim_socket.erl`'s
    // `is_supported_option({socket, peek_off}, _)` answers `false` on every
    // host, because `recv` with the `peek` flag can loop forever while a peek
    // offset is set. The option itself still reads and writes.
    plain_opt!(
        "peek_off",
        libc::SOL_SOCKET,
        libc::SO_PEEK_OFF,
        OptShape::Int,
        unadvertised
    ),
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
    plain_opt!(
        "timestampns",
        libc::SOL_SOCKET,
        libc::SO_TIMESTAMPNS,
        OptShape::Bool
    ),
];

/// `IPPROTO_IP` options with a plain value.
pub(super) const PLAIN_IP_OPTIONS: &[PlainOpt] = &[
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
    plain_opt!("minttl", libc::IPPROTO_IP, libc::IP_MINTTL, OptShape::Int),
    plain_opt!(
        "mtu",
        libc::IPPROTO_IP,
        libc::IP_MTU,
        OptShape::Int,
        read_only
    ),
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
    plain_opt!(
        "recverr",
        libc::IPPROTO_IP,
        libc::IP_RECVERR,
        OptShape::Bool
    ),
    plain_opt!(
        "recvopts",
        libc::IPPROTO_IP,
        libc::IP_RECVOPTS,
        OptShape::Bool
    ),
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
    plain_opt!(
        "retopts",
        libc::IPPROTO_IP,
        libc::IP_RETOPTS,
        OptShape::Bool
    ),
    plain_opt!(
        "router_alert",
        libc::IPPROTO_IP,
        libc::IP_ROUTER_ALERT,
        OptShape::Int
    ),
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
    plain_opt!(
        "authhdr",
        libc::IPPROTO_IPV6,
        libc::IPV6_AUTHHDR,
        OptShape::Bool
    ),
    plain_opt!(
        "dstopts",
        libc::IPPROTO_IPV6,
        libc::IPV6_DSTOPTS,
        OptShape::Bool
    ),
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
    plain_opt!(
        "hopopts",
        libc::IPPROTO_IPV6,
        libc::IPV6_HOPOPTS,
        OptShape::Bool
    ),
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
    plain_opt!(
        "router_alert",
        libc::IPPROTO_IPV6,
        libc::IPV6_ROUTER_ALERT,
        OptShape::Int
    ),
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
    plain_opt!(
        "congestion",
        libc::IPPROTO_TCP,
        libc::TCP_CONGESTION,
        OptShape::Str {
            max: TCP_CONGESTION_NAME_MAX + 1,
            strip_nul: true
        }
    ),
    plain_opt!("cork", libc::IPPROTO_TCP, libc::TCP_CORK, OptShape::Bool),
    plain_opt!(
        "keepcnt",
        libc::IPPROTO_TCP,
        libc::TCP_KEEPCNT,
        OptShape::Int
    ),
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
    plain_opt!(
        "user_timeout",
        libc::IPPROTO_TCP,
        libc::TCP_USER_TIMEOUT,
        OptShape::Uint
    ),
];

/// `IPPROTO_UDP` options with a plain value.
pub(super) const PLAIN_UDP_OPTIONS: &[PlainOpt] = &[plain_opt!(
    "cork",
    libc::IPPROTO_UDP,
    libc::UDP_CORK,
    OptShape::Bool
)];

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

/// Options under `IPPROTO_SCTP` defined in OTP's table without NIF getters/setters (opt=0).
pub(crate) const UNIMPLEMENTED_SCTP_OPTIONS: &[&str] = &[
    "auth_active_key",
    "auth_chunk",
    "auth_delete_key",
    "auth_key",
    "context",
    "delayed_ack_time",
    "explicit_eor",
    "fragment_interleave",
    "hmac_ident",
    "local_auth_chunks",
    "maxburst",
    "partial_delivery",
    "peer_auth_chunks",
    "reset_streams",
    "use_ext_recvinfo",
];

/// `TCP_CA_NAME_MAX`, which `libc` does not export.
///
/// OTP: `ESOCK_OPT_TCP_CONGESTION_NAME_MAX`, defined as `TCP_CA_NAME_MAX`
/// where the header provides it. Linux fixes it at 16 in
/// `include/uapi/linux/tcp.h`.
pub(super) const TCP_CONGESTION_NAME_MAX: usize = 16;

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

/// Options this host serves with a handler of its own because their value has
/// more structure than a boolean, an integer, or a string.
///
/// Kept beside [`OPTION_LEVELS`] rather than inside it so the capability
/// answer stays derived from the implementation: every name here has a real
/// `setopt`/`getopt` arm, and every name in the table has a kernel option.
/// `{ip, tos}` decodes OTP's native, legacy-map, and DSCP-atom forms, and its
/// handler carries the same target guard the constant does.
#[cfg(not(any(
    target_os = "fuchsia",
    target_os = "redox",
    target_os = "solaris",
    target_os = "illumos",
    target_os = "haiku"
)))]
pub(super) const STRUCTURED_IP_OPTIONS: &[&str] = &[
    "add_membership",
    "add_source_membership",
    "block_source",
    "drop_membership",
    "drop_source_membership",
    "msfilter",
    "mtu_discover",
    "multicast_if",
    "pktoptions",
    "tos",
    "unblock_source",
];

#[cfg(any(
    target_os = "fuchsia",
    target_os = "redox",
    target_os = "solaris",
    target_os = "illumos",
    target_os = "haiku"
))]
const STRUCTURED_IP_OPTIONS: &[&str] = &[
    "add_membership",
    "add_source_membership",
    "block_source",
    "drop_membership",
    "drop_source_membership",
    "msfilter",
    "mtu_discover",
    "multicast_if",
    "pktoptions",
    "unblock_source",
];

pub(super) const STRUCTURED_SCTP_OPTIONS: &[&str] = &[
    "adaptation_layer",
    "associnfo",
    "default_send_param",
    "events",
    "get_assoc_stats",
    "get_peer_addr_info",
    "initmsg",
    "peer_addr_params",
    "primary_addr",
    "rtoinfo",
    "set_peer_primary_addr",
    "status",
];

pub(crate) const STRUCTURED_OPTIONS: &[(&str, &[&str])] = &[
    ("socket", &["domain", "linger", "protocol", "type"]),
    ("ip", STRUCTURED_IP_OPTIONS),
    (
        "ipv6",
        &[
            "add_membership",
            "addrform",
            "drop_membership",
            "mtu_discover",
            "multicast_hops",
            "unicast_hops",
        ],
    ),
    ("sctp", STRUCTURED_SCTP_OPTIONS),
];

/// Look up a plain kernel option by its public level and name.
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

/// Every option name this host serves at `level`, in `socket:supports/2` order.
pub(crate) fn supported_option_names(level: &str) -> Vec<&'static str> {
    let mut names: Vec<&'static str> = OPTION_LEVELS
        .iter()
        .find(|(candidate, _)| *candidate == level)
        .map(|(_, options)| {
            options
                .iter()
                .filter(|option| option.hosted && option.advertised)
                .map(|option| option.name)
                .collect()
        })
        .unwrap_or_default();
    if let Some((_, structured)) = STRUCTURED_OPTIONS
        .iter()
        .find(|(candidate, _)| *candidate == level)
    {
        names.extend_from_slice(structured);
    }
    if level == "sctp" {
        names.retain(|name| *name != "peer_addr_params");
    }
    names.sort_unstable();
    names
}

/// OTP's `mtu_discover` names and their `IPV6_PMTUDISC_*` values.
pub(crate) const IPV6_MTU_DISCOVER_MODES: &[(&str, i32)] = &[
    ("want", libc::IPV6_PMTUDISC_WANT),
    ("dont", libc::IPV6_PMTUDISC_DONT),
    ("do", libc::IPV6_PMTUDISC_DO),
    ("probe", libc::IPV6_PMTUDISC_PROBE),
];

/// OTP's `mtu_discover` names and their `IP_PMTUDISC_*` values.
///
/// OTP: `decode_ip_pmtudisc` / `encode_ip_pmtudisc` in `prim_socket_nif.c`.
/// The IPv4 and IPv6 constants happen to share their numeric values on Linux,
/// but they are distinct option namespaces, so each level names its own.
pub(crate) const IP_MTU_DISCOVER_MODES: &[(&str, i32)] = &[
    ("want", libc::IP_PMTUDISC_WANT),
    ("dont", libc::IP_PMTUDISC_DONT),
    ("do", libc::IP_PMTUDISC_DO),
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
