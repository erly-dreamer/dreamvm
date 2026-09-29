//! Native host for DREAM's networking BIFs: the classic `gen_tcp`, `gen_udp`,
//! `gen_sctp`, and `inet` modules plus the modern `socket` and `net` modules.
//!
//! Classic sockets are typed DREAM resources stored in per-VM TCP and UDP
//! registries. Modern `socket` handles use OTP's `{'$socket', Reference}`
//! shape and a separate per-VM registry. The crate also supplies address
//! parsing, host and service resolution, interface enumeration, active-mode
//! delivery, packet framing, ownership transfer, and owner-exit cleanup.
//!
//! ## Quick start
//!
//! Application code never calls these functions directly. It calls
//! `gen_tcp:listen/2`, `socket:open/3`, or `inet:getaddr/2` from Erlang, and
//! the interpreter dispatches to the registered native body. The default
//! composition publishes canonical BIF inventory. The VM bootstrap installs a
//! per-VM registry set on each scheduler thread:
//!
//! ```no_run
//! use std::sync::Arc;
//! use dreamvm_bif_inet::{
//!     PrimSocketRegistry, TcpRegistry, UdpRegistry,
//!     set_current_prim_socket_registry, set_current_tcp_registry,
//!     set_current_udp_registry,
//! };
//! use dreamvm_term::VmIdentityDomain;
//!
//! set_current_tcp_registry(Arc::new(TcpRegistry::new()));
//! set_current_udp_registry(Arc::new(UdpRegistry::new()));
//! let identity_domain = VmIdentityDomain::new();
//! set_current_prim_socket_registry(Arc::new(PrimSocketRegistry::new(identity_domain)));
//! ```
//!
//! ## Classic and modern socket APIs
//!
//! OTP exposes two socket surfaces. The classic API (`gen_tcp`, `gen_udp`,
//! `inet`) predates the modern `socket` module and represents a socket as a
//! port. DREAM represents a classic socket as a typed resource instead of a
//! port, so wrapper entry points are intercepted and ordinary `gen_tcp`,
//! `gen_udp`, and `inet` calls work, but user code that directly tests
//! `is_port(Socket)` observes a different value.
//!
//! The modern `socket` module (backed by `prim_socket`) uses
//! `{'$socket', Reference}` handles and a non-blocking select-message protocol
//! for wait-bearing operations. DREAM hosts this protocol natively through
//! the `prim_socket` and `prim_net` public APIs.
//!
//! Wait-bearing work never blocks a scheduler slot. Classic operations trap
//! and resume through [`trap_io`]; classic reverse lookup uses the bounded
//! blocking-trap pool; modern `socket` accept, connect, send, sendfile, and
//! receive use OTP's select-message protocol. Pure validation and non-blocking
//! host operations stay synchronous.
//!
//! ## Main entry points
//!
//! - Canonical BIF inventory: the intercepted MFAs consumed at VM startup.
//! - [`TcpRegistry`] / [`UdpRegistry`]: per-VM classic socket registries.
//! - [`PrimSocketRegistry`]: per-VM modern `socket` handle registry.
//! - [`InetMonitorRegistry`]: per-VM `inet:monitor/1` watcher registry.
//! - [`trap_io`] / [`trap_io_build`]: async I/O trap adapters over the shared
//!   native trap machinery in `dreamvm-resources`.
//!
//! ## Related crates
//!
//! - `dreamvm-bif-erlang`: sibling BIF family for the core `erlang` module.
//! - `dreamvm-resources`: typed resources, owner attribution, active socket
//!   delivery, and the shared native trap machinery.
//! - `dreamvm-term`: BEAM values and identities.
//!
//! ## Runtime stance
//!
//! Sockets are scoped to their owning VM: a socket created in one VM is never
//! found through another's registry. Each resource records its controlling
//! process, so active deliveries consult that owner, ownership transfer
//! updates it, and process-exit cleanup closes matching resources.
//!
//! The workspace denies unsafe code by default. This crate opens a
//! module-scoped exception in six places for POSIX interfaces with no safe
//! Rust wrapper: arbitrary-payload `setsockopt`/`getsockopt`, host interface
//! enumeration, the POSIX resolver and service APIs, `ioctl(2)` device
//! control, adopting a caller-supplied descriptor, and SCTP's control-message
//! and option structures. Each module documents its pointer and lifetime
//! contract.

