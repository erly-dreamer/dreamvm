//! BIF registry and runtime dispatch table for `dreamvm-bif-inet`.
//!
//! [`BIF_REGISTRY`] is the authoritative list of classic inet operations,
//! modern `prim_socket` and `prim_net` operations, and address helpers hosted
//! by this crate. [`BifTable`] indexes those entries by MFA at VM startup.
//!
//! Pattern mirrors `dreamvm-bif-crypto::dispatch` exactly so the interpreter
//! can hold all registries without a shared trait dependency.

use std::collections::HashMap;

use dreamvm_error::Exception;
use dreamvm_term::{BifRef, BifResolver, Term};
use erly_symbols::Atom;

use crate::address::{
    bif_ntoa_1_shim, bif_parse_address_1_shim, bif_parse_ipv4_address_1_shim,
    bif_parse_ipv4strict_address_1_shim, bif_parse_ipv6_address_1_shim,
    bif_parse_ipv6strict_address_1_shim, bif_parse_strict_address_1_shim,
};
use crate::getifaddrs::bif_getifaddrs_0_shim;
use crate::net_nif::{
    bif_pn_getaddrinfo_2_shim, bif_pn_gethostname_0_shim, bif_pn_getifaddrs_1_shim,
    bif_pn_getservbyname_2_shim, bif_pn_getservbyport_2_shim, bif_pn_if_index2name_1_shim,
    bif_pn_if_name2index_1_shim, bif_pn_if_names_0_shim,
};
use crate::resolve::{
    bif_getaddr_2_shim, bif_getaddr_tm_3_shim, bif_getaddrs_2_shim, bif_getaddrs_tm_3_shim,
    bif_gethostbyaddr_1_shim, bif_gethostbyaddr_2_shim, bif_gethostbyaddr_tm_2_shim,
    bif_gethostname_0_shim, bif_gethostname_1_shim,
};
use crate::sctp::{
    bif_sctp_abort_2_shim, bif_sctp_close_1_shim, bif_sctp_connect_3_shim, bif_sctp_connect_4_shim,
    bif_sctp_connect_5_shim, bif_sctp_connect_init_3_shim, bif_sctp_connect_init_4_shim,
    bif_sctp_connect_init_5_shim, bif_sctp_connectx_init_3_shim, bif_sctp_connectx_init_4_shim,
    bif_sctp_connectx_init_5_shim, bif_sctp_controlling_process_2_shim, bif_sctp_eof_2_shim,
    bif_sctp_error_string_1_shim, bif_sctp_listen_2_shim, bif_sctp_open_0_shim,
    bif_sctp_open_1_shim, bif_sctp_open_2_shim, bif_sctp_peeloff_2_shim, bif_sctp_recv_1_shim,
    bif_sctp_recv_2_shim, bif_sctp_send_3_shim, bif_sctp_send_4_shim,
};
use crate::socket_nif::{
    bif_ps_accept_2_shim, bif_ps_bind_2_shim, bif_ps_cancel_3_shim, bif_ps_close_1_shim,
    bif_ps_connect_1_shim, bif_ps_connect_3_shim, bif_ps_finalize_close_1_shim,
    bif_ps_getopt_2_shim, bif_ps_info_0_shim, bif_ps_info_1_shim, bif_ps_ioctl_2_shim,
    bif_ps_ioctl_3_shim, bif_ps_ioctl_4_shim, bif_ps_is_supported_1_shim,
    bif_ps_is_supported_2_shim, bif_ps_listen_2_shim, bif_ps_open_2_shim, bif_ps_open_4_shim,
    bif_ps_peername_1_shim, bif_ps_recv_4_shim, bif_ps_recvfrom_4_shim, bif_ps_recvmmsg_6_shim,
    bif_ps_recvmsg_5_shim, bif_ps_send_4_shim, bif_ps_sendfile_5_shim, bif_ps_sendmmsg_4_shim,
    bif_ps_sendmsg_4_shim, bif_ps_sendmsg_5_shim, bif_ps_sendto_4_shim, bif_ps_sendto_5_shim,
    bif_ps_sendv_3_shim, bif_ps_setopt_3_shim, bif_ps_shutdown_2_shim, bif_ps_sockname_1_shim,
    bif_ps_supports_0_shim, bif_ps_supports_1_shim, bif_ps_supports_2_shim,
};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use crate::tcp::bif_controlling_process_2_shim;
use crate::tcp::{
    bif_accept_1_shim, bif_accept_2_shim, bif_close_1_shim, bif_connect_3_shim, bif_connect_4_shim,
    bif_getopts_2_shim, bif_getstat_1_shim, bif_getstat_2_shim, bif_inet_cancel_monitor_1_shim,
    bif_inet_close_1_shim, bif_inet_db_register_socket_2_shim, bif_inet_info_1_shim,
    bif_inet_monitor_1_shim, bif_listen_2_shim, bif_peername_1_shim, bif_peernames_1_shim,
    bif_port_1_shim, bif_prim_inet_async_accept_2_shim, bif_recv_2_shim, bif_recv_3_shim,
    bif_send_2_shim, bif_setopts_2_shim, bif_shutdown_2_shim, bif_sockname_1_shim,
    bif_socknames_1_shim,
};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use crate::udp::bif_udp_controlling_process_2_shim;
use crate::udp::{
    bif_gethostbyname_1_shim, bif_gethostbyname_2_shim, bif_gethostbyname_3_shim,
    bif_gethostbyname_tm_3_shim, bif_inet_udp_close_1_shim, bif_inet_udp_open_1_shim,
    bif_inet_udp_open_2_shim, bif_ip_1_shim, bif_udp_close_1_shim, bif_udp_connect_3_shim,
    bif_udp_open_1_shim, bif_udp_open_2_shim, bif_udp_recv_2_shim, bif_udp_recv_3_shim,
    bif_udp_send_2_shim, bif_udp_send_3_shim, bif_udp_send_4_shim, bif_udp_send_5_shim,
};

