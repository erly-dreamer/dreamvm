//! Native host for the modern `socket` API through `prim_socket`.
//!
//! OTP's `socket.erl` delegates to `prim_socket.erl` and its `esock` NIF.
//! DREAM does not implement the C NIF ABI; this module hosts the supported
//! IPv4 and IPv6 stream/datagram operations and Unix-domain streams directly
//! in Rust.
//!
//! ## Public wrappers and private NIF entries
//!
//! `socket.erl` calls the `prim_socket` public functions (`prim_socket:open/4`,
//! `bind/2`, `connect/3`, `accept/2`, `send/4`, `recv/4`, ...) **cross-module**
//! (`call_ext`), which DREAM's merged BIF table dispatches. The
//! selected interpreter also intercepts local calls into declared `-nifs`
//! entries. Most socket operations still use public entry points, whose
//! parsers operate directly on the Erlang arguments. The private
//! `nif_supports/1` entry serves OTP's `prim_socket:init/0` at boot, so its
//! `persistent_term` encode tables reflect this host's numeric capabilities.
//!
//! ## Async stance (resilience: no `block_on` on a scheduler thread)
//!
//! Two styles of wait-bearing op coexist:
//!
//! - `send`, `recv`, `recvfrom`, `accept`, and `connect` implement OTP's
//!   `select` async protocol directly (see "Async select-protocol delivery"
//!   below). They never block:
//!   a non-blocking attempt runs on the scheduler thread and, on would-block,
//!   returns the operation's `select` result and arms an off-scheduler
//!   readiness future that delivers `{'$socket', Socket, select, Handle}` (or
//!   `abort`) when the fd is ready. This is *required* for the `nowait` /
//!   `select_handle` mode
//!   (`socket:recv(S, Len, nowait)` must return `{select, SelectInfo}`
//!   immediately, not block), and because `socket.erl` calls `prim_socket` with
//!   an indistinguishable `reference()` handle for both the nowait and the
//!   blocking paths, the blocking (`*_deadline`) path is driven by `socket.erl`'s
//!   own `receive`-loop off those same messages. Modern sendfile uses this
//!   protocol too and retains its file descriptor across `/4` continuations.
//! - UDP `sendto` uses the same nonblocking write-select discipline. On Unix,
//!   explicit asynchronous handles are select handles; completion handles are
//!   the Windows IOCP form and are not produced by this host.
//!
//! Host-side non-waiting ops (`bind`, `listen`, `shutdown`, scalar `getopt`,
//! endpoint queries, and capability queries) stay synchronous. Arbitrary
//! metadata uses the selected rooted build boundary. Lifecycle transitions
//! queue their registry message before returning an admitted result, matching
//! the native NIF's send-before-return contract without blocking host work.
//!
//! This is a partial host. Closed-handle metadata, most socket options,
//! message-vector and ancillary I/O, local-domain datagram sockets, and several
//! cancellation paths still differ from standard OTP. `stream`, `dgram`,
//! `seqpacket`, and `raw` descriptors all open here, with the host deciding
//! which domain/type/protocol combinations it will actually create.
//!
//! ## Socket handle
//!
//! `socket.erl` represents a socket as `{'$socket', SockRef}` and guards
//! `is_reference(SockRef)`, so the handle must be a real `reference()` (not a
//! `Resource` like the `gen_tcp` path uses). `open`/`accept` mint a fresh
//! node-local reference (same global counter as `erlang:make_ref/0`) and key the
//! current VM's socket registry on the reference's id words.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::io;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::task::{Context, Poll, Waker};
#[cfg(test)]
use std::time::Duration;

use std::os::unix::io::{AsFd, BorrowedFd, OwnedFd};

#[cfg(all(feature = "socket-exit-bench", target_os = "linux"))]
pub(crate) mod socket_exit_perf;

use crate::socket_descriptor;