#[cfg(feature = "term-heap-kernel-migration")]
mod address;
mod atoms;
#[cfg(not(feature = "term-heap-kernel-migration"))]
mod dispatch;
// Native `inet:getifaddrs/0` host-interface enumeration. Carries its own
// module-scoped `#[allow(unsafe_code)]` for the `getifaddrs(3)` FFI walk (ADR
// 0021). DREAM sockets are Resources, so OTP's `prim_inet:getifaddrs(Socket)`
// `function_clause`s -- this shadows the Erlang path.
mod getifaddrs;
mod http_parser;
#[cfg(feature = "term-heap-kernel-migration")]
mod inet_driver_selected;
#[cfg(feature = "test-observability")]
mod list_observability;
mod monitor;
#[cfg(all(test, feature = "term-heap-kernel-migration"))]
mod owned_reason_test_support;
// Native `prim_net` host: the modern `net` API backend (ADR 0025). Intercepts
// the `prim_net` public API (called cross-module from `net.erl`) so
// `net:getaddrinfo/gethostname/getifaddrs/if_*/getservby*` work natively over
// POSIX syscalls, without the C `erl_nif` ABI. Module-scoped
// `#[allow(unsafe_code)]` for the required FFI (ADR 0021).
mod net_nif;
// `{raw, Protocol, OptNum, ValBin}` setsockopt/getsockopt pass-through. One of
// six module-scoped unsafe seams; see the scope doc and Cargo.toml.
pub(crate) mod raw_sockopt;
mod resolve;
mod resource;
#[cfg(feature = "term-heap-kernel-migration")]
mod selected_build;
#[cfg(feature = "term-heap-kernel-migration")]
mod selected_controlling_process;
// Native `gen_sctp` host. SCTP descriptors share the datagram registry with
// `gen_udp`; only the wire format is its own.
pub(crate) mod sctp;
// The `sctp_*` option family for `inet:setopts/2` and `inet:getopts/2`.
pub(crate) mod sctp_opts;
// SCTP `sendmsg`/`recvmsg` control data and `IPPROTO_SCTP` option structures.
// One of six module-scoped unsafe seams; see the scope doc and Cargo.toml.
pub(crate) mod sctp_sys;
// Adopting a caller-supplied descriptor for `socket:open/1,2`. One of six
// module-scoped unsafe seams; see the scope doc and Cargo.toml.
pub(crate) mod socket_fd;
// `socket:ioctl/2,3,4` device control. One of six module-scoped unsafe seams;
// see the scope doc and Cargo.toml.
pub(crate) mod socket_ioctl;
// Native `prim_socket` host: the modern `socket`/`net` API backend (ADR 0025).
// Intercepts the `prim_socket` public API (called cross-module from
// `socket.erl`) so `socket:open/bind/connect/listen/accept/send/recv/...` works
// natively, without the C `erl_nif` ABI.
mod socket_nif;
mod tcp;
mod trap;
pub(crate) mod udp;

#[cfg(not(feature = "term-heap-kernel-migration"))]
pub use dispatch::{BIF_REGISTRY, BifEntry, BifFn, BifTable};
#[cfg(feature = "term-heap-kernel-migration")]
pub use inet_driver_selected::{
    InetDriverBindEffectResult, InetDriverBindError, InetDriverBindRequest, InetDriverGetoptsError,
    InetDriverListenEffectResult, InetDriverListenError, InetDriverListenRequest,
    InetDriverNameError, InetDriverOpenError, InetDriverPort, InetDriverProtocol,
    PreparedInetDriverOpen, PreparedInetDriverSetopts, UnsupportedInetDriverOption,
};
#[cfg(feature = "test-observability")]
pub use list_observability::{
    SocketListConstructionCounts, reset_socket_list_construction_counts,
    take_socket_list_construction_counts,
};
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub use monitor::InetMonitorDown;
pub use monitor::{
    InetMonitorRegistry, clear_current_monitor_registry, set_current_monitor_registry,
};
pub use resource::{ListenerState, SocketState};
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub use selected_controlling_process::{
    SelectedInetControlAdmission, admit as admit_selected_inet_control,
    wait_trap as selected_inet_control_wait_trap,
};
// Pre-boot view of what `inet_config` will derive about this box. The launcher
// must name the node before the VM (and therefore `inet_db`) exists, so it
// reads the hostname and resolver domain here rather than inventing its own
// rule; `net_kernel:create_hostpart/2` builds the host part from exactly this
// pair.
pub use resolve::{ResolverIdentity, resolver_identity};
pub use socket_nif::{
    PrimSocketRegistry, clear_current_prim_socket_registry, set_current_prim_socket_registry,
};
// Cross-crate `socket:sendfile` handoff: `dreamvm-bif-file`'s
// `prim_file:internal_get_nif_resource/1` builds this handle from the source
// file's fd; `prim_socket:sendfile/5` (here) reads it back and retains it for
// partial `/4` continuations.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub use socket_nif::make_sendfile_file_handle;
// Owner-EOL cleanup: closes sockets/listeners owned by an exiting process.
// Called from the scheduler's process-exit path.
pub use tcp::close_owned_sockets_for_owner;
#[cfg(feature = "term-heap-kernel-migration")]
pub use tcp::close_owned_sockets_for_owner_with_owned_reason;
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub use tcp::close_owned_sockets_for_owner_with_reason;
pub use tcp::{TcpRegistry, clear_current_tcp_registry, set_current_tcp_registry};
// Per-VM UDP registry installed by the scheduler.
pub use udp::{UdpRegistry, clear_current_udp_registry, set_current_udp_registry};
// Hidden test support for exercising scheduler pinning against the real
// listener registry.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub use tcp::{test_close_listener, test_register_listener_owned};
// Arm a `gen_tcp:connect` socket's default `{active, true}` reader on-slot.
// Called by the scheduler right after a connect trap resumes (the connect trap
// future runs off-slot and parks the mode for the scheduler to apply here).
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub use tcp::arm_pending_connect_active;
// Cross-crate socket-fd extraction for prim_file:sendfile/8.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub use tcp::extract_socket_fd;
// Legacy controlling_process/2 flush leg: the pure shape-match predicate the
// inverse-gated interpreter drives over the old owner's mailbox. The selected
// default uses the scheduler-owned transaction instead.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub use tcp::is_sync_input_message;
// UDP equivalent of the above.
pub use udp::close_owned_udp_for_owner;
#[cfg(feature = "term-heap-kernel-migration")]
pub use udp::close_owned_udp_for_owner_with_owned_reason;
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub use udp::close_owned_udp_for_owner_with_reason;
// Default UDP flush predicate for gen_udp:controlling_process/2. The selected
// composition classifies the same OTP shapes through its paused source.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub use udp::is_udp_sync_input_message;
// I/O-shaped trap adapters. The neutral scheduling machinery lives in
// dreamvm-resources so unrelated layer-6 crates do not depend on networking.
pub use trap::trap_io;
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub use trap::trap_io_build;