// ---------------------------------------------------------------------------
// BifFn
// ---------------------------------------------------------------------------

/// The native BIF function-pointer type shared by DREAM's BIF crates.
pub use dreamvm_error::BifFn;

// ---------------------------------------------------------------------------
// prim_inet:open/{3,4} compatibility stubs
// ---------------------------------------------------------------------------
//
// `prim_inet.beam` bridges Erlang to the legacy inet port driver. DREAM does
// not implement that driver protocol; the high-level classic APIs are native
// operations elsewhere in this crate.
//
// The cross-module call sites that need shadowing are `open/3` /
// `open/4` (called from `inet:open_opts/8`, `inet_udp:open/2`, etc.).
// `open/6` is a *local* call within prim_inet.beam and does not go
// through the BIF dispatch table, so a stub there would not fire.
//
// Returning `{error, eafnosupport}` preserves the boot probe's error shape,
// but it is not full OTP compatibility: standard OTP can create a driver
// socket through these functions. The scope doc records that gap.
//
// OTP source: `erts/preloaded/src/prim_inet.erl` `open/{3,4,6}`.

fn eafnosupport_error() -> Term {
    use crate::atoms::{atom_eafnosupport, atom_error};
    Term::tuple(vec![
        Term::atom(atom_error()),
        Term::atom(atom_eafnosupport()),
    ])
}

/// `prim_inet:open/3` compatibility stub; returns `{error, eafnosupport}`.
///
/// See module-level comment for rationale. OTP source:
/// `erts/preloaded/src/prim_inet.erl` `open/3`.
#[dreamvm_bif_macro::bif(module = "prim_inet", name = "open", arity = 3, cost = 5)]
pub fn bif_prim_inet_open_3(_a: Term, _b: Term, _c: Term) -> Result<Term, Exception> {
    Ok(eafnosupport_error())
}

/// `prim_inet:open/4` compatibility stub; returns `{error, eafnosupport}`.
///
/// See module-level comment for rationale. OTP source:
/// `erts/preloaded/src/prim_inet.erl` `open/4`.
#[dreamvm_bif_macro::bif(module = "prim_inet", name = "open", arity = 4, cost = 5)]
pub fn bif_prim_inet_open_4(_a: Term, _b: Term, _c: Term, _d: Term) -> Result<Term, Exception> {
    Ok(eafnosupport_error())
}

// ---------------------------------------------------------------------------
// BifEntry
// ---------------------------------------------------------------------------

/// A single BIF registration entry (mirrors `dreamvm-bif-erlang::BifEntry`).
pub struct BifEntry {
    /// The Erlang module (`"gen_tcp"` or `"inet"`).
    pub module: &'static str,
    /// The function name.
    pub function: &'static str,
    /// The function arity.
    pub arity: u32,
    /// Reduction cost charged to the calling process.
    pub cost: u32,
    /// The BIF body function pointer (via macro-generated shim).
    pub func: BifFn,
}

// ---------------------------------------------------------------------------
// BIF_REGISTRY
// ---------------------------------------------------------------------------