pub(crate) mod capability;
mod endpoint;
pub(crate) mod errno;
mod ioctl;
mod lifecycle;
pub(crate) mod option_tables;
mod options;
mod registry;
mod select;
mod socket_meta_selected;
mod socket_options_selected;
mod socket_recvfrom_selected;
mod socket_sendfile_selected;
mod socket_sendmmsg_selected;
mod socket_setopt_host_selected;
mod transfer;

use dreamvm_bif_traits::{
    BifArgAccessRejection, BifArgs, ExceptionSpec, LexicalBoundedMapField, NativeBuild,
    NativeBuilt, NativeCall, NativeCallInstallRejection, RegionSetBoundedMapProjection,
    RegionSetIntegerSignMagnitude, RegionSetListVisit, RegionSetTermWalkControl,
    RegionSetTermWalkEdge, RegionSetTermWalkVisit, TermRef, TermRefListItem, TermRefWalkEvent,
};

#[cfg(test)]
use dreamvm_resources::OwnedMessagePayload;
use dreamvm_resources::async_bif;
use dreamvm_resources::native_message_inbox::{self, NativeMessageInbox};
use dreamvm_resources::socket_delivery;

use dreamvm_resources::{
    OwnedMessageBuildRecipe, OwnedMessageEnvelope, SocketRegistryAction, SocketSelectEvent,
    StagedToken,
};
use dreamvm_term::Pid;

