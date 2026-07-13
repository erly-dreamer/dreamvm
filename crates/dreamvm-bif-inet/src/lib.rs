//! `dreamvm-bif-inet`: `gen_tcp`, `gen_udp`, and `inet` BIFs for socket I/O.
//!
//! ## What this crate is
//!
//! Provides the socket BIFs that OTP's `:gen_tcp`, `:gen_udp`, and `:inet`
//! modules expose to BEAM programs. The original v0.4 target was the TCP
//! subset for inbound HTTP/HTTPS (Cowboy / Bandit accept loops); v0.6 added
//! the UDP surface (`gen_udp:*`, multicast options) and name resolution
//! (`inet:gethostbyname/{1,2}`). See `dispatch.rs::BIF_REGISTRY` for the
//! authoritative list.
//!
//! ## Erly-consumption decision (A6)
//!
//! No `erly-tcp-tokio` or `erly-net-tokio` crate exists in the erly crate
//! inventory at `~/projects/erly/crates/`. The nearest candidates
//! (`erly-dist-pool-tokio`, `erly-io-host-tokio`) are distribution-protocol
//! and BEAM distribution abstractions, not raw TCP socket wrappers. Therefore
//! this crate consumes `tokio::net` directly. If erly adds a host-tier TCP
//! adapter in the future, `dreamvm-bif-inet` should be updated to consume it
//! per the bootstrap-next-release-plan.md toolbox model.
//!
//! ## Trap-and-resume (wired at v0.5 K1)
//!
//! The wait-bearing operations -- `gen_tcp:accept/1,2`, `connect/3,4`,
//! `recv/2,3`, `send/2`, and the `gen_udp` send/recv + `inet:gethostbyname`
//! paths -- return `NativeOutcome::Trap(future)` via [`trap_io`]: the I/O future
//! is driven on a tokio worker thread while the scheduler parks the calling
//! BEAM process and resumes it with the result. A parked socket op never
//! occupies a scheduler slot, so it does not stall other BEAM processes.
//!
//! Non-waiting operations (`listen`, `close`, `peername`, `sockname`, `port`,
//! UDP bind) stay synchronous and use `std::net` types directly -- they make a
//! single non-blocking syscall and never `block_on` a scheduler thread. Off a
//! scheduler slot (unit tests / HO-BIF re-entry, where there is no process to
//! park) `trap_io` falls back to driving the future synchronously.
//!
//! ## Layer
//!
//! Layer 6. Depends on `dreamvm-term` (layer 4), `dreamvm-error` (layer 5),
//! `dreamvm-bif-traits` (layer 5), `dreamvm-resources` (layer 5). External
//! crates (tokio, erly-symbols) are not workspace crates and are not subject
//! to layer enforcement. This is consistent with `dreamvm-port` (layer 7) and
//! `dreamvm-bif-crypto` (layer 6), both of which use external async crates.
//!
//! ## OTP citations
//!
//! - `gen_tcp:listen/2`:    `lib/kernel/src/gen_tcp.erl:listen/2`
//! - `gen_tcp:accept/1,2`:  `lib/kernel/src/gen_tcp.erl:accept/1,2`
//! - `gen_tcp:connect/3,4`: `lib/kernel/src/gen_tcp.erl:connect/3,4`
//! - `gen_tcp:send/2`:      `lib/kernel/src/gen_tcp.erl:send/2`
//! - `gen_tcp:recv/2,3`:    `lib/kernel/src/gen_tcp.erl:recv/2,3`
//! - `gen_tcp:shutdown/2`:  `lib/kernel/src/gen_tcp.erl:shutdown/2`
//! - `gen_tcp:close/1`:     `lib/kernel/src/gen_tcp.erl:close/1`
//! - `gen_tcp:controlling_process/2`: `lib/kernel/src/inet.erl:4584`
//!   (`tcp_controlling_process/2`)
//! - `inet:setopts/2`:      `lib/kernel/src/inet.erl:setopts/2`
//! - `inet:getopts/2`:      `lib/kernel/src/inet.erl:getopts/2`
//! - `inet:peername/1`:     `lib/kernel/src/inet.erl:peername/1`
//! - `inet:sockname/1`:     `lib/kernel/src/inet.erl:sockname/1`
//! - `inet:port/1`:         `lib/kernel/src/inet.erl:port/1`
//! - `inet:close/1`:        `lib/kernel/src/inet.erl:close/1`
//! - `inet:gethostbyname/1,2`: `lib/kernel/src/inet.erl:gethostbyname/1,2`
//! - `gen_udp:open/1,2`, `send/3,4`, `recv/2,3`, `close/1`,
//!   `controlling_process/2`: `lib/kernel/src/gen_udp.erl`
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
// Native `prim_net` host: the modern `net` API backend (ADR 0025). Intercepts
// the `prim_net` public API (called cross-module from `net.erl`) so
// `net:getaddrinfo/gethostname/getifaddrs/if_*/getservby*` work natively over
// POSIX syscalls, without the C `erl_nif` ABI. Module-scoped
// `#[allow(unsafe_code)]` for the required FFI (ADR 0021).
mod net_nif;
// `{raw, Protocol, OptNum, ValBin}` setsockopt/getsockopt pass-through. The
// single unsafe module in this crate; see its doc comment and Cargo.toml for
// the rationale and the `#[allow(unsafe_code)]` scope.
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
pub use resource::{ListenerState, SocketState};
pub use socket_nif::{
    PrimSocketRegistry, clear_current_prim_socket_registry, set_current_prim_socket_registry,
};
// Owner-EOL cleanup: closes sockets/listeners owned by an exiting process.
// Called from the scheduler's process-exit path.
pub use tcp::close_owned_sockets_for_owner;
pub use tcp::{TcpRegistry, clear_current_tcp_registry, set_current_tcp_registry};
// Socket-holder migration pin (K-A chunk 5h): true iff the pid owns any live
// TCP socket/listener resource. The scheduler's migration-grant predicate
// consults this to keep a serving-I/O process pinned to its home scheduler
// (steal-on-idle skips it) until full socket-resource migration lands (v0.7).
pub use tcp::any_socket_owned_by;
// UDP ownership queries and the per-VM registry installed by the scheduler.
pub use udp::any_udp_owned_by;
pub use udp::{UdpRegistry, clear_current_udp_registry, set_current_udp_registry};
// Test-support (K-A chunk 5h): register/close a listener owned by a pid in the
// live table, so the `dreamvm-sched` socket-holder-pin test exercises the real
// registry and tears it down. `#[doc(hidden)]`, not a production API.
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
// UDP flush-predicate for gen_udp:controlling_process/2's mailbox sweep leg.
// The interpreter drives the sweep; this predicate identifies which queued
// messages belong to the transferred socket (OTP inet.erl:4666 udp_sync_input/2).
pub use udp::is_udp_sync_input_message;
// The K1 blocking-I/O trap helper, shared with `dreamvm-bif-ssl`.
pub use trap::{closed_dead, trap_blocking_slot, trap_future_with, trap_io, trap_io_build};