/// Native inet BIF registrations.
///
/// This array, rather than a prose inventory, is the source of truth. It
/// includes classic TCP and UDP, `inet` helpers, the supported modern
/// `prim_socket` and `prim_net` surfaces, and the explicit `prim_inet:open`
/// compatibility stubs. See the crate scope document for behavioral gaps.
pub static BIF_REGISTRY: &[BifEntry] = &[
    BifEntry {
        module: "gen_tcp",
        function: "listen",
        arity: 2,
        cost: 20,
        func: bif_listen_2_shim,
    },
    BifEntry {
        module: "gen_tcp",
        function: "accept",
        arity: 1,
        cost: 50,
        func: bif_accept_1_shim,
    },
    BifEntry {
        module: "gen_tcp",
        function: "accept",
        arity: 2,
        cost: 50,
        func: bif_accept_2_shim,
    },
    BifEntry {
        module: "gen_tcp",
        function: "connect",
        arity: 3,
        cost: 30,
        func: bif_connect_3_shim,
    },
    BifEntry {
        module: "gen_tcp",
        function: "connect",
        arity: 4,
        cost: 30,
        func: bif_connect_4_shim,
    },
    BifEntry {
        module: "gen_tcp",
        function: "send",
        arity: 2,
        cost: 15,
        func: bif_send_2_shim,
    },
    BifEntry {
        module: "gen_tcp",
        function: "recv",
        arity: 2,
        cost: 20,
        func: bif_recv_2_shim,
    },
    BifEntry {
        module: "gen_tcp",
        function: "recv",
        arity: 3,
        cost: 20,
        func: bif_recv_3_shim,
    },
    BifEntry {
        module: "gen_tcp",
        function: "close",
        arity: 1,
        cost: 5,
        func: bif_close_1_shim,
    },
    BifEntry {
        module: "gen_tcp",
        function: "shutdown",
        arity: 2,
        cost: 5,
        func: bif_shutdown_2_shim,
    },
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    BifEntry {
        module: "gen_tcp",
        function: "controlling_process",
        arity: 2,
        cost: 5,
        func: bif_controlling_process_2_shim,
    },
    BifEntry {
        module: "inet",
        function: "setopts",
        arity: 2,
        cost: 5,
        func: bif_setopts_2_shim,
    },
    BifEntry {
        module: "inet",
        function: "getopts",
        arity: 2,
        cost: 5,
        func: bif_getopts_2_shim,
    },
    BifEntry {
        module: "inet",
        function: "getstat",
        arity: 1,
        cost: 3,
        func: bif_getstat_1_shim,
    },
    BifEntry {
        module: "inet",
        function: "getstat",
        arity: 2,
        cost: 3,
        func: bif_getstat_2_shim,
    },
    BifEntry {
        module: "inet",
        function: "peername",
        arity: 1,
        cost: 3,
        func: bif_peername_1_shim,
    },
    BifEntry {
        module: "inet",
        function: "sockname",
        arity: 1,
        cost: 3,
        func: bif_sockname_1_shim,
    },
    BifEntry {
        module: "inet",
        function: "peernames",
        arity: 1,
        cost: 3,
        func: bif_peernames_1_shim,
    },
    BifEntry {
        module: "inet",
        function: "socknames",
        arity: 1,
        cost: 3,
        func: bif_socknames_1_shim,
    },
    BifEntry {
        module: "inet",
        function: "port",
        arity: 1,
        cost: 2,
        func: bif_port_1_shim,
    },
    BifEntry {
        module: "inet",
        function: "close",
        arity: 1,
        cost: 5,
        func: bif_inet_close_1_shim,
    },
    // `inet:monitor/1` / `inet:cancel_monitor/1` -- shadowed because a DREAM
    // socket is a `Resource`, not a port, so OTP's Erlang `inet.erl` (which
    // branches on `is_port(Socket)`) would `badarg`. The SNMP agent's UDP
    // transport (`snmpa_net_if`) calls `inet:monitor/1` at boot; without these
    // the agent net_if process crashes at init. See the bodies in `tcp.rs`.
    BifEntry {
        module: "inet",
        function: "monitor",
        arity: 1,
        cost: 2,
        func: bif_inet_monitor_1_shim,
    },
    BifEntry {
        module: "inet",
        function: "cancel_monitor",
        arity: 1,
        cost: 2,
        func: bif_inet_cancel_monitor_1_shim,
    },
    // `inet:info/1` -- shadowed for the same reason as `inet:monitor/1`: OTP's
    // Erlang `inet.erl` `function_clause`s on a DREAM socket Resource. The SNMP
    // agent's net_if logs `inet:info(Socket)` at boot. Returns the stable OTP
    // metadata that has a truthful resource-backed equivalent. See `tcp.rs`.
    BifEntry {
        module: "inet",
        function: "info",
        arity: 1,
        cost: 3,
        func: bif_inet_info_1_shim,
    },
    // `inet:getifaddrs/0` -- shadowed because DREAM sockets are Resources, so
    // the default `inet` backend's `prim_inet:getifaddrs(Socket)` (guards
    // `is_port(Socket)`, prim_inet.erl:1108) `function_clause`s. Native walk
    // over `getifaddrs(3)`; same `{ok, [{Ifname, Ifopts}]}` shape. `peer:
    // maybe_listen/1` calls `inet:getifaddrs()` on the default-dist path. See
    // the body in `getifaddrs.rs`.
    BifEntry {
        module: "inet",
        function: "getifaddrs",
        arity: 0,
        cost: 30,
        func: bif_getifaddrs_0_shim,
    },
    // Both arities are cross-module entry points and can be intercepted;
    // `open/6` is a local call inside prim_inet.beam. These explicit stubs
    // preserve the boot probe's error shape while the legacy driver surface
    // remains unsupported.
    BifEntry {
        module: "prim_inet",
        function: "open",
        arity: 3,
        cost: 5,
        func: bif_prim_inet_open_3_shim,
    },
    BifEntry {
        module: "prim_inet",
        function: "open",
        arity: 4,
        cost: 5,
        func: bif_prim_inet_open_4_shim,
    },
    // `prim_inet:async_accept/2` is the async counterpart of the C driver's
    // `INET_REQ_ACCEPT` ioctl.  It returns `{ok, Ref}` immediately and later
    // delivers `{inet_async, ListenSocket, Ref, {ok, Socket}}` to the caller's
    // mailbox when a connection arrives (or `{error, ...}` on timeout/failure).
    //
    // peer.erl call site:
    //   `_ = prim_inet:async_accept(ListenSocket, ?ACCEPT_TIMEOUT)` (60 000 ms)
    // followed by `handle_info({inet_async, LSock, _Ref, {ok, CliSocket}}, ...)`.
    //
    // OTP source: `erts/preloaded/src/prim_inet.erl` `async_accept/2`;
    // `erts/emulator/drivers/common/inet_drv.c` `tcp_inet_async_accept`.
    BifEntry {
        module: "prim_inet",
        function: "async_accept",
        arity: 2,
        cost: 10,
        func: bif_prim_inet_async_accept_2_shim,
    },
    // `inet_db:register_socket/2` -- shadowed because a DREAM socket is a
    // `Resource`, not a port, so OTP's lone `is_port(Socket)`-guarded clause
    // (`inet_db.erl:849`) `function_clause`s. `peer.erl`'s socket-alternative
    // accept path (`peer:start_link(#{connection => Port})`) calls
    // `true = inet_db:register_socket(CliSocket, inet_tcp)` on the
    // `prim_inet:async_accept/2`-delivered `CliSocket` right after accept; that
    // crash is what makes the `{Port, _}` peer mode fail on DREAM where OTP
    // returns `{ok, Pid, Node}`. Returns `true` for a DREAM socket resource.
    // See the body in `tcp.rs`.
    BifEntry {
        module: "inet_db",
        function: "register_socket",
        arity: 2,
        cost: 2,
        func: bif_inet_db_register_socket_2_shim,
    },
    // UDP, resolver, and multicast surface.
    BifEntry {
        module: "gen_udp",
        function: "open",
        arity: 1,
        cost: 15,
        func: bif_udp_open_1_shim,
    },
    BifEntry {
        module: "gen_udp",
        function: "open",
        arity: 2,
        cost: 15,
        func: bif_udp_open_2_shim,
    },
    BifEntry {
        module: "gen_udp",
        function: "close",
        arity: 1,
        cost: 5,
        func: bif_udp_close_1_shim,
    },
    // inet_udp:open/close -- boot-probe intercept for inet_config:set_hostname/0
    // (the only non-gen_udp caller; see udp.rs). Routes to the native UDP path
    // so the boot UDP probe succeeds and the resolver domain default is OTP-
    // correct (`[]` on a dotless hostname, not `"nodomain"`).
    BifEntry {
        module: "inet_udp",
        function: "open",
        arity: 1,
        cost: 15,
        func: bif_inet_udp_open_1_shim,
    },
    BifEntry {
        module: "inet_udp",
        function: "open",
        arity: 2,
        cost: 15,
        func: bif_inet_udp_open_2_shim,
    },
    BifEntry {
        module: "inet_udp",
        function: "close",
        arity: 1,
        cost: 5,
        func: bif_inet_udp_close_1_shim,
    },
    BifEntry {
        module: "gen_udp",
        function: "send",
        arity: 3,
        cost: 15,
        func: bif_udp_send_3_shim,
    },
    BifEntry {
        module: "gen_udp",
        function: "send",
        arity: 4,
        cost: 15,
        func: bif_udp_send_4_shim,
    },
    BifEntry {
        module: "gen_udp",
        function: "send",
        arity: 2,
        cost: 15,
        func: bif_udp_send_2_shim,
    },
    BifEntry {
        module: "gen_udp",
        function: "send",
        arity: 5,
        cost: 15,
        func: bif_udp_send_5_shim,
    },
    BifEntry {
        module: "gen_udp",
        function: "connect",
        arity: 3,
        cost: 15,
        func: bif_udp_connect_3_shim,
    },
    BifEntry {
        module: "gen_udp",
        function: "recv",
        arity: 2,
        cost: 20,
        func: bif_udp_recv_2_shim,
    },
    BifEntry {
        module: "gen_udp",
        function: "recv",
        arity: 3,
        cost: 20,
        func: bif_udp_recv_3_shim,
    },
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    BifEntry {
        module: "gen_udp",
        function: "controlling_process",
        arity: 2,
        cost: 5,
        func: bif_udp_controlling_process_2_shim,
    },
    // Classic hostname resolution via OS getaddrinfo.
    BifEntry {
        module: "inet",
        function: "gethostbyname",
        arity: 1,
        cost: 30,
        func: bif_gethostbyname_1_shim,
    },
    // `inet:ip/1`: a valid IPv4 4-tuple short-circuits, every other shape
    // (string / atom / IPv6 tuple) routes through `gethostbyname/1`. OTP's
    // `ip(Name)` reaches `gethostbyname/1` via a LOCAL call, which bypasses BIF
    // dispatch, so the real `ip/1` bytecode crashed
    // `{could_not_start_server,inet_gethost_native}` on every name. Intercept
    // the public function whole. See `udp.rs`.
    BifEntry {
        module: "inet",
        function: "ip",
        arity: 1,
        cost: 30,
        func: bif_ip_1_shim,
    },
    BifEntry {
        module: "inet",
        function: "gethostbyname",
        arity: 2,
        cost: 30,
        func: bif_gethostbyname_2_shim,
    },
    // The exported arity-3 form (`inet:gethostbyname/3`). `net_adm:names/0` ->
    // `erl_epmd:getepmdbyname/2` (`erl_epmd.erl:152`) reaches this via a
    // cross-module `call_ext`; its *local* call to `gethostbyname_tm/3` does NOT
    // hit the BIF intercept, so the `_tm/3` registration alone left `names/0`
    // crashing `{could_not_start_server,inet_gethost_native}`. See `udp.rs`.
    BifEntry {
        module: "inet",
        function: "gethostbyname",
        arity: 3,
        cost: 30,
        func: bif_gethostbyname_3_shim,
    },
    // Pure IP-address parsers (no socket or I/O). uri_string's host
    // classification (validate_ipv4_address / validate_ipv6_address) calls the
    // strict variants; without them recompose/normalize/parse-with-host raised
    // undef. OTP: lib/kernel/src/inet_parse.erl.
    BifEntry {
        module: "inet",
        function: "parse_ipv4_address",
        arity: 1,
        cost: 3,
        func: bif_parse_ipv4_address_1_shim,
    },
    BifEntry {
        module: "inet",
        function: "parse_ipv4strict_address",
        arity: 1,
        cost: 3,
        func: bif_parse_ipv4strict_address_1_shim,
    },
    BifEntry {
        module: "inet",
        function: "parse_ipv6_address",
        arity: 1,
        cost: 3,
        func: bif_parse_ipv6_address_1_shim,
    },
    BifEntry {
        module: "inet",
        function: "parse_ipv6strict_address",
        arity: 1,
        cost: 3,
        func: bif_parse_ipv6strict_address_1_shim,
    },
    BifEntry {
        module: "inet",
        function: "parse_address",
        arity: 1,
        cost: 4,
        func: bif_parse_address_1_shim,
    },
    BifEntry {
        module: "inet",
        function: "parse_strict_address",
        arity: 1,
        cost: 4,
        func: bif_parse_strict_address_1_shim,
    },
    BifEntry {
        module: "inet",
        function: "ntoa",
        arity: 1,
        cost: 3,
        func: bif_ntoa_1_shim,
    },
    // Name and address resolution -- the surface OTP routes through the
    // `inet_gethost_native` port program (forward/reverse) or `prim_inet`
    // (gethostname), neither of which DREAM runs. Without these, the string /
    // hostname / reverse paths crash with
    // `{could_not_start_server,inet_gethost_native}` and `gethostname/0`
    // returns the `"nohost.nodomain"` fallback. See `resolve.rs`.
    BifEntry {
        module: "inet",
        function: "getaddr",
        arity: 2,
        cost: 30,
        func: bif_getaddr_2_shim,
    },
    BifEntry {
        module: "inet",
        function: "getaddrs",
        arity: 2,
        cost: 30,
        func: bif_getaddrs_2_shim,
    },
    BifEntry {
        module: "inet",
        function: "gethostbyaddr",
        arity: 1,
        cost: 30,
        func: bif_gethostbyaddr_1_shim,
    },
    BifEntry {
        module: "inet",
        function: "gethostbyaddr",
        arity: 2,
        cost: 30,
        func: bif_gethostbyaddr_2_shim,
    },
    BifEntry {
        module: "inet",
        function: "gethostname",
        arity: 0,
        cost: 3,
        func: bif_gethostname_0_shim,
    },
    // The socket-arg form. `inet_config:set_hostname/0` (`inet_config.erl:226`)
    // calls it at boot; without the intercept it raises `function_clause` on a
    // DREAM UDP resource and the boot path sets the resolver domain to
    // `"nodomain"`, which made `net_adm:localhost/0` append a spurious
    // `.nodomain`. Returns the full (un-shortened) OS hostname. See `resolve.rs`.
    BifEntry {
        module: "inet",
        function: "gethostname",
        arity: 1,
        cost: 3,
        func: bif_gethostname_1_shim,
    },
    // The timer-bearing `_tm` internal entry points. These are the resolver
    // functions `gen_tcp:connect1/4` / `inet_tcp:getaddr{,s}/2` /
    // `ssh:connect` reach when resolving a host (even a literal IP string),
    // and they bottom out in `inet_gethost_native` -- which DREAM does not
    // ship, so the bytecode path crashes `{could_not_start_server,
    // inet_gethost_native}` for *every* argument once `lookup` is `[native]`
    // (the OTP default). Routing them through the same pure-Rust resolution as
    // the non-`_tm` BIFs above closes that crash. See `resolve.rs` / `udp.rs`.
    BifEntry {
        module: "inet",
        function: "getaddr_tm",
        arity: 3,
        cost: 30,
        func: bif_getaddr_tm_3_shim,
    },
    BifEntry {
        module: "inet",
        function: "getaddrs_tm",
        arity: 3,
        cost: 30,
        func: bif_getaddrs_tm_3_shim,
    },
    BifEntry {
        module: "inet",
        function: "gethostbyname_tm",
        arity: 3,
        cost: 30,
        func: bif_gethostbyname_tm_3_shim,
    },
    BifEntry {
        module: "inet",
        function: "gethostbyaddr_tm",
        arity: 2,
        cost: 30,
        func: bif_gethostbyaddr_tm_2_shim,
    },
    // ---- Native `prim_socket` host (modern `socket` / `net` API, ADR 0025) ----
    //
    // `socket.erl` calls these `prim_socket` public functions CROSS-MODULE
    // (`call_ext`), which is what the merged BIF table dispatches; the public
    // functions locally call `nif_*` (a local call bypasses BIF dispatch). So
    // intercepting the public API is both what fires and what lets us skip
    // `prim_socket.erl`'s `persistent_term` encode tables. Wait-bearing ops
    // (accept/connect/send/recv/sendto/recvfrom) trap. See `socket_nif.rs`.
    BifEntry {
        module: "prim_socket",
        function: "open",
        arity: 2,
        cost: 30,
        func: bif_ps_open_2_shim,
    },
    BifEntry {
        module: "prim_socket",
        function: "open",
        arity: 4,
        cost: 30,
        func: bif_ps_open_4_shim,
    },
    BifEntry {
        module: "prim_socket",
        function: "bind",
        arity: 2,
        cost: 15,
        func: bif_ps_bind_2_shim,
    },
    BifEntry {
        module: "prim_socket",
        function: "listen",
        arity: 2,
        cost: 15,
        func: bif_ps_listen_2_shim,
    },
    BifEntry {
        module: "prim_socket",
        function: "accept",
        arity: 2,
        cost: 50,
        func: bif_ps_accept_2_shim,
    },
    BifEntry {
        module: "prim_socket",
        function: "connect",
        arity: 3,
        cost: 30,
        func: bif_ps_connect_3_shim,
    },
    BifEntry {
        module: "prim_socket",
        function: "connect",
        arity: 1,
        cost: 10,
        func: bif_ps_connect_1_shim,
    },
    BifEntry {
        module: "prim_socket",
        function: "send",
        arity: 4,
        cost: 15,
        func: bif_ps_send_4_shim,
    },
    BifEntry {
        module: "prim_socket",
        function: "sendfile",
        arity: 5,
        cost: 30,
        func: bif_ps_sendfile_5_shim,
    },
    BifEntry {
        module: "prim_socket",
        function: "recv",
        arity: 4,
        cost: 20,
        func: bif_ps_recv_4_shim,
    },
    BifEntry {
        module: "prim_socket",
        function: "sendto",
        arity: 4,
        cost: 15,
        func: bif_ps_sendto_4_shim,
    },
    BifEntry {
        module: "prim_socket",
        function: "sendto",
        arity: 5,
        cost: 15,
        func: bif_ps_sendto_5_shim,
    },
    BifEntry {
        module: "prim_socket",
        function: "sendv",
        arity: 3,
        cost: 15,
        func: bif_ps_sendv_3_shim,
    },
    BifEntry {
        module: "prim_socket",
        function: "sendmmsg",
        arity: 4,
        cost: 25,
        func: bif_ps_sendmmsg_4_shim,
    },
    BifEntry {
        module: "prim_socket",
        function: "sendmsg",
        arity: 4,
        cost: 15,
        func: bif_ps_sendmsg_4_shim,
    },
    BifEntry {
        module: "prim_socket",
        function: "sendmsg",
        arity: 5,
        cost: 15,
        func: bif_ps_sendmsg_5_shim,
    },
    BifEntry {
        module: "prim_socket",
        function: "recvfrom",
        arity: 4,
        cost: 20,
        func: bif_ps_recvfrom_4_shim,
    },
    BifEntry {
        module: "prim_socket",
        function: "recvmsg",
        arity: 5,
        cost: 20,
        func: bif_ps_recvmsg_5_shim,
    },
    BifEntry {
        module: "prim_socket",
        function: "recvmmsg",
        arity: 6,
        cost: 25,
        func: bif_ps_recvmmsg_6_shim,
    },
    BifEntry {
        module: "prim_socket",
        function: "close",
        arity: 1,
        cost: 5,
        func: bif_ps_close_1_shim,
    },
    BifEntry {
        module: "prim_socket",
        function: "finalize_close",
        arity: 1,
        cost: 2,
        func: bif_ps_finalize_close_1_shim,
    },
    BifEntry {
        module: "prim_socket",
        function: "shutdown",
        arity: 2,
        cost: 5,
        func: bif_ps_shutdown_2_shim,
    },
    BifEntry {
        module: "prim_socket",
        function: "setopt",
        arity: 3,
        cost: 5,
        func: bif_ps_setopt_3_shim,
    },
    BifEntry {
        module: "prim_socket",
        function: "getopt",
        arity: 2,
        cost: 5,
        func: bif_ps_getopt_2_shim,
    },
    BifEntry {
        module: "prim_socket",
        function: "sockname",
        arity: 1,
        cost: 3,
        func: bif_ps_sockname_1_shim,
    },
    BifEntry {
        module: "prim_socket",
        function: "peername",
        arity: 1,
        cost: 3,
        func: bif_ps_peername_1_shim,
    },
    BifEntry {
        module: "prim_socket",
        function: "info",
        arity: 0,
        cost: 5,
        func: bif_ps_info_0_shim,
    },
    BifEntry {
        module: "prim_socket",
        function: "info",
        arity: 1,
        cost: 5,
        func: bif_ps_info_1_shim,
    },
    BifEntry {
        module: "prim_socket",
        function: "supports",
        arity: 0,
        cost: 3,
        func: bif_ps_supports_0_shim,
    },
    BifEntry {
        module: "prim_socket",
        function: "supports",
        arity: 1,
        cost: 3,
        func: bif_ps_supports_1_shim,
    },
    BifEntry {
        module: "prim_socket",
        function: "supports",
        arity: 2,
        cost: 3,
        func: bif_ps_supports_2_shim,
    },
    BifEntry {
        module: "prim_socket",
        function: "is_supported",
        arity: 1,
        cost: 2,
        func: bif_ps_is_supported_1_shim,
    },
    BifEntry {
        module: "prim_socket",
        function: "is_supported",
        arity: 2,
        cost: 2,
        func: bif_ps_is_supported_2_shim,
    },
    BifEntry {
        module: "prim_socket",
        function: "cancel",
        arity: 3,
        cost: 3,
        func: bif_ps_cancel_3_shim,
    },
    BifEntry {
        module: "prim_socket",
        function: "ioctl",
        arity: 2,
        cost: 10,
        func: bif_ps_ioctl_2_shim,
    },
    BifEntry {
        module: "prim_socket",
        function: "ioctl",
        arity: 3,
        cost: 10,
        func: bif_ps_ioctl_3_shim,
    },
    BifEntry {
        module: "prim_socket",
        function: "ioctl",
        arity: 4,
        cost: 10,
        func: bif_ps_ioctl_4_shim,
    },
    // ---- Native `gen_sctp` host ----
    //
    // `gen_sctp` reaches the inet port driver through `inet_sctp:open/1 ->
    // inet:open_bind/8 -> prim_inet:open/3`, and OTP 29.0.5 gives it no
    // `inet_backend => socket` clause, so neither DREAM's stubbed `prim_inet`
    // nor its modern `socket` host can serve it. The public wrappers are
    // intercepted whole, exactly as `gen_tcp` and `gen_udp` are. See `sctp.rs`
    // for the association and notification model, and the crate scope document
    // for the `connectx_init` boundary.
    BifEntry {
        module: "gen_sctp",
        function: "open",
        arity: 0,
        cost: 20,
        func: bif_sctp_open_0_shim,
    },
    BifEntry {
        module: "gen_sctp",
        function: "open",
        arity: 1,
        cost: 20,
        func: bif_sctp_open_1_shim,
    },
    BifEntry {
        module: "gen_sctp",
        function: "open",
        arity: 2,
        cost: 20,
        func: bif_sctp_open_2_shim,
    },
    BifEntry {
        module: "gen_sctp",
        function: "close",
        arity: 1,
        cost: 5,
        func: bif_sctp_close_1_shim,
    },
    BifEntry {
        module: "gen_sctp",
        function: "listen",
        arity: 2,
        cost: 20,
        func: bif_sctp_listen_2_shim,
    },
    BifEntry {
        module: "gen_sctp",
        function: "connect",
        arity: 3,
        cost: 40,
        func: bif_sctp_connect_3_shim,
    },
    BifEntry {
        module: "gen_sctp",
        function: "connect",
        arity: 4,
        cost: 40,
        func: bif_sctp_connect_4_shim,
    },
    BifEntry {
        module: "gen_sctp",
        function: "connect",
        arity: 5,
        cost: 40,
        func: bif_sctp_connect_5_shim,
    },
    BifEntry {
        module: "gen_sctp",
        function: "connect_init",
        arity: 3,
        cost: 30,
        func: bif_sctp_connect_init_3_shim,
    },
    BifEntry {
        module: "gen_sctp",
        function: "connect_init",
        arity: 4,
        cost: 30,
        func: bif_sctp_connect_init_4_shim,
    },
    BifEntry {
        module: "gen_sctp",
        function: "connect_init",
        arity: 5,
        cost: 30,
        func: bif_sctp_connect_init_5_shim,
    },
    BifEntry {
        module: "gen_sctp",
        function: "connectx_init",
        arity: 3,
        cost: 5,
        func: bif_sctp_connectx_init_3_shim,
    },
    BifEntry {
        module: "gen_sctp",
        function: "connectx_init",
        arity: 4,
        cost: 5,
        func: bif_sctp_connectx_init_4_shim,
    },
    BifEntry {
        module: "gen_sctp",
        function: "connectx_init",
        arity: 5,
        cost: 5,
        func: bif_sctp_connectx_init_5_shim,
    },
    BifEntry {
        module: "gen_sctp",
        function: "send",
        arity: 3,
        cost: 20,
        func: bif_sctp_send_3_shim,
    },
    BifEntry {
        module: "gen_sctp",
        function: "send",
        arity: 4,
        cost: 20,
        func: bif_sctp_send_4_shim,
    },
    BifEntry {
        module: "gen_sctp",
        function: "recv",
        arity: 1,
        cost: 25,
        func: bif_sctp_recv_1_shim,
    },
    BifEntry {
        module: "gen_sctp",
        function: "recv",
        arity: 2,
        cost: 25,
        func: bif_sctp_recv_2_shim,
    },
    BifEntry {
        module: "gen_sctp",
        function: "eof",
        arity: 2,
        cost: 15,
        func: bif_sctp_eof_2_shim,
    },
    BifEntry {
        module: "gen_sctp",
        function: "abort",
        arity: 2,
        cost: 15,
        func: bif_sctp_abort_2_shim,
    },
    BifEntry {
        module: "gen_sctp",
        function: "peeloff",
        arity: 2,
        cost: 30,
        func: bif_sctp_peeloff_2_shim,
    },
    BifEntry {
        module: "gen_sctp",
        function: "controlling_process",
        arity: 2,
        cost: 5,
        func: bif_sctp_controlling_process_2_shim,
    },
    BifEntry {
        module: "gen_sctp",
        function: "error_string",
        arity: 1,
        cost: 2,
        func: bif_sctp_error_string_1_shim,
    },
    // `prim_net:*` -- the modern `net` API NIF surface (esock, default-on in
    // OTP 29). Native host over POSIX name/interface/service resolution; see
    // `net_nif.rs`. `net.erl` calls these public functions cross-module.
    BifEntry {
        module: "prim_net",
        function: "gethostname",
        arity: 0,
        cost: 5,
        func: bif_pn_gethostname_0_shim,
    },
    BifEntry {
        module: "prim_net",
        function: "getaddrinfo",
        arity: 2,
        cost: 30,
        func: bif_pn_getaddrinfo_2_shim,
    },
    BifEntry {
        module: "prim_net",
        function: "getifaddrs",
        arity: 1,
        cost: 30,
        func: bif_pn_getifaddrs_1_shim,
    },
    BifEntry {
        module: "prim_net",
        function: "getservbyname",
        arity: 2,
        cost: 5,
        func: bif_pn_getservbyname_2_shim,
    },
    BifEntry {
        module: "prim_net",
        function: "getservbyport",
        arity: 2,
        cost: 5,
        func: bif_pn_getservbyport_2_shim,
    },
    BifEntry {
        module: "prim_net",
        function: "if_name2index",
        arity: 1,
        cost: 5,
        func: bif_pn_if_name2index_1_shim,
    },
    BifEntry {
        module: "prim_net",
        function: "if_index2name",
        arity: 1,
        cost: 5,
        func: bif_pn_if_index2name_1_shim,
    },
    BifEntry {
        module: "prim_net",
        function: "if_names",
        arity: 0,
        cost: 10,
        func: bif_pn_if_names_0_shim,
    },
];