#[cfg(test)]
use capability::bif_ps_nif_info_1_selected_shim;
#[cfg(test)]
use capability::bif_ps_use_registry_1_selected_shim;
#[cfg(test)]
use capability::is_supported_option_name;
use capability::{host_iov_max, selected_info_states, selected_nif_option_number};
use dreamvm_term::{RegionSetTermBuildRejection, RegionSetTermProjectionRejection};
pub(crate) use endpoint::SocketEndpoint;
use endpoint::{
    IPPROTO_SCTP, adopted_socket_state, bind_endpoint, close_slot_state, connect_endpoint,
    connect_in_progress, endpoint_from_sockaddr, host_supports_sctp, make_stream_state,
    ordinal_endpoint, reset_cancelled_connect, s2_domain, selected_endpoint_arg,
    selected_endpoint_map, selected_endpoint_pairs, selected_endpoint_ref, with_host_socket,
};
use erly_symbols::Atom;
#[cfg(any(target_os = "linux", not(target_os = "linux")))]
use errno::MSG_FLAG_TABLE;
#[cfg(any(target_os = "linux", not(target_os = "linux")))]
pub(crate) use errno::errno_name;
pub(crate) use errno::io_reason;
use errno::nix_io_error;
use ioctl::selected_ioctl_map_value;
#[cfg(test)]
use lifecycle::bif_ps_nif_accept_2_selected_shim;
#[cfg(test)]
use lifecycle::bif_ps_nif_close_1_selected_shim;
#[cfg(test)]
use lifecycle::bif_ps_nif_connect_3_selected_shim;
#[cfg(test)]
use lifecycle::bif_ps_nif_open_4_selected_shim;
#[cfg(test)]
use lifecycle::bif_ps_nif_sockname_1_selected_shim;
#[cfg(test)]
use lifecycle::convert_raw_state;
use lifecycle::{
    selected_open_result, selected_select_handle_arg, selected_socket_install_failure,
    selected_socket_integer_range, selected_socket_key, selected_socket_raise,
};
use option_tables::{
    IP_MTU_DISCOVER_MODES, IP_TOS_DSCP_CODES, IP_TOS_LEGACY_CODES, IP_TOS_PRECEDENCE_CODES,
    IPV6_MTU_DISCOVER_MODES, OPTION_LEVELS, OptAccess, OptShape, PlainOpt, STRUCTURED_OPTIONS,
    find_plain_option, ip_tos_code, ip_tos_name, supported_option_names,
};
#[cfg(test)]
use options::bif_ps_nif_getopt_3_selected_shim;
#[cfg(test)]
use options::bif_ps_nif_setopt_5_selected_shim;
#[cfg(test)]
use options::selected_named_int_payload;
#[cfg(target_os = "linux")]
use options::{
    SelectedIpv4Filter, SelectedIpv4Membership, selected_pktoption_name, selected_pktoption_value,
};
use options::{
    SelectedOptionLevel, selected_native_binary, selected_native_set, selected_option_level,
    selected_option_projection_failure, selected_plain_get, selected_plain_set,
    selected_rcvbuf_value, selected_set_controller, selected_socket_atom_arg,
    selected_socket_option_arg, selected_socket_option_number,
};
use registry::{
    ActiveSendfile, GlobalSocketCounters, ModernDatagram, ModernListener, ModernReadHalf,
    ModernStream, ModernWriteHalf, OTP_RECV_BUFFER_SIZE_DEFAULT, OTP_RECV_CTRL_BUFFER_SIZE_DEFAULT,
    OTP_SEND_CTRL_BUFFER_SIZE_DEFAULT, OperationQueue, RefKey, SelectNotification,
    SelectQueuedMessage, SelectRegistration, SelectRegistrationState, Slot, SockDomain, SockState,
    SockType, SocketOrigin, SocketRegistryEntry, StreamState, current_prim_socket_registry,
    notify_socket_registry, prepare_socket_registry_notification, select_abort_reason,
    select_closed,
};
pub use registry::{
    PrimSocketRegistry, clear_current_prim_socket_registry, set_current_prim_socket_registry,
    snapshot_current_prim_socket_registry,
};
use select::{
    CancelSelectResult, QueueAdmission, SelectedListener, SelectedWriter, admit_operation_ref,
    admit_writer_ref, arm_ordinal_ready, arm_queued_accept_ready_ref, arm_queued_send_ready_ref,
    arm_selected_connect_ready, arm_selected_recv_ready, cancel_select_registration,
    close_slot_after_controller_exit, complete_operation, install_select_abort,
    new_select_registration_ref, promote_operation, publish_select_notification,
    queue_select_notification, reset_operation_queue, retire_owner_operation, retire_owner_select,
    retire_writer_for_owner, stop_all_select, take_owned_queued_select, take_owned_select,
};
#[cfg(test)]
use transfer::ReadNow;
#[cfg(test)]
use transfer::SelectedSendVectorRejection;
#[cfg(test)]
use transfer::WriteNow;
#[cfg(test)]
use transfer::bif_ps_nif_cancel_3_selected_shim;
#[cfg(test)]
use transfer::bif_ps_nif_recv_4_selected_shim;
#[cfg(test)]
use transfer::bif_ps_nif_send_4_selected_shim;
#[cfg(test)]
use transfer::bif_ps_nif_sendto_5_selected_shim;
#[cfg(test)]
use transfer::prepare_stream_read;
#[cfg(test)]
use transfer::selected_recv_error;
#[cfg(test)]
use transfer::selected_sendmsg_vector;
#[cfg(test)]
use transfer::try_read_now;
#[cfg(test)]
use transfer::try_write_now;
use transfer::{
    AcceptNow, SelectedRecvHandle, SockIdentity, arm_queued_sendto_ready_ref,
    selected_recv_handle_arg_at, selected_sendmsg_address, selected_sendmsg_controls,
    selected_sendto_invalid_error, selected_socket_select_ref_key, try_accept_now,
};

#[cfg(test)]
thread_local! {
    /// Per-test-thread proof that a rejected contextless open never reaches
    /// the host descriptor allocation boundary.
    static HOST_SOCKET_OPEN_ATTEMPTS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}
use tokio::net::tcp::{OwnedReadHalf as TcpOwnedReadHalf, OwnedWriteHalf as TcpOwnedWriteHalf};
use tokio::net::unix::{OwnedReadHalf as UnixOwnedReadHalf, OwnedWriteHalf as UnixOwnedWriteHalf};
use tokio::net::{TcpListener, TcpStream, UdpSocket, UnixDatagram, UnixListener, UnixStream};
use tokio::task::AbortHandle;

use crate::socket_ioctl::{self, IoctlShape};

// ---------------------------------------------------------------------------
// prim_socket:cancel/3
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
#[cfg(test)]
mod tests;
