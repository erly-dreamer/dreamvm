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
//! port. Ordinary classic socket births return canonical Port handles, so
//! `is_port(Socket)` agrees with OTP. The port table owns their original typed
//! socket backing. Rust-native Resource handles retain their typed provider
//! operations; modern socket handles keep their separate protocol below.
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
//! - [`trap_io`]: async I/O trap admission over the shared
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
//! module-scoped exceptions for POSIX interfaces with no safe
//! Rust wrapper: arbitrary-payload `setsockopt`/`getsockopt`, host interface
//! enumeration, the POSIX resolver and service APIs, `ioctl(2)` device
//! control, and SCTP's control-message and option structures. Each module
//! documents its pointer and lifetime
//! contract.

mod address;
mod classic_birth;
mod classic_control;
mod classic_descriptor_control;
mod classic_tcp_callback;
mod classic_tcp_input;
#[doc(hidden)]
pub use classic_descriptor_control::PreparedClassicDescriptorControl;
#[doc(hidden)]
pub use classic_tcp_callback::{
    ClassicTcpCallback, ClassicTcpSendTimeout, ClassicTcpTimeout, ClassicTcpTimer,
    ClassicTcpTimerKey,
};
pub use classic_tcp_input::{
    ClassicTcpConnectRequest, ClassicTcpInput, ClassicTcpInputEvent, ClassicTcpOutputCompletion,
    ClassicTcpOutputEvent, ClassicTcpTimeoutBuffer,
};
#[doc(hidden)]
pub use resource::{ClassicTcpSendTimeoutCompletion, TcpRole};
mod classic_error;
#[doc(hidden)]
pub use classic_error::classic_error_atom;
mod classic_port;
mod classic_shutdown;
#[doc(hidden)]
pub use classic_shutdown::{PreparedClassicShutdownCallback, PreparedClassicShutdownControl};
mod classic_setopts;
pub use classic_control::{
    PreparedClassicControlQuery, gethostname_bytes, getstat_bytes, parse_endpoint_wire,
    servbyname_bytes, servbyport_bytes,
};
pub use classic_setopts::{PreparedClassicSetoptsCallback, PreparedClassicSetoptsControl};
mod classic_command;
#[doc(hidden)]
pub use classic_birth::{
    ClassicBirthContext, ClassicBirthFailure, ClassicBirthPlan, ClassicBirthRegistry,
    ClassicLocatorAdmissionFailure, ClassicTcpAcceptRequest, ClassicTcpFamily,
    PreparedClassicBirth, PreparedClassicLocatorPublication,
};
#[doc(hidden)]
pub use classic_command::{
    ClassicDriverCommandDisposition, PreparedClassicDriverCommand, PreparedClassicTcpCommand,
    prepare_classic_tcp_command, prepare_classic_tcp_command_untraced,
};
#[doc(hidden)]
pub use classic_port::{
    ClassicPortLocator, ClassicPortResource, PreparedClassicDatagramConnect,
    PreparedClassicOutputSubscriptions, PreparedClassicTargetConnect,
    SelectedSocketInput as SelectedClassicSocketInput, project_selected_classic_socket,
};
mod atoms;

// Native `inet:getifaddrs/0` host-interface enumeration. Carries its own
// module-scoped `#[allow(unsafe_code)]` for the `getifaddrs(3)` FFI walk (ADR
// 0021). DREAM sockets are Resources, so OTP's `prim_inet:getifaddrs(Socket)`
// `function_clause`s -- this shadows the Erlang path.
mod getifaddrs;
mod http_parser;

mod inet_driver_selected;
mod monitor;
// Native `prim_net` host: the modern `net` API backend (ADR 0025). Intercepts
// the `prim_net` public API (called cross-module from `net.erl`) so
// `net:getaddrinfo/gethostname/getifaddrs/if_*/getservby*` work natively over
// POSIX syscalls, without the C `erl_nif` ABI. Module-scoped
// `#[allow(unsafe_code)]` for the required FFI (ADR 0021).
pub mod core_inet;
pub use core_inet::core_bif_link_anchor;
mod net_nif;
// `{raw, Protocol, OptNum, ValBin}` setsockopt/getsockopt pass-through. One of
// six module-scoped unsafe seams; see the scope doc and Cargo.toml.
mod passive_receive;
pub(crate) mod raw_sockopt;
mod resolve;
mod resource;