// ---------------------------------------------------------------------------
// BifTable
// ---------------------------------------------------------------------------

/// The runtime BIF dispatch table for `gen_tcp:*` and `inet:*`.
///
/// Built once at VM startup from [`BIF_REGISTRY`]. Maps MFA triples to
/// [`BifRef`] handles.
pub struct BifTable {
    by_mfa: HashMap<(String, String, u32), BifRef>,
}

impl BifTable {
    /// Build the dispatch table from [`BIF_REGISTRY`].
    ///
    /// Panics in debug builds if the same MFA appears twice.
    pub fn new() -> Self {
        let mut by_mfa = HashMap::with_capacity(BIF_REGISTRY.len());
        for (idx, entry) in BIF_REGISTRY.iter().enumerate() {
            let key = (
                entry.module.to_string(),
                entry.function.to_string(),
                entry.arity,
            );
            let bif_ref = BifRef::new(idx as u32);
            let existing = by_mfa.insert(key, bif_ref);
            debug_assert!(
                existing.is_none(),
                "duplicate inet BIF registration for {}:{}/{} at index {idx}",
                entry.module,
                entry.function,
                entry.arity,
            );
        }
        Self { by_mfa }
    }

    /// Look up a BIF by MFA.
    pub fn lookup(&self, module: &str, function: &str, arity: u32) -> Option<BifRef> {
        let key = (module.to_string(), function.to_string(), arity);
        self.by_mfa.get(&key).copied()
    }

