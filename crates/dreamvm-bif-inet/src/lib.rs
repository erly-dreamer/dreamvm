//! Native networking for the classic `gen_tcp`, `gen_udp`, and `inet` APIs and
//! the modern `socket` and `net` APIs.
//!
//! Classic sockets are typed DREAM resources stored in per-VM TCP and UDP
//! registries. Modern `socket` handles use OTP's `{'$socket', Reference}` shape
//! and a separate per-VM registry. The crate also supplies address parsing,
//! host and service resolution, interface enumeration, active-mode delivery,
//! packet framing, ownership transfer, and owner-exit cleanup. See
//! [`BIF_REGISTRY`] for the intercepted MFA surface.
//!
//! Wait-bearing work never blocks a scheduler slot. Classic operations trap
//! and resume through [`trap_io`]; `prim_socket` accept, connect, and receive
//! use OTP's select-message protocol. Non-waiting host operations remain
//! synchronous. Off-slot calls may drive a future synchronously because no
//! BEAM process exists to park.
//!
//! ## Layer
//!
//! Layer 6. Depends on `dreamvm-term` (layer 4), `dreamvm-error` (layer 5),
//! `dreamvm-bif-traits` (layer 5), `dreamvm-resources` (layer 5). External
//! crates (tokio, erly-symbols) are not workspace crates and are not subject
//! to layer enforcement. This is consistent with `dreamvm-port` (layer 7) and
//! `dreamvm-bif-crypto` (layer 6), both of which use external async crates.
//!
//! ## Scope doc
//!
//! `docs/crates/dreamvm-bif-inet.md`.

mod address;
mod atoms;
mod dispatch;
// Native `inet:getifaddrs/0` host-interface enumeration. Carries its own
// module-scoped `#[allow(unsafe_code)]` for the `getifaddrs(3)` FFI walk (ADR
// 0021). DREAM sockets are Resources, so OTP's `prim_inet:getifaddrs(Socket)`
// `function_clause`s -- this shadows the Erlang path.
mod getifaddrs;
mod http_parser;
mod monitor;
// Native `prim_net` host: the modern `net` API backend (ADR 0025). Intercepts
// the `prim_net` public API (called cross-module from `net.erl`) so
// `net:getaddrinfo/gethostname/getifaddrs/if_*/getservby*` work natively over
// POSIX syscalls, without the C `erl_nif` ABI. Module-scoped
// `#[allow(unsafe_code)]` for the required FFI (ADR 0021).
mod net_nif;
// `{raw, Protocol, OptNum, ValBin}` setsockopt/getsockopt pass-through. One of
// three module-scoped unsafe seams; see the scope doc and Cargo.toml.
pub(crate) mod raw_sockopt;
mod resolve;
mod resource;
// Native `prim_socket` host: the modern `socket`/`net` API backend (ADR 0025).
// Intercepts the `prim_socket` public API (called cross-module from
// `socket.erl`) so `socket:open/bind/connect/listen/accept/send/recv/...` works
// natively, without the C `erl_nif` ABI.
mod socket_nif;
mod tcp;
mod trap;
pub(crate) mod udp;

pub use dispatch::{BIF_REGISTRY, BifEntry, BifFn, BifTable};
pub use monitor::{
    InetMonitorRegistry, clear_current_monitor_registry, set_current_monitor_registry,
};
pub use resource::{ListenerState, SocketState};
pub use socket_nif::{
    PrimSocketRegistry, clear_current_prim_socket_registry, set_current_prim_socket_registry,
};
// Cross-crate `socket:sendfile` handoff: `dreamvm-bif-file`'s
// `prim_file:internal_get_nif_resource/1` builds this handle from the source
// file's fd; `prim_socket:sendfile/5` (here) reads it back.
pub use socket_nif::make_sendfile_file_handle;
// Owner-EOL cleanup: closes sockets/listeners owned by an exiting process.
// Called from the scheduler's process-exit path.
pub use tcp::{TcpRegistry, clear_current_tcp_registry, set_current_tcp_registry};
pub use tcp::{close_owned_sockets_for_owner, close_owned_sockets_for_owner_with_reason};
// True iff the pid owns a live TCP socket or listener. The scheduler uses this
// to keep registry-local resources on their home scheduler.
pub use tcp::any_socket_owned_by;
// UDP ownership queries and the per-VM registry installed by the scheduler.
pub use udp::any_udp_owned_by;
pub use udp::{UdpRegistry, clear_current_udp_registry, set_current_udp_registry};
// Hidden test support for exercising scheduler pinning against the real
// listener registry.
pub use tcp::{test_close_listener, test_register_listener_owned};
// Arm a `gen_tcp:connect` socket's default `{active, true}` reader on-slot.
// Called by the scheduler right after a connect trap resumes (the connect trap
// future runs off-slot and parks the mode for the scheduler to apply here).
pub use tcp::arm_pending_connect_active;
// Cross-crate socket-fd extraction for prim_file:sendfile/8.
pub use tcp::extract_socket_fd;
// controlling_process/2 flush leg: the pure shape-match predicate the
// interpreter drives over the old owner's mailbox (the inet crate sits below
// the process/mailbox layer and cannot run the sweep itself).
pub use tcp::is_sync_input_message;
// UDP equivalent of the above.
pub use udp::close_owned_udp_for_owner;
pub use udp::close_owned_udp_for_owner_with_reason;
// UDP flush-predicate for gen_udp:controlling_process/2's mailbox sweep leg.
// The interpreter drives the sweep; this predicate identifies which queued
// messages belong to the transferred socket (OTP inet.erl:4666 udp_sync_input/2).
pub use udp::is_udp_sync_input_message;
// I/O-shaped trap adapters. The neutral scheduling machinery lives in
// dreamvm-resources so unrelated layer-6 crates do not depend on networking.
pub use trap::{trap_io, trap_io_build};