mod selected_build;

mod selected_controlling_process;
// Native `gen_sctp` host. SCTP descriptors share the datagram registry with
// `gen_udp`; only the wire format is its own.
pub(crate) mod sctp;
// The `sctp_*` option family for `inet:setopts/2` and `inet:getopts/2`.
pub(crate) mod sctp_opts;
// SCTP `sendmsg`/`recvmsg` control data and `IPPROTO_SCTP` option structures.
// A module-scoped unsafe seam; see the scope doc and Cargo.toml.
pub(crate) mod sctp_sys;
// `socket:ioctl/2,3,4` device control. A module-scoped unsafe seam;
// see the scope doc and Cargo.toml.
pub(crate) mod socket_ioctl;
// Native `prim_socket` host: the modern `socket`/`net` API backend (ADR 0025).
// Intercepts the `prim_socket` public API (called cross-module from
// `socket.erl`) so `socket:open/bind/connect/listen/accept/send/recv/...` works
// natively, without the C `erl_nif` ABI.
mod inet_getopts;
mod inet_getstat;
mod socket_descriptor;
mod socket_nif;

/// Run the private owning socket exit component qualification workload.
#[doc(hidden)]
#[cfg(all(feature = "socket-exit-bench", target_os = "linux"))]
pub fn socket_exit_benchmark() {
    socket_nif::socket_exit_perf::run_from_env();
}
// Qualification-only opaque component adapter; production builds expose none.
#[cfg(all(feature = "socket-exit-bench", target_os = "linux"))]
#[doc(hidden)]
pub use socket_nif::socket_exit_perf::ParallelSocketExitFixture;
mod tcp;
mod trap;
pub(crate) mod udp;

pub use inet_driver_selected::{
    InetDriverBindEffectResult, InetDriverBindError, InetDriverBindRequest,
    InetDriverConnectOutcome, InetDriverConnectRequest, InetDriverConnectStart,
    InetDriverFdopenRequest, InetDriverFdopenResult, InetDriverGetoptsError,
    InetDriverListenEffectResult, InetDriverListenError, InetDriverListenRequest,
    InetDriverNameError, InetDriverOpenError, InetDriverPort, InetDriverProtocol,
    InetDriverSetoptsRequest, PreparedInetDriverOpen, PreparedInetDriverSetopts,
    UnsupportedInetDriverOption,
};

#[doc(hidden)]
pub use monitor::InetMonitorDown;
pub use monitor::{
    InetMonitorRegistry, clear_current_monitor_registry, set_current_monitor_registry,
    snapshot_current_monitor_registry,
};
pub use resource::{ListenerState, SocketState};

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
    snapshot_current_prim_socket_registry,
};
// Owner-EOL cleanup: closes sockets/listeners owned by an exiting process.
// Called from the scheduler's process-exit path.
pub use tcp::close_owned_sockets_for_owner_with_owned_reason;

pub use tcp::{
    TcpRegistry, clear_current_tcp_registry, set_current_tcp_registry,
    snapshot_current_tcp_registry,
};
// Per-VM UDP registry installed by the scheduler.
pub use udp::close_owned_udp_for_owner_with_owned_reason;
pub use udp::{
    UdpRegistry, clear_current_udp_registry, set_current_udp_registry,
    snapshot_current_udp_registry,
};

// Default UDP flush predicate for gen_udp:controlling_process/2. The selected
// composition classifies the same OTP shapes through its paused source.

// I/O-shaped trap adapters. The neutral scheduling machinery lives in
// dreamvm-resources so unrelated layer-6 crates do not depend on networking.
pub use trap::trap_io;

#[doc(hidden)]
pub use tcp::{
    SelectedClassicSendfileSocket, select_classic_sendfile_input, select_classic_sendfile_socket,
};

#[doc(hidden)]
pub use udp::{
    ClassicUdpCommandDisposition, PreparedClassicUdpCommand, prepare_classic_udp_command,
};

#[doc(hidden)]
pub use tcp::{
    ClassicTcpReceiveRequest, ClassicTcpRecvDirect, ClassicTcpRecvResult, PreparedClassicTcpReceive,
};

#[doc(hidden)]
pub use udp::{ClassicDatagramRecvResult, PreparedClassicDatagramReceive};

#[doc(hidden)]
pub use tcp::ClassicTcpSetoptsInput;