    /// Retrieve the `BifEntry` for a resolved [`BifRef`].
    pub fn entry(&self, bif: BifRef) -> Option<&'static BifEntry> {
        BIF_REGISTRY.get(bif.index() as usize)
    }

    /// Dispatch a BIF call by [`BifRef`].
    ///
    /// # Errors
    ///
    /// Returns `Err` with the [`dreamvm_error::Exception`] the resolved BIF
    /// raised (a `NativeOutcome::Except`, e.g. `badarg` for a malformed
    /// argument): the same exception `inet:<function>/<arity>` (or the
    /// underlying `gen_tcp`/`gen_udp`/socket BIF) would raise on real BEAM
    /// for that input. Any other outcome is forwarded as `Ok`.
    ///
    /// # Panics
    ///
    /// Panics if `bif` does not refer to an entry in [`BIF_REGISTRY`] (i.e.
    /// it was not produced by this table's [`lookup`](Self::lookup)).
    pub fn dispatch(
        &self,
        bif: BifRef,
        args: &[Term],
    ) -> Result<dreamvm_error::NativeOutcome, dreamvm_error::Exception> {
        let entry = BIF_REGISTRY.get(bif.index() as usize).unwrap_or_else(|| {
            panic!(
                "BifRef({}) out of range (inet registry len {})",
                bif.index(),
                BIF_REGISTRY.len()
            )
        });
        match (entry.func)(args) {
            dreamvm_error::NativeOutcome::Except(e) => Err(e),
            other => Ok(other),
        }
    }
}

impl Default for BifTable {
    fn default() -> Self {
        Self::new()
    }
}

impl BifResolver for BifTable {
    fn resolve_bif(&self, module: &Atom, function: &Atom, arity: u32) -> Option<BifRef> {
        self.lookup(module.as_str(), function.as_str(), arity)
    }
}
