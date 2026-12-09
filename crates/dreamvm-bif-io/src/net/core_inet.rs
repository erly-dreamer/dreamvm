#![forbid(unsafe_code)]

//! `dreamvm-core-bif` host for OTP's `prim_socket` and `prim_net` NIFs, which
//! OTP's own `socket`, `net`, and `prim_socket` modules call
//! (`#![forbid(unsafe_code)]`).
//!
//! Implements the modern and classic socket/network BIF surfaces directly on
//! `BifCtx<'call>`, `CoreBifEnv`, `BifRet<'call>`, and `SharedColdResourceTable` with:
//! - Synchronous nonblocking `socket2` fast paths writing `{ok, ...}` / `ok` / `{error, Posix}`
//!   and `<= 64 B` `HeapBin` / `> 64 B` zero-copy `RefcBin` straight into `BifCtx<'call>`,
//! - `WouldBlock` answered as OTP does: the operation's select handle is armed
//!   on the socket's reactor and the caller gets `select`,
//! - Two-word `HDR_COLD_HANDLE` socket handles with lock-free drop-outside-mutex cleanup and
//!   per-socket [`CoreSocketCounters`],
//! - Explicit `TAG_OVERFLOW`, `HDR_BIG_INT`, and `MAX_*` `SystemLimit` guards before `Vec` allocs.

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::CString;
use std::io;
use std::net::{Ipv4Addr, Ipv6Addr, Shutdown, SocketAddr, SocketAddrV4, SocketAddrV6};
use std::os::fd::{AsFd, AsRawFd};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, RwLock, Weak};

use dreamvm_core_bif::yielding::{
    CoreYieldStep, CoreYieldingBif, ExcClass, raise_cold_raw, yield_core_bif,
};
use dreamvm_core_bif::{
    BIF_RAW, BifCtx, BifErr, BifRet, BifVal, CoreBifEntry, CoreBifEnv, CoreBifRegistration,
    RegionOwnerBifExt,
};
use dreamvm_core_heap::bigint::{from_i64, from_u64, to_i64_in_heap, to_u64_in_heap};
use dreamvm_core_heap::binary::{
    BinView, alloc_binary_raw, read_binary_any_offset_capped, read_binary_bytes_any_offset,
};
#[cfg(target_os = "linux")]
use dreamvm_core_heap::binary::{
    read_binary_range_any_offset_in_heap, read_whole_byte_len_in_heap,
};
use dreamvm_core_heap::cold_resources::{
    ColdHandleId, ColdKind, ColdRef, ColdResourceTable, SharedColdResourceTable,
    alloc_cold_handle_in_heap, alloc_untracked_cold_handle_in_heap, read_cold_handle_in_heap,
};
use dreamvm_core_heap::flatmap::alloc_flatmap_pairs_raw;
use dreamvm_core_heap::region::{HeapMut, RegionOwner, TurnRead};
use dreamvm_core_heap::term_cmp::{collect_map_pairs, map_get_general};
use dreamvm_core_heap::{OriginAlloc, ProcWordVec};
use dreamvm_core_word::{
    ATOM_DOWN, ATOM_FALSE, ATOM_OK, ATOM_TRUE, AtomTable, HDR_BIG_INT, HDR_FLATMAP, HDR_HAMT_NODE,
    HDR_LOCAL_REF, HDR_SUBTAG_MASK, HDR_TUPLE, NIL_RAW, RawWord, SMALL_MAX, SMALL_MIN, SPACE_YOUNG,
    TAG_BOXED, TAG_MASK, TAG_OVERFLOW, TAG_SMALL, TAG_TUPLE,
};
use socket2::{Domain, Protocol, SockAddr, Socket, Type};

use crate::net::fd_custody::{
    CustodyGuard, FdCustodyInner, FdCustodyTable, FdIdentity, FdKey, FdOpen,
};
#[cfg(unix)]
use crate::net::fd_custody::{PollTargetFd, ReactorWaker, WatchId};
#[cfg(target_os = "linux")]
use crate::net::fd_custody::{WatchRefused, add_epoll_watch_checked, delete_epoll_watch};
use crate::net::net_nif::{
    SelectedIfNamesHost, SelectedIfaddr, SelectedIfaddrsHost, SockAddrOwned, host_if_index2name,
    host_if_name2index, hostname_bytes, inet_drv_getservbyname, inet_drv_getservbyport,
    selected_getifaddrs_host, selected_hatype_name, selected_if_names_host, selected_pkttype_name,
};
use crate::net::raw_sockopt::{raw_getsockopt_into, raw_setsockopt, write_linger_ordinal};
use crate::net::socket_nif::capability::{host_protocols, host_supports_sctp_for_core};
use crate::net::socket_nif::errno::{MSG_FLAG_TABLE, io_reason};
use crate::net::socket_nif::option_tables::{
    IP_MTU_DISCOVER_MODES, IP_TOS_DSCP_CODES, IP_TOS_LEGACY_CODES, IP_TOS_PRECEDENCE_CODES,
    IPV6_MTU_DISCOVER_MODES, OPTION_LEVELS, OptAccess, OptShape, STRUCTURED_OPTIONS,
    UNIMPLEMENTED_SCTP_OPTIONS, find_plain_option_by_numbers, ip_tos_code, ip_tos_name,
};

mod ancillary;
mod ioctl;
mod name_lookup;
mod requests;

pub use name_lookup::{cbif_prim_net_getnameinfo_2, cbif_prim_net_nif_getaddrinfo_3};

use dreamvm_nif::typed_bif::{TypedDirtySchedule, run_dirty_job};
use requests::{
    CoreRequestCancel, CoreRequestKind, CoreRequestQueues, RequestBody, finish_parked_request,
    queued_request, queued_request_parking, raise_invalid_state,
};

pub use ioctl::{
    cbif_prim_socket_nif_ioctl_2, cbif_prim_socket_nif_ioctl_3, cbif_prim_socket_nif_ioctl_4,
};

/// Hard cap on decoded network payload / iovec byte size (`64 MiB`).
pub const MAX_INET_IO_BYTES: usize = 64 * 1024 * 1024;
/// Hard cap on list / iovec elements (`1 M`).
pub const MAX_INET_LIST_ELEMS: usize = 1024 * 1024;
/// Hard cap on nested iovec / charlist recursion depth.
pub const MAX_INET_TERM_DEPTH: usize = 256;
/// Default read buffer chunk when `recv(Sock, 0, ...)` requests all available bytes (`64 KiB`).
pub const DEFAULT_RECV_CHUNK_BYTES: usize = 64 * 1024;
/// Messages one `sendmmsg` call decodes and submits (OTP's `ESOCK_MMSG_MAX`,
/// equal to Linux's `UIO_MAXIOV` batch cap).
const SENDMMSG_BATCH_MAX: usize = 1024;
/// `IOV_MAX` when the host cannot report it (Linux's `UIO_MAXIOV`).
const IOV_MAX_FALLBACK: usize = 1024;
/// Data and control bytes one `recvmmsg` call may reserve across its batch
/// (`256 MiB`): room for 1024 maximum-size UDP datagrams with their control
/// buffers.
const RECVMMSG_BACKING_MAX: usize = 4 * MAX_INET_IO_BYTES;

/// The readiness a waiting operation needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoreIoInterest {
    /// Wait for socket readability (`EPOLLIN`).
    Read,
    /// Wait for socket writability (`EPOLLOUT`).
    Write,
    /// Wait for either readiness direction.
    ReadWrite,
}

/// The kind of socket operation that waits for readiness.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoreIoOp {
    /// `prim_socket:nif_accept/2`
    Accept,
    /// `prim_socket:nif_connect/3`
    Connect,
    /// `prim_socket:nif_recv/4`
    Recv,
    /// `prim_socket:nif_recvfrom/4`, `nif_recvmsg/5`, and `nif_recvmmsg/6`
    RecvFrom,
    /// `prim_socket:nif_send/4` and `nif_sendv/3`
    Send,
    /// `prim_socket:nif_sendfile/4,5`
    SendFile,
    /// `prim_socket:nif_sendto/5`, `nif_sendmsg/5`, and `nif_sendmmsg/4`
    SendTo,
}

thread_local! {
    static THREAD_SOCKET_REGISTRY: RefCell<Option<Arc<CoreSocketRegistry>>> = const { RefCell::new(None) };
}

static GLOBAL_SOCKET_REGISTRY: LazyLock<Arc<CoreSocketRegistry>> =
    LazyLock::new(|| Arc::new(CoreSocketRegistry::new()));

/// Installs or clears the thread-local [`CoreSocketRegistry`] on a scheduler worker thread.
pub fn set_thread_core_socket_registry(registry: Option<Arc<CoreSocketRegistry>>) {
    THREAD_SOCKET_REGISTRY.with(|cell| {
        *cell.borrow_mut() = registry;
    });
}

/// Temporarily binds `registry` on the current thread for the duration of `f`.
pub fn with_core_socket_registry<R>(registry: Arc<CoreSocketRegistry>, f: impl FnOnce() -> R) -> R {
    let prev = THREAD_SOCKET_REGISTRY.with(|cell| cell.borrow_mut().replace(registry));
    struct ResetGuard(Option<Arc<CoreSocketRegistry>>);
    impl Drop for ResetGuard {
        fn drop(&mut self) {
            let prev = self.0.take();
            THREAD_SOCKET_REGISTRY.with(|cell| {
                *cell.borrow_mut() = prev;
            });
        }
    }
    let _guard = ResetGuard(prev);
    f()
}

/// Returns the active [`CoreSocketRegistry`] for `ctx`, preferring an explicit per-VM
/// `BifCtx::socket_subsystem` handle before falling back to scheduler-thread or default state.
#[inline]
#[must_use]
pub fn socket_registry_from_ctx(ctx: &BifCtx<'_>) -> Arc<CoreSocketRegistry> {
    if let Some(sub) = ctx.socket_subsystem.as_ref()
        && let Ok(reg) = Arc::downcast::<CoreSocketRegistry>(Arc::clone(sub))
    {
        return reg;
    }
    current_core_socket_registry()
}

/// Returns the active [`CoreSocketRegistry`] for `env`.
#[inline]
#[must_use]
pub fn socket_registry_from_env(env: &CoreBifEnv<'_, '_, '_>) -> Arc<CoreSocketRegistry> {
    socket_registry_from_ctx(env.ctx)
}

/// Where a registry's notifications go. Its sockets refer to it weakly, since
/// it owns the table that holds them.
struct NotificationSink {
    callback: RwLock<Option<CoreSocketSignalSink>>,
    table: SharedColdResourceTable,
    closed_count: Arc<AtomicU64>,
}

impl NotificationSink {
    /// A closed socket described by `info`. It stands in for one whose handles
    /// are all gone, in the `'DOWN'` that reports this.
    fn closed_socket(&self, info: ClosedCoreSocketInfo) -> ColdRef {
        self.closed_count.fetch_add(1, Ordering::Relaxed);
        self.table.alloc_resource_immediate_drop(CoreSocketSlot {
            state: RwLock::new(CoreSocketSlotState::Closed(Box::new(info))),
            closed_count: Arc::clone(&self.closed_count),
        })
    }
}

/// Sends `notes` to `sink`'s callback, which runs without the lock.
fn emit_to(sink: &NotificationSink, notes: &[CoreSocketNotification]) {
    if notes.is_empty() {
        return;
    }
    let callback = sink
        .callback
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let Some(callback) = callback else {
        return;
    };
    for &note in notes {
        if match note {
            CoreSocketNotification::Select { target_pid, .. }
            | CoreSocketNotification::Abort { target_pid, .. }
            | CoreSocketNotification::Down { target_pid, .. } => target_pid != RawWord::NIL,
            CoreSocketNotification::Registry { .. } => true,
        } {
            callback(note);
        }
    }
}

/// The `'DOWN'` notes for the `monitors` taken from the closed socket `sock`.
fn down_notes(
    monitors: Vec<(RawWord, u64)>,
    sock: ColdHandleId,
    reason: &'static str,
) -> impl Iterator<Item = CoreSocketNotification> {
    monitors
        .into_iter()
        .map(move |(target_pid, mon_ref)| CoreSocketNotification::Down {
            target_pid,
            mon_ref,
            sock,
            reason,
        })
}

/// What [`CoreSocketRegistry::monitor_socket`] found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CoreSocketMonitor {
    /// The socket is open, and its `'DOWN'` follows when it closes.
    Attached,
    /// The socket is closed already. Nothing follows.
    Closed,
    /// The handle is no socket of this registry.
    NotASocket,
}

/// Returns the active [`CoreSocketRegistry`] for the current thread or fallback default.
#[must_use]
pub fn current_core_socket_registry() -> Arc<CoreSocketRegistry> {
    if let Some(tls) = THREAD_SOCKET_REGISTRY.with(|cell| cell.borrow().clone()) {
        return tls;
    }
    Arc::clone(&GLOBAL_SOCKET_REGISTRY)
}

/// Per-socket traffic counters behind the `counters` map of `socket:info/1`,
/// counted where OTP's Unix backend counts them.
///
/// A send packet is one logical send: the bytes of a call that had to wait
/// for readiness part way through count toward the packet the next call
/// completes (OTP's `writePkgMaxCnt`). A receive call's bytes are measured
/// against `read_pkg_max` on their own, and only a call that completes the
/// receive counts a packet.
#[derive(Debug, Default)]
pub struct CoreSocketCounters {
    read_byte: AtomicU64,
    read_fails: AtomicU64,
    read_pkg: AtomicU64,
    read_pkg_max: AtomicU64,
    read_tries: AtomicU64,
    write_byte: AtomicU64,
    write_fails: AtomicU64,
    write_pkg: AtomicU64,
    write_pkg_max: AtomicU64,
    write_tries: AtomicU64,
    /// Sends that had to wait for readiness.
    write_waits: AtomicU64,
    acc_success: AtomicU64,
    acc_fails: AtomicU64,
    acc_tries: AtomicU64,
    /// Accepts woken for a connection that was gone again.
    acc_waits: AtomicU64,
    /// Bytes already sent for the send packet still in progress.
    write_pkg_partial: AtomicU64,
    /// Allocated once the socket has tried a sendfile, which `socket:info/1`
    /// then lists alongside the others. A sendfile counts only here.
    sendfile: std::sync::OnceLock<Box<SendfileCounters>>,
}

/// The `sendfile*` counters of `socket:info/1`, counted where OTP's Unix
/// backend counts them.
#[derive(Debug, Default)]
struct SendfileCounters {
    /// Calls that transfer file data (`sendfile`).
    calls: AtomicU64,
    byte: AtomicU64,
    fails: AtomicU64,
    /// The most bytes one transfer has sent, across its continuations.
    max: AtomicU64,
    /// Calls that transferred at least one byte.
    pkg: AtomicU64,
    /// The most bytes one `nif_sendfile` call has sent.
    pkg_max: AtomicU64,
    /// Transfers started.
    tries: AtomicU64,
    /// Transfers that waited for the socket to become writable.
    waits: AtomicU64,
    /// Bytes the current transfer has sent so far.
    transfer_bytes: AtomicU64,
}

impl SendfileCounters {
    fn started(&self) {
        bump(&self.tries);
        self.transfer_bytes.store(0, Ordering::Relaxed);
    }

    /// One transfer call that moved `bytes`, `call_bytes` of them so far in
    /// this `nif_sendfile` call.
    fn called(&self, bytes: usize, call_bytes: usize) {
        bump(&self.calls);
        if bytes == 0 {
            return;
        }
        bump(&self.pkg);
        self.byte.fetch_add(bytes as u64, Ordering::Relaxed);
        raise_max(&self.pkg_max, call_bytes as u64);
        let transfer = self
            .transfer_bytes
            .fetch_add(bytes as u64, Ordering::Relaxed)
            + bytes as u64;
        raise_max(&self.max, transfer);
    }

    fn snapshot(&self) -> SendfileCountersSnapshot {
        let load = |counter: &AtomicU64| counter.load(Ordering::Relaxed);
        SendfileCountersSnapshot {
            calls: load(&self.calls),
            byte: load(&self.byte),
            fails: load(&self.fails),
            max: load(&self.max),
            pkg: load(&self.pkg),
            pkg_max: load(&self.pkg_max),
            tries: load(&self.tries),
            waits: load(&self.waits),
        }
    }
}

fn bump(counter: &AtomicU64) {
    counter.fetch_add(1, Ordering::Relaxed);
}

/// Raises `max` to `size`; only a new maximum stores.
fn raise_max(max: &AtomicU64, size: u64) {
    if size > max.load(Ordering::Relaxed) {
        max.fetch_max(size, Ordering::Relaxed);
    }
}

impl CoreSocketCounters {
    fn read_tried(&self) {
        bump(&self.read_tries);
    }

    fn read_failed(&self) {
        bump(&self.read_fails);
    }

    /// `bytes` of a receive that continues after waiting for readiness
    /// (OTP `recv_check_partial`).
    fn read_partial(&self, bytes: usize) {
        self.read_byte.fetch_add(bytes as u64, Ordering::Relaxed);
        raise_max(&self.read_pkg_max, bytes as u64);
    }

    /// `bytes` of full buffers a zero-length stream receive read before it
    /// failed. OTP credits each full buffer (`recv_check_full_maybe_done`) and
    /// folds none into the packet maximum.
    fn read_buffered(&self, bytes: usize) {
        self.read_byte.fetch_add(bytes as u64, Ordering::Relaxed);
    }

    /// The `bytes` of a call that completes a receive.
    fn read_done(&self, bytes: usize) {
        self.read_partial(bytes);
        bump(&self.read_pkg);
    }

    fn write_tried(&self) {
        bump(&self.write_tries);
    }

    fn write_failed(&self) {
        bump(&self.write_fails);
    }

    /// `bytes` of a send that continues after waiting for readiness.
    fn write_partial(&self, bytes: usize) {
        self.write_byte.fetch_add(bytes as u64, Ordering::Relaxed);
        self.write_pkg_partial
            .fetch_add(bytes as u64, Ordering::Relaxed);
    }

    /// The final `bytes` of a completed send. Only a packet that waited has
    /// partial bytes, so a steady stream adds no atomic writes here.
    fn write_done(&self, bytes: usize) {
        self.write_byte.fetch_add(bytes as u64, Ordering::Relaxed);
        bump(&self.write_pkg);
        let mut size = bytes as u64;
        if self.write_pkg_partial.load(Ordering::Relaxed) != 0 {
            size += self.write_pkg_partial.swap(0, Ordering::Relaxed);
        }
        raise_max(&self.write_pkg_max, size);
    }

    /// One `accept` call and whether it produced a connection, failed, or
    /// (neither) found none pending.
    fn accept_tried(&self, outcome: Option<bool>) {
        bump(&self.acc_tries);
        match outcome {
            Some(true) => bump(&self.acc_success),
            Some(false) => bump(&self.acc_fails),
            None => {}
        }
    }

    /// An operation of `op`'s kind that now waits for readiness. Like OTP's
    /// Unix backend, only sends count here: `read_waits` stays zero, and an
    /// accept counts in `acc_waits` only when a woken accept finds no
    /// connection after all.
    fn waited(&self, op: CoreIoOp) {
        match op {
            CoreIoOp::Send | CoreIoOp::SendTo => bump(&self.write_waits),
            CoreIoOp::SendFile => bump(&self.sendfile().waits),
            CoreIoOp::Accept | CoreIoOp::Connect | CoreIoOp::Recv | CoreIoOp::RecvFrom => {}
        }
    }

    /// The sendfile counters, which from now on `socket:info/1` lists.
    fn sendfile(&self) -> &SendfileCounters {
        self.sendfile.get_or_init(Box::default)
    }

    /// A sendfile that failed, before or during its transfer.
    fn sendfile_failed(&self) {
        bump(&self.sendfile().fails);
    }

    fn accept_rewaited(&self) {
        bump(&self.acc_waits);
    }

    fn snapshot(&self) -> CoreSocketCountersSnapshot {
        let load = |counter: &AtomicU64| counter.load(Ordering::Relaxed);
        CoreSocketCountersSnapshot {
            read_byte: load(&self.read_byte),
            read_fails: load(&self.read_fails),
            read_pkg: load(&self.read_pkg),
            read_pkg_max: load(&self.read_pkg_max),
            read_tries: load(&self.read_tries),
            write_byte: load(&self.write_byte),
            write_fails: load(&self.write_fails),
            write_pkg: load(&self.write_pkg),
            write_pkg_max: load(&self.write_pkg_max),
            write_tries: load(&self.write_tries),
            write_waits: load(&self.write_waits),
            acc_success: load(&self.acc_success),
            acc_fails: load(&self.acc_fails),
            acc_tries: load(&self.acc_tries),
            acc_waits: load(&self.acc_waits),
            sendfile: self.sendfile.get().map(|counters| counters.snapshot()),
        }
    }
}

/// A copy of the sendfile counters of [`CoreSocketCounters`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct SendfileCountersSnapshot {
    calls: u64,
    byte: u64,
    fails: u64,
    max: u64,
    pkg: u64,
    pkg_max: u64,
    tries: u64,
    waits: u64,
}

impl SendfileCountersSnapshot {
    /// Each counter with its `socket:info/1` key.
    #[must_use]
    pub(crate) fn named(&self) -> [(&'static str, u64); 8] {
        [
            ("sendfile", self.calls),
            ("sendfile_byte", self.byte),
            ("sendfile_fails", self.fails),
            ("sendfile_max", self.max),
            ("sendfile_pkg", self.pkg),
            ("sendfile_pkg_max", self.pkg_max),
            ("sendfile_tries", self.tries),
            ("sendfile_waits", self.waits),
        ]
    }
}

/// A copy of [`CoreSocketCounters`]; fields are named after their
/// `socket:info/1` counter keys.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CoreSocketCountersSnapshot {
    pub(crate) read_byte: u64,
    pub(crate) read_fails: u64,
    pub(crate) read_pkg: u64,
    pub(crate) read_pkg_max: u64,
    pub(crate) read_tries: u64,
    pub(crate) write_byte: u64,
    pub(crate) write_fails: u64,
    pub(crate) write_pkg: u64,
    pub(crate) write_pkg_max: u64,
    pub(crate) write_tries: u64,
    pub(crate) write_waits: u64,
    pub(crate) acc_success: u64,
    pub(crate) acc_fails: u64,
    pub(crate) acc_tries: u64,
    pub(crate) acc_waits: u64,
    /// The sendfile counters, once the socket has tried a sendfile.
    pub(crate) sendfile: Option<SendfileCountersSnapshot>,
}

impl CoreSocketCountersSnapshot {
    /// Each counter with its `socket:info/1` key.
    #[must_use]
    pub fn named(&self) -> [(&'static str, u64); 16] {
        [
            ("read_byte", self.read_byte),
            ("read_fails", self.read_fails),
            ("read_pkg", self.read_pkg),
            ("read_pkg_max", self.read_pkg_max),
            ("read_tries", self.read_tries),
            // OTP's Unix backend never counts read waits.
            ("read_waits", 0),
            ("write_byte", self.write_byte),
            ("write_fails", self.write_fails),
            ("write_pkg", self.write_pkg),
            ("write_pkg_max", self.write_pkg_max),
            ("write_tries", self.write_tries),
            ("write_waits", self.write_waits),
            ("acc_success", self.acc_success),
            ("acc_fails", self.acc_fails),
            ("acc_tries", self.acc_tries),
            ("acc_waits", self.acc_waits),
        ]
    }
}

/// What cancelling a pending operation did: `ok`, `select_sent`, or
/// `not_found` in OTP's cancel NIF.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CoreCancel {
    /// The operation stopped before its readiness message was sent.
    Cancelled,
    /// The caller's current operation had already been told it is ready.
    SelectSent,
    /// The caller has no such operation in progress.
    NotFound,
}

/// Asynchronous OTP 29 `socket` message emitted strictly outside all socket/registry locks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoreSocketNotification {
    /// `{'$socket', {'$socket', SockHandle}, select, SelectRef}`
    Select {
        /// Waiting process PID.
        target_pid: RawWord,
        /// Socket `HDR_COLD_HANDLE` identity.
        sock: ColdHandleId,
        /// `HDR_LOCAL_REF` 64-bit ID passed to `nif_recv` / `nif_accept` / `nif_send` / `nif_connect`.
        select_ref: u64,
    },
    /// `{'$socket', {'$socket', SockHandle}, abort, {SelectRef, ReasonAtom}}`
    Abort {
        /// Waiting process PID.
        target_pid: RawWord,
        /// Socket `HDR_COLD_HANDLE` identity.
        sock: ColdHandleId,
        /// `HDR_LOCAL_REF` 64-bit ID being aborted.
        select_ref: u64,
        /// Reason atom name (e.g. `"closed"`).
        reason: &'static str,
    },
    /// `{'DOWN', MonRef, socket, {'$socket', SockHandle}, ReasonAtom}`
    Down {
        /// Monitoring process PID.
        target_pid: RawWord,
        /// Monitor `HDR_LOCAL_REF` 64-bit ID.
        mon_ref: u64,
        /// Monitored socket `HDR_COLD_HANDLE` identity.
        sock: ColdHandleId,
        /// Close reason atom name (`"normal"`, `"closed"`).
        reason: &'static str,
    },
    /// `{'$socket', add | del, {'$socket', SockHandle}}` sent to registered `socket_registry`.
    Registry {
        /// Whether adding (`true` -> `add`) or deleting (`false` -> `del`) in `socket_registry`.
        add: bool,
        /// Socket `HDR_COLD_HANDLE` identity.
        sock: ColdHandleId,
        /// Originating process PID (`RawWord::NIL` during owner-exit cleanup).
        from_pid: RawWord,
    },
}

/// Callback invoked outside all [`CoreSocketRegistry`] / [`CoreSocketResource`] locks
/// whenever a socket emits a `select`, `abort`, or `'DOWN'` notification.
pub type CoreSocketSignalSink = Arc<dyn Fn(CoreSocketNotification) + Send + Sync>;

/// Reports whether a local process identifier names a live process.
pub type CoreProcessLiveness = Arc<dyn Fn(RawWord) -> bool + Send + Sync>;

/// Duplicates the descriptor of an open raw file named by its handle, for
/// `socket:sendfile`. OTP: the `prim_file` dynamic `dup` resource call.
pub type CoreFileDescriptorSource =
    Arc<dyn Fn(ColdHandleId) -> Option<std::os::fd::OwnedFd> + Send + Sync>;

/// Selects an OS descriptor or shared immutable archive bytes for `socket:sendfile`.
pub type CoreSendfileSourceLookup = dreamvm_resources::SendfileSourceLookup;

fn alloc_local_ref_in_heap(heap: &mut HeapMut<'_>, ref_id: u64) -> RawWord {
    let words = [RawWord::local_ref_header(), RawWord(ref_id)];
    let top = heap.young_top;
    if let Some(end) = top.checked_add(2)
        && let Some(dst) = heap.young.get_mut(top..end)
    {
        dst.copy_from_slice(&words);
        heap.young_top = end;
        return RawWord::direct(TAG_BOXED, SPACE_YOUNG, top);
    }
    let ov = heap.overflow_mut();
    let idx = ov.words.len();
    ov.words.extend_from_slice(&words);
    RawWord::overflow_ref(TAG_BOXED, idx)
}

/// The `{'$socket', SockHandle}` of `sock`.
fn alloc_socket_term(
    ctx: &mut BifCtx<'_>,
    dollar_socket: RawWord,
    table: &SharedColdResourceTable,
    sock: ColdHandleId,
) -> RawWord {
    let handle_w = match table.custody(sock) {
        Some(cold) => alloc_cold_handle_in_heap(&mut ctx.heap, &cold),
        None => alloc_untracked_cold_handle_in_heap(&mut ctx.heap, sock),
    };
    alloc_tuple2_raw(ctx, dollar_socket, handle_w)
}

/// Builds the `{'$socket', SockHandle}` of `sock` on `owner`, as
/// [`build_socket_notification_on_owner`] does for a message.
pub fn build_socket_term_on_owner(
    owner: &mut RegionOwner,
    atoms: &AtomTable,
    table: &SharedColdResourceTable,
    sock: ColdHandleId,
) -> RawWord {
    let dollar_socket = RawWord::atom(atoms.intern("$socket"));
    let built = owner.with_bif_ctx(|ctx| alloc_socket_term(ctx, dollar_socket, table, sock));
    let Some((mut root, ov)) = built else {
        return RawWord::NIL;
    };
    if let Some(ov) = ov.as_ref() {
        owner.collect_full(core::slice::from_mut(&mut root), Some(ov), false);
    }
    root
}

/// Materializes a [`CoreSocketNotification`] onto `owner` (`SPACE_YOUNG`) with real boxed
/// `HDR_COLD_HANDLE` and `HDR_LOCAL_REF` words, ready for `DetachedTerm::from_owner` (`ProcessSlab`).
/// `table` is the socket registry's [`CoreSocketRegistry::cold_table`]: the message keeps a live
/// socket alive, as OTP's notification term references the socket resource.
pub fn build_socket_notification_on_owner(
    owner: &mut RegionOwner,
    atoms: &AtomTable,
    table: &SharedColdResourceTable,
    note: CoreSocketNotification,
) -> RawWord {
    let Some((mut root, ov)) = owner.with_bif_ctx(|ctx| {
        let dollar_socket = RawWord::atom(atoms.intern("$socket"));
        let sock_id = match note {
            CoreSocketNotification::Select { sock, .. }
            | CoreSocketNotification::Abort { sock, .. }
            | CoreSocketNotification::Down { sock, .. }
            | CoreSocketNotification::Registry { sock, .. } => sock,
        };
        let sock_tup = alloc_socket_term(ctx, dollar_socket, table, sock_id);
        match note {
            CoreSocketNotification::Select { select_ref, .. } => {
                let ref_w = alloc_local_ref_in_heap(&mut ctx.heap, select_ref);
                let sel_atom = RawWord::atom(atoms.intern("select"));
                alloc_tuple4_raw(ctx, dollar_socket, sock_tup, sel_atom, ref_w)
            }
            CoreSocketNotification::Abort {
                select_ref, reason, ..
            } => {
                let ref_w = alloc_local_ref_in_heap(&mut ctx.heap, select_ref);
                let reason_w = RawWord::atom(atoms.intern(reason));
                let info_tup = alloc_tuple2_raw(ctx, ref_w, reason_w);
                let abort_atom = RawWord::atom(atoms.intern("abort"));
                alloc_tuple4_raw(ctx, dollar_socket, sock_tup, abort_atom, info_tup)
            }
            CoreSocketNotification::Down {
                mon_ref, reason, ..
            } => {
                let ref_w = alloc_local_ref_in_heap(&mut ctx.heap, mon_ref);
                let down_atom = RawWord::atom(ATOM_DOWN);
                let socket_atom = RawWord::atom(atoms.intern("socket"));
                let reason_w = RawWord::atom(atoms.intern(reason));
                let elems = [
                    ctx.brand_raw(down_atom),
                    ctx.brand_raw(ref_w),
                    ctx.brand_raw(socket_atom),
                    ctx.brand_raw(sock_tup),
                    ctx.brand_raw(reason_w),
                ];
                ctx.tuple(&elems).raw(BIF_RAW)
            }
            CoreSocketNotification::Registry { add, .. } => {
                let action_atom = RawWord::atom(atoms.intern(if add { "add" } else { "del" }));
                let elems = [
                    ctx.brand_raw(dollar_socket),
                    ctx.brand_raw(action_atom),
                    ctx.brand_raw(sock_tup),
                ];
                ctx.tuple(&elems).raw(BIF_RAW)
            }
        }
    }) else {
        return RawWord::NIL;
    };
    if let Some(ov_ref) = ov.as_ref() {
        owner.collect_full(core::slice::from_mut(&mut root), Some(ov_ref), false);
    }
    root
}

// OTP `prim_socket_int.h` descriptor state bits, in `esock_socket_info_state` order.
const ESOCK_STATE_BOUND: u16 = 0x0001;
const ESOCK_STATE_LISTENING: u16 = 0x0002;
const ESOCK_STATE_ACCEPTING: u16 = 0x0004;
const ESOCK_STATE_CONNECTING: u16 = 0x0010;
const ESOCK_STATE_CONNECTED: u16 = 0x0020;
const ESOCK_STATE_SELECTED: u16 = 0x0100;
const ESOCK_STATE_CLOSING: u16 = 0x0200;
const ESOCK_STATE_CLOSED: u16 = 0x0400;
const ESOCK_STATE_NAMES: [(u16, &str); 8] = [
    (ESOCK_STATE_BOUND, "bound"),
    (ESOCK_STATE_LISTENING, "listening"),
    (ESOCK_STATE_ACCEPTING, "accepting"),
    (ESOCK_STATE_CONNECTING, "connecting"),
    (ESOCK_STATE_CONNECTED, "connected"),
    (ESOCK_STATE_SELECTED, "selected"),
    (ESOCK_STATE_CLOSING, "closing"),
    (ESOCK_STATE_CLOSED, "closed"),
];

#[derive(Debug, Clone, Copy)]
struct CorePendingSelect {
    caller_pid: RawWord,
    interest: CoreIoInterest,
    select_ref: u64,
}

#[derive(Clone, Copy)]
enum CoreSocketRcvBuf {
    Single(i64),
    Multi { count: i64, size: i64 },
}

impl Default for CoreSocketRcvBuf {
    fn default() -> Self {
        Self::Single(8192)
    }
}

impl CoreSocketRcvBuf {
    /// The buffers and bytes per buffer a zero-length receive reads, bounded
    /// like an explicit request: each buffer and all of them together hold at
    /// most [`MAX_INET_IO_BYTES`], in at most 1024 buffers.
    fn plan(self) -> (usize, usize) {
        let (count, size) = match self {
            Self::Single(size) => (1, size),
            Self::Multi { count, size } => (count, size),
        };
        let size = usize::try_from(size)
            .unwrap_or(DEFAULT_RECV_CHUNK_BYTES)
            .clamp(1, MAX_INET_IO_BYTES);
        let count = usize::try_from(count)
            .unwrap_or(1)
            .clamp(1, (MAX_INET_IO_BYTES / size).min(1024));
        (count, size)
    }
}

struct CoreSocketOtpOpts {
    debug: bool,
    iow: bool,
    rcvbuf: CoreSocketRcvBuf,
    rcvctrlbuf: i64,
    sndctrlbuf: i64,
    use_registry: bool,
    select_read: bool,
    meta: Option<dreamvm_core_heap::ets_full::DetachedRow>,
}

impl Default for CoreSocketOtpOpts {
    fn default() -> Self {
        Self {
            debug: false,
            iow: false,
            rcvbuf: CoreSocketRcvBuf::Single(8192),
            rcvctrlbuf: 1024,
            sndctrlbuf: 1024,
            use_registry: true,
            select_read: false,
            meta: None,
        }
    }
}

/// Descriptor backing for [`CoreSocketResource`].
///
/// Owned handles (`socket:open/3,4`, `accept`, and `socket:open/2` with
/// `dup => true`) hold a [`socket2::Socket`] with exclusive close authority.
/// Unowned handles (`socket:open/2` with `dup => false`) store the raw integer
/// ordinal and its identity so closing or dropping the handle never closes the caller's
/// descriptor and concurrent caller closes never violate Rust's `OwnedFd` or
/// `BorrowedFd` I/O-safety invariants.
enum CoreSocketBacking {
    Owned(Socket),
    Unowned(i32, Option<FdIdentity>),
}

impl CoreSocketBacking {
    fn as_raw_fd(&self) -> i32 {
        match self {
            Self::Owned(sock) => sock.as_raw_fd(),
            Self::Unowned(fd, _) => *fd,
        }
    }

    /// Keep a verified duplicate alive for the duration of a borrowed socket syscall.
    fn with_fd<T>(&self, op: impl FnOnce(i32) -> io::Result<T>) -> io::Result<T> {
        match self {
            Self::Owned(sock) => op(sock.as_raw_fd()),
            Self::Unowned(..) => {
                let dup = self.duplicate()?;
                op(dup.as_raw_fd())
            }
        }
    }

    fn bind(&self, sa: &SockAddr) -> io::Result<()> {
        match self {
            Self::Owned(sock) => sock.bind(sa),
            Self::Unowned(..) => self.with_fd(|fd| crate::net::raw_sockopt::bind_ordinal(fd, sa)),
        }
    }

    fn listen(&self, backlog: i32) -> io::Result<()> {
        match self {
            Self::Owned(sock) => sock.listen(backlog),
            Self::Unowned(..) => {
                self.with_fd(|fd| crate::net::raw_sockopt::listen_ordinal(fd, backlog))
            }
        }
    }

    fn accept(&self) -> io::Result<Socket> {
        match self {
            Self::Owned(sock) => sock.accept().map(|(conn, _)| conn),
            Self::Unowned(..) => self.with_fd(crate::net::raw_sockopt::accept_ordinal),
        }
    }

    fn connect(&self, sa: &SockAddr) -> io::Result<()> {
        match self {
            Self::Owned(sock) => sock.connect(sa),
            Self::Unowned(..) => {
                self.with_fd(|fd| crate::net::raw_sockopt::connect_ordinal(fd, sa))
            }
        }
    }

    fn take_error(&self) -> io::Result<Option<io::Error>> {
        match self {
            Self::Owned(sock) => sock.take_error(),
            Self::Unowned(..) => self.with_fd(crate::net::raw_sockopt::take_error_ordinal),
        }
    }

    fn send(&self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Self::Owned(sock) => sock.send(buf),
            Self::Unowned(..) => {
                self.with_fd(|fd| crate::net::raw_sockopt::send_ordinal(fd, buf, 0))
            }
        }
    }

    fn send_with_flags(&self, buf: &[u8], flags: i32) -> io::Result<usize> {
        match self {
            Self::Owned(sock) => sock.send_with_flags(buf, flags),
            Self::Unowned(..) => {
                self.with_fd(|fd| crate::net::raw_sockopt::send_ordinal(fd, buf, flags))
            }
        }
    }

    fn send_vectored(&self, slices: &[io::IoSlice<'_>]) -> io::Result<usize> {
        match self {
            Self::Owned(sock) => sock.send_vectored(slices),
            Self::Unowned(..) => {
                self.with_fd(|fd| crate::net::raw_sockopt::send_vectored_ordinal(fd, slices))
            }
        }
    }

    fn send_to_with_flags(&self, buf: &[u8], sa: &SockAddr, flags: i32) -> io::Result<usize> {
        match self {
            Self::Owned(sock) => sock.send_to_with_flags(buf, sa, flags),
            Self::Unowned(..) => {
                self.with_fd(|fd| crate::net::raw_sockopt::sendto_ordinal(fd, buf, sa, flags))
            }
        }
    }

    fn shutdown(&self, how: Shutdown) -> io::Result<()> {
        match self {
            Self::Owned(sock) => sock.shutdown(how),
            Self::Unowned(..) => {
                self.with_fd(|fd| crate::net::raw_sockopt::shutdown_ordinal(fd, how))
            }
        }
    }

    fn local_addr(&self) -> io::Result<SockAddr> {
        match self {
            Self::Owned(sock) => sock.local_addr(),
            Self::Unowned(..) => self.with_fd(crate::net::raw_sockopt::local_sockaddr_ordinal),
        }
    }

    fn peer_addr(&self) -> io::Result<SockAddr> {
        match self {
            Self::Owned(sock) => sock.peer_addr(),
            Self::Unowned(..) => self.with_fd(crate::net::raw_sockopt::peer_sockaddr_ordinal),
        }
    }

    fn setsockopt(&self, level: i32, optname: i32, val: &[u8]) -> io::Result<()> {
        match self {
            Self::Owned(sock) => raw_setsockopt(sock.as_fd(), level, optname, val),
            Self::Unowned(..) => self.with_fd(|fd| {
                crate::net::raw_sockopt::raw_setsockopt_ordinal(fd, level, optname, val)
            }),
        }
    }

    /// `getsockopt(2)` with no value buffer, as OTP's zero-size native get.
    fn getsockopt_probe(&self, level: i32, optname: i32) -> io::Result<()> {
        self.with_fd(|fd| crate::net::raw_sockopt::raw_getsockopt_probe_ordinal(fd, level, optname))
    }

    fn getsockopt_into(&self, level: i32, optname: i32, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Owned(sock) => raw_getsockopt_into(sock.as_fd(), level, optname, buf),
            Self::Unowned(..) => self.with_fd(|fd| {
                crate::net::raw_sockopt::raw_getsockopt_into_ordinal(fd, level, optname, buf)
            }),
        }
    }

    /// A descriptor of its own for the socket, for a dirty job to use
    /// without the socket's lock.
    fn duplicate(&self) -> io::Result<std::os::fd::OwnedFd> {
        match self {
            Self::Owned(sock) => sock.try_clone().map(std::os::fd::OwnedFd::from),
            Self::Unowned(fd, origin) => {
                let dup = crate::net::raw_sockopt::duplicate_descriptor(*fd)?;
                #[cfg(unix)]
                if origin.is_some_and(|id| {
                    crate::net::raw_sockopt::fd_inode_identity(dup.as_raw_fd()).ok() == Some(id)
                }) {
                    return Ok(dup);
                }
                #[cfg(not(unix))]
                let _ = (dup, origin);
                Err(io::Error::from_raw_os_error(libc::EBADF))
            }
        }
    }
}

struct CoreSocketInit {
    domain: i32,
    socktype: i32,
    protocol: i32,
    owner_pid: RawWord,
    from_fd: Option<CoreSocketFromFd>,
    otp_opts: CoreSocketOtpOpts,
    connected: bool,
}

#[cfg(test)]
const OPEN_BEFORE_PROBE: u8 = 1;
#[cfg(test)]
const OPEN_AFTER_PROBE: u8 = 2;

/// The handles with a pending select, the only ones the reactor polls, as
/// OTP's `check_io` knows only selected descriptors. The reactor therefore
/// never holds an idle socket, so its lifetime does not depend on the
/// reactor's timing.
#[derive(Clone)]
struct ArmedSockets {
    custody: Arc<FdCustodyTable>,
    /// Where a test can hold an open before it probes the descriptor.
    #[cfg(test)]
    open_pause: Arc<PausePoint>,
    /// Makes the next open pause at `open_pause`: `OPEN_BEFORE_PROBE` or
    /// `OPEN_AFTER_PROBE`.
    #[cfg(test)]
    hold_next_open: Arc<std::sync::atomic::AtomicU8>,
    /// Descriptor identity probes made by opens.
    #[cfg(test)]
    probes: Arc<AtomicU64>,
}

impl ArmedSockets {
    fn new(custody: Arc<FdCustodyTable>) -> Self {
        Self {
            custody,
            #[cfg(test)]
            open_pause: Arc::default(),
            #[cfg(test)]
            hold_next_open: Arc::default(),
            #[cfg(test)]
            probes: Arc::default(),
        }
    }

    /// Locks the ownership state. A socket's `control` lock, when also held,
    /// is always taken first.
    fn lock(&self) -> CustodyGuard<'_> {
        self.custody.lock()
    }

    /// Holds the open that has asked for `stage` until the test releases
    /// `open_pause`.
    #[cfg(test)]
    fn pause_open(&self, stage: u8) {
        if self
            .hold_next_open
            .compare_exchange(stage, 0, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
        {
            self.open_pause.arrivals.fetch_add(1, Ordering::SeqCst);
            drop(
                self.open_pause
                    .gate
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner),
            );
        }
    }

    /// The handles that own a descriptor.
    #[cfg(test)]
    fn ids(&self) -> Vec<ColdHandleId> {
        let owners = self.lock().nif_owners();
        owners.into_iter().map(|(_, id, _)| id).collect()
    }
}

const INTEREST_READ: u8 = 1 << 0;
const INTEREST_WRITE: u8 = 1 << 1;

const TLS_RECV_BUF_LEN: usize = 65_536;

thread_local! {
    static TLS_RECV_BUF: std::cell::RefCell<Box<[u8; TLS_RECV_BUF_LEN]>> =
        std::cell::RefCell::new(
            vec![0u8; TLS_RECV_BUF_LEN]
                .into_boxed_slice()
                .try_into()
                .expect("TLS_RECV_BUF_LEN box"),
        );
}

/// Compact inline set of up to 4 socket handles per PID before spilling to a `Vec`.
#[derive(Debug)]
enum PidSocketHandles {
    Inline { len: u8, items: [ColdHandleId; 4] },
    Heap(Vec<ColdHandleId>),
}

impl PidSocketHandles {
    fn new(id: ColdHandleId) -> Self {
        Self::Inline {
            len: 1,
            items: [id, id, id, id],
        }
    }

    fn insert(&mut self, id: ColdHandleId) {
        match self {
            Self::Inline { len, items } => {
                let n = usize::from(*len);
                if items[..n].contains(&id) {
                    return;
                }
                if n < 4 {
                    items[n] = id;
                    *len += 1;
                } else {
                    let mut v = Vec::with_capacity(8);
                    v.extend_from_slice(items);
                    v.push(id);
                    *self = Self::Heap(v);
                }
            }
            Self::Heap(v) => {
                if !v.contains(&id) {
                    v.push(id);
                }
            }
        }
    }

    fn remove(&mut self, id: ColdHandleId) {
        match self {
            Self::Inline { len, items } => {
                let n = usize::from(*len);
                if let Some(pos) = items[..n].iter().position(|&x| x == id) {
                    let last = n - 1;
                    items[pos] = items[last];
                    *len = last as u8;
                }
            }
            Self::Heap(v) => {
                if let Some(pos) = v.iter().position(|&x| x == id) {
                    v.swap_remove(pos);
                }
            }
        }
    }

    fn is_empty(&self) -> bool {
        match self {
            Self::Inline { len, .. } => *len == 0,
            Self::Heap(v) => v.is_empty(),
        }
    }

    fn into_vec(self) -> Vec<ColdHandleId> {
        match self {
            Self::Inline { len, items } => items[..usize::from(len)].to_vec(),
            Self::Heap(v) => v,
        }
    }
}

#[derive(Default)]
struct SocketRegistryIndexInner {
    live_ids: HashMap<(u32, u32), (ColdHandleId, RawWord)>,
    /// Reverse index `pid -> sockets` where `pid` is owner, waiter, monitor, or connector.
    pid_index: HashMap<RawWord, PidSocketHandles>,
}

impl SocketRegistryIndexInner {
    fn link_pid(&mut self, pid: RawWord, id: ColdHandleId) {
        if pid == RawWord::NIL {
            return;
        }
        match self.pid_index.entry(pid) {
            std::collections::hash_map::Entry::Vacant(slot) => {
                slot.insert(PidSocketHandles::new(id));
            }
            std::collections::hash_map::Entry::Occupied(mut slot) => {
                slot.get_mut().insert(id);
            }
        }
    }

    fn unlink_pid(&mut self, pid: RawWord, id: ColdHandleId) {
        if pid == RawWord::NIL {
            return;
        }
        if let std::collections::hash_map::Entry::Occupied(mut slot) = self.pid_index.entry(pid) {
            slot.get_mut().remove(id);
            if slot.get().is_empty() {
                slot.remove();
            }
        }
    }

    fn insert_live(&mut self, id: ColdHandleId, owner: RawWord) {
        self.live_ids
            .insert((id.slot_idx, id.generation), (id, owner));
        self.link_pid(owner, id);
    }

    fn remove_live(&mut self, id: ColdHandleId) -> Option<RawWord> {
        let (_, owner) = self.live_ids.remove(&(id.slot_idx, id.generation))?;
        self.unlink_pid(owner, id);
        Some(owner)
    }

    fn take_pid_sockets(
        &mut self,
        dead_pid: RawWord,
    ) -> Option<(Vec<ColdHandleId>, Vec<ColdHandleId>)> {
        let handles = self.pid_index.remove(&dead_pid)?;
        let mut owned = Vec::new();
        let mut other = Vec::new();
        for id in handles.into_vec() {
            let key = (id.slot_idx, id.generation);
            if let Some(&(_, owner)) = self.live_ids.get(&key) {
                if owner == dead_pid {
                    self.live_ids.remove(&key);
                    owned.push(id);
                } else {
                    other.push(id);
                }
            }
        }
        Some((owned, other))
    }
}

/// Live-socket and PID reverse index shared between [`CoreSocketRegistry`] and
/// [`CoreSocketResource`] so unclosed sockets swept by GC also remove their entries.
type SocketRegistryIndex = Arc<Mutex<SocketRegistryIndexInner>>;

/// Nonblocking `connect(2)` lifecycle tracked inside [`SocketControlState`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum ConnectState {
    #[default]
    Idle,
    /// A `connect(2)` initiated by `pid` is in progress (`select_ref` armed,
    /// `ready` flips `true` once the reactor observes writability/error).
    Connecting {
        pid: RawWord,
        select_ref: u64,
        ready: bool,
    },
    Connected,
}

/// Single-mutex control state for [`CoreSocketResource`].
///
/// Keeps all socket lifecycle, queue, select, monitor, connect, sendfile-source,
/// and OTP option state synchronized under one lock while keeping OS fd syscalls
/// (`inner`) and reactor reads (`interest_bits`) lock-independent.
struct SocketControlState {
    requests: CoreRequestQueues,
    selects: Vec<CorePendingSelect>,
    monitors: Vec<(RawWord, u64)>,
    connect_state: ConnectState,
    sendfile_source: Option<dreamvm_resources::SendfileSource>,
    otp_opts: CoreSocketOtpOpts,
    closed: bool,
    /// OTP `readState` / `writeState` bits (`prim_socket_int.h` `ESOCK_STATE_*`).
    read_state: u16,
    write_state: u16,
}

/// Strips Linux/BSD `SOCK_NONBLOCK | SOCK_CLOEXEC` modifier bits from a raw socket type.
#[inline]
fn mask_socktype(socktype: i32) -> i32 {
    #[cfg(any(
        target_os = "linux",
        target_os = "android",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly",
    ))]
    {
        socktype & !(libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC)
    }
    #[cfg(not(any(
        target_os = "linux",
        target_os = "android",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly",
    )))]
    {
        socktype
    }
}

/// Safe nonblocking socket wrapper stored in [`SharedColdResourceTable`].
pub struct CoreSocketResource {
    inner: Mutex<Option<CoreSocketBacking>>,
    /// Reactor poll target: a duplicated `OwnedFd` for owned sockets, or the raw
    /// ordinal for `dup => false` (`0` extra descriptors in `/proc/self/fd`).
    #[cfg(unix)]
    poll_fd: Mutex<Option<PollTargetFd>>,
    /// Active reactor interest mask (`INTEREST_READ | INTEREST_WRITE`); avoids `control` mutex on poll.
    interest_bits: std::sync::atomic::AtomicU8,
    /// This socket's handle, set once the registry allocates it.
    id: std::sync::OnceLock<ColdHandleId>,
    /// The descriptor lifetime this handle selects on; `None` without a
    /// descriptor, and then the handle cannot select.
    fd_key: Option<FdKey>,
    registry_index: SocketRegistryIndex,
    armed: ArmedSockets,
    domain: i32,
    socktype: i32,
    protocol: i32,
    raw_fd: i32,
    owner_pid: AtomicU64,
    open_count: Arc<AtomicU64>,
    /// Lock-free mirror of `control.closed` for reactor and fast-path checks.
    closed_flag: AtomicBool,
    /// Set before publication for `socket:open(FD, Opts)`: OTP's `origFD` and `closeOnClose`.
    from_fd: Option<CoreSocketFromFd>,
    control: Mutex<SocketControlState>,
    counters: CoreSocketCounters,
    /// Hears of the monitors left when the last handle goes without a close.
    sink: Weak<NotificationSink>,
}

impl CoreSocketResource {
    /// Wraps `backing` for publication. An owned socket is duplicated for the
    /// readiness reactor (on Unix) and then switched to nonblocking mode;
    /// either failure (such as `EMFILE`) is returned rather than publishing a
    /// socket whose waits could never be served. The duplicate comes first
    /// because the mode is shared with every descriptor for the same open
    /// socket, including a caller's donor, which a refused open must leave
    /// unchanged.
    fn new(
        backing: CoreSocketBacking,
        init: CoreSocketInit,
        open_count: Arc<AtomicU64>,
        registry_index: SocketRegistryIndex,
        armed: ArmedSockets,
        sink: Weak<NotificationSink>,
    ) -> io::Result<Self> {
        let raw_fd = init
            .from_fd
            .filter(|from| !from.duplicated)
            .map_or(backing.as_raw_fd(), |from| from.fd);
        #[cfg(unix)]
        let owned_poll_fd = match backing {
            CoreSocketBacking::Owned(ref sock) => Some(PollTargetFd::Owned(Arc::new(
                std::os::fd::OwnedFd::from(sock.try_clone()?),
            ))),
            CoreSocketBacking::Unowned(..) => None,
        };
        if let CoreSocketBacking::Owned(ref sock) = backing {
            sock.set_nonblocking(true)?;
        }
        let fresh = matches!(backing, CoreSocketBacking::Owned(_));
        // The descriptor's socket identity is probed outside the ownership
        // lock, since the probe can block on some filesystems. If another open
        // changes this number's lifetime meanwhile, a borrowed number may
        // refer to a different socket, so the probe is repeated. A fresh
        // socket is ours alone, so its probe is never stale; a duplicate of a
        // file that is not a socket is never probed, and is admitted on its
        // hints alone. The accepted observation serves both the poll target
        // and the lifetime registration.
        #[cfg(unix)]
        let probe = !fresh
            || !matches!(
                crate::net::raw_sockopt::raw_getsockopt_int_ordinal(
                    raw_fd,
                    libc::SOL_SOCKET,
                    libc::SO_TYPE
                ),
                Err(ref e) if e.raw_os_error() == Some(libc::ENOTSOCK)
            );
        const MAX_BORROWED_PROBE_RETRIES: usize = 8;
        let mut attempts = 0usize;
        let (identity, mut registry) = loop {
            let seen = armed.lock().lifetime_generation(raw_fd);
            #[cfg(test)]
            armed.pause_open(OPEN_BEFORE_PROBE);
            #[cfg(unix)]
            let identity = (probe && backing.as_raw_fd() >= 0)
                .then(|| {
                    #[cfg(test)]
                    armed.probes.fetch_add(1, Ordering::SeqCst);
                    crate::net::raw_sockopt::fd_inode_identity(raw_fd)
                })
                .transpose();
            #[cfg(not(unix))]
            let identity = None;
            #[cfg(test)]
            armed.pause_open(OPEN_AFTER_PROBE);
            let registry = armed.lock();
            attempts += 1;
            if fresh || backing.as_raw_fd() < 0 || registry.lifetime_generation(raw_fd) == seen {
                break (identity, registry);
            }
            if attempts >= MAX_BORROWED_PROBE_RETRIES {
                // Bound retries under continuous concurrent close/reopen churn;
                // refuse the open rather than publishing an unselectable socket.
                return Err(io::Error::new(
                    io::ErrorKind::WouldBlock,
                    "borrowed descriptor changed repeatedly during open",
                ));
            }
        };
        #[cfg(unix)]
        let (identity, backing) = match identity {
            Ok(identity) => {
                let backing = match backing {
                    CoreSocketBacking::Unowned(fd, origin) => {
                        if origin.is_some() && origin != identity {
                            return Err(io::Error::from_raw_os_error(libc::EBADF));
                        }
                        CoreSocketBacking::Unowned(fd, identity)
                    }
                    owned => owned,
                };
                (identity, backing)
            }
            Err(_) if fresh => (None, backing),
            // With explicit hints OTP admits an already closed descriptor.
            // Keep the reported number, but never direct I/O to its next use.
            Err(e) if e.raw_os_error() == Some(libc::EBADF) => {
                (None, CoreSocketBacking::Unowned(-1, None))
            }
            Err(e) => return Err(e),
        };
        let has_descriptor = backing.as_raw_fd() >= 0;
        #[cfg(unix)]
        let poll_fd = owned_poll_fd.or_else(|| {
            has_descriptor.then_some(PollTargetFd::Unowned {
                fd: raw_fd,
                origin_inode: identity,
            })
        });
        let fd_key = if has_descriptor {
            let kind = if fresh {
                FdOpen::Fresh
            } else {
                FdOpen::Borrowed
            };
            Some(registry.open_fd(raw_fd, kind, identity)?)
        } else {
            None
        };
        drop(registry);
        let (write_state, connect_state) = if init.connected {
            (ESOCK_STATE_CONNECTED, ConnectState::Connected)
        } else {
            (0, ConnectState::Idle)
        };
        Ok(Self {
            inner: Mutex::new(Some(backing)),
            #[cfg(unix)]
            poll_fd: Mutex::new(poll_fd),
            interest_bits: std::sync::atomic::AtomicU8::new(0),
            id: std::sync::OnceLock::new(),
            fd_key,
            registry_index,
            armed,
            domain: init.domain,
            socktype: init.socktype,
            protocol: init.protocol,
            raw_fd,
            owner_pid: AtomicU64::new(init.owner_pid.0),
            open_count,
            closed_flag: AtomicBool::new(false),
            from_fd: init.from_fd,
            control: Mutex::new(SocketControlState {
                requests: CoreRequestQueues::default(),
                selects: Vec::new(),
                monitors: Vec::new(),
                connect_state,
                sendfile_source: None,
                otp_opts: init.otp_opts,
                closed: false,
                read_state: 0,
                write_state,
            }),
            counters: CoreSocketCounters::default(),
            sink,
        })
    }

    /// Returns the OS file descriptor assigned when opened.
    #[must_use]
    pub fn raw_fd(&self) -> i32 {
        self.raw_fd
    }

    /// Base socket type (`SOCK_STREAM`, `SOCK_DGRAM`, `SOCK_SEQPACKET`, ...) with
    /// Linux/BSD `SOCK_NONBLOCK | SOCK_CLOEXEC` modifier bits masked off.
    #[inline]
    fn base_socktype(&self) -> i32 {
        mask_socktype(self.socktype)
    }

    /// Returns the current controlling/owning process PID.
    #[must_use]
    pub fn owner_pid(&self) -> RawWord {
        RawWord(self.owner_pid.load(Ordering::Acquire))
    }

    /// Returns whether this socket has been closed.
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.closed_flag.load(Ordering::Acquire)
    }

    /// Returns a snapshot of this socket's counters.
    #[must_use]
    pub fn snapshot_counters(&self) -> CoreSocketCountersSnapshot {
        self.counters.snapshot()
    }

    fn control(&self) -> std::sync::MutexGuard<'_, SocketControlState> {
        self.control
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn link_pid(&self, pid: RawWord) {
        if pid == RawWord::NIL || self.owner_pid() == pid {
            return;
        }
        if let Some(&id) = self.id.get() {
            self.registry_index
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .link_pid(pid, id);
        }
    }

    fn unlink_if_unreferenced(&self, ctrl: &SocketControlState, pid: RawWord) {
        if pid == RawWord::NIL || self.owner_pid() == pid {
            return;
        }
        let still_used = ctrl.requests.references_pid(pid)
            || ctrl.selects.iter().any(|w| w.caller_pid == pid)
            || ctrl.monitors.iter().any(|&(p, _)| p == pid)
            || matches!(
                ctrl.connect_state,
                ConnectState::Connecting { pid: p, .. } if p == pid
            );
        if !still_used && let Some(&id) = self.id.get() {
            self.registry_index
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .unlink_pid(pid, id);
        }
    }

    fn decrement_open_once(&self) {
        if !self.closed_flag.swap(true, Ordering::AcqRel) {
            if let Some(key) = self.fd_key {
                self.armed.lock().close_fd(key);
            }
            let _ = self
                .open_count
                .try_update(Ordering::Relaxed, Ordering::Relaxed, |v| {
                    Some(v.saturating_sub(1))
                });
        }
    }

    fn set_read_state(&self, bits: u16) {
        self.control().read_state |= bits;
    }

    fn enter_request(
        &self,
        kind: CoreRequestKind,
        pid: RawWord,
        select_ref: u64,
    ) -> requests::CoreRequestEntry {
        let mut ctrl = self.control();
        let entry = ctrl.requests.enter(kind, pid, select_ref);
        // Only queued waiters need eager reverse-index linking here; immediate
        // `Proceed` callers run on their own scheduler thread and link inside
        // `push_select_locked` only if the operation actually blocks.
        if matches!(entry, requests::CoreRequestEntry::Queued) {
            self.link_pid(pid);
        }
        entry
    }

    /// Applies `change` to the request queues and arms the select it
    /// activates under the single `control` lock, so no cancel or close can see
    /// a turn passed without its select. Returns `(result, armed, invalid_waiter)`
    /// where `invalid_waiter` is returned if an unowned poll target became
    /// invalid before `activated` could arm, so the caller wakes it cleanly.
    fn update_requests<R>(
        &self,
        change: impl FnOnce(&mut CoreRequestQueues) -> requests::CoreRequestChange<R>,
        unlinked_candidates: impl FnOnce(&R) -> Vec<RawWord>,
    ) -> (R, bool, Option<CorePendingSelect>) {
        self.update_requests_locked(&mut self.control(), change, unlinked_candidates)
    }

    /// [`Self::update_requests`] for a caller that holds the `control` lock.
    fn update_requests_locked<R>(
        &self,
        ctrl: &mut SocketControlState,
        change: impl FnOnce(&mut CoreRequestQueues) -> requests::CoreRequestChange<R>,
        unlinked_candidates: impl FnOnce(&R) -> Vec<RawWord>,
    ) -> (R, bool, Option<CorePendingSelect>) {
        let (result, activated) = change(&mut ctrl.requests);
        let out = match activated {
            Some(next) => {
                if self.push_select_locked(ctrl, next, None) {
                    (result, true, None)
                } else if !ctrl.closed {
                    (result, false, Some(next))
                } else {
                    (result, false, None)
                }
            }
            None => (result, false, None),
        };
        for pid in unlinked_candidates(&out.0) {
            self.unlink_if_unreferenced(ctrl, pid);
        }
        out
    }

    /// Marks the active request armed and pushes its select waiter under the
    /// single `control` lock. Returns `false` if the socket closed or its
    /// unowned descriptor invalidated concurrently so callers do not arm a
    /// dead descriptor.
    fn register_select(&self, waiter: CorePendingSelect) -> bool {
        self.register_operation_select(waiter, None)
    }

    /// [`Self::register_select`] for an `op` that waits, publishing what the
    /// wait means for the socket (`accepting`, or `connecting` and its
    /// connector) together with the select, before the reactor can see it.
    fn register_operation_select(&self, waiter: CorePendingSelect, op: Option<CoreIoOp>) -> bool {
        let mut ctrl = self.control();
        if !self.push_select_locked(&mut ctrl, waiter, op) {
            return false;
        }
        ctrl.requests.mark_armed(waiter.select_ref);
        true
    }

    #[cfg(unix)]
    fn has_valid_poll_target(&self) -> bool {
        self.poll_fd
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .is_some_and(PollTargetFd::is_valid)
    }

    #[cfg(not(unix))]
    fn has_valid_poll_target(&self) -> bool {
        true
    }

    /// Whether the socket is open and its descriptor number still names it.
    fn descriptor_is_current(&self) -> bool {
        let current = |key| self.armed.lock().is_current(key);
        self.has_valid_poll_target() && self.fd_key.is_some_and(current)
    }

    /// A descriptor of its own for the open socket, or `None` once it closed.
    fn duplicate_output(&self) -> Option<io::Result<std::os::fd::OwnedFd>> {
        Some(
            self.inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_ref()?
                .duplicate(),
        )
    }

    /// Run I/O with the socket locked, returning `None` once it closed.
    fn with_fd<T>(&self, op: impl FnOnce(i32) -> io::Result<T>) -> Option<io::Result<T>> {
        Some(
            self.inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_ref()?
                .with_fd(op),
        )
    }

    fn push_select_locked(
        &self,
        ctrl: &mut SocketControlState,
        waiter: CorePendingSelect,
        op: Option<CoreIoOp>,
    ) -> bool {
        let Some(key) = self.fd_key.filter(|_| !ctrl.closed && self.raw_fd >= 0) else {
            return false;
        };
        if !self.has_valid_poll_target() {
            #[cfg(target_os = "linux")]
            if !ctrl.selects.is_empty() {
                self.armed.lock().mark_nif_dirty(key);
            }
            return false;
        }
        match op {
            Some(CoreIoOp::Accept) => ctrl.read_state |= ESOCK_STATE_ACCEPTING,
            Some(CoreIoOp::Connect) => {
                ctrl.write_state |= ESOCK_STATE_CONNECTING;
                ctrl.connect_state = ConnectState::Connecting {
                    pid: waiter.caller_pid,
                    select_ref: waiter.select_ref,
                    ready: false,
                };
            }
            _ => {}
        }
        // OTP keeps SELECTED in the descriptor state once a select was issued.
        match waiter.interest {
            CoreIoInterest::Read => ctrl.read_state |= ESOCK_STATE_SELECTED,
            CoreIoInterest::Write => ctrl.write_state |= ESOCK_STATE_SELECTED,
            CoreIoInterest::ReadWrite => {
                ctrl.read_state |= ESOCK_STATE_SELECTED;
                ctrl.write_state |= ESOCK_STATE_SELECTED;
            }
        }
        self.link_pid(waiter.caller_pid);
        let mut armed = self.armed.lock();
        let stolen = self.claim_descriptor(ctrl, &mut armed, key);
        ctrl.selects.retain(|w| w.select_ref != waiter.select_ref);
        ctrl.selects.push(waiter);
        self.sync_armed_with(&mut armed, &ctrl.selects);
        drop(armed);
        for w in stolen {
            self.unlink_if_unreferenced(ctrl, w.caller_pid);
        }
        true
    }

    /// Takes descriptor `key` from whichever handle holds it, as each OTP
    /// `enif_select` call does (select, `CANCEL`, and `STOP` alike), and
    /// returns this handle's selects if another handle's select had stolen
    /// them: like OTP's, they never fire, even after this handle takes the
    /// descriptor back. The caller then syncs the select list, which gives the
    /// descriptor up again if it is empty.
    fn claim_descriptor(
        &self,
        ctrl: &mut SocketControlState,
        armed: &mut FdCustodyInner,
        key: FdKey,
    ) -> Vec<CorePendingSelect> {
        match self.id.get() {
            Some(&id) if armed.claim_nif(id, key) => core::mem::take(&mut ctrl.selects),
            _ => Vec::new(),
        }
    }

    /// Records whether this socket has a pending select, for the reactor.
    /// Called with `control` held, after each change to `control.selects`.
    fn sync_armed(&self, selects: &[CorePendingSelect]) {
        self.sync_armed_with(&mut self.armed.lock(), selects);
    }

    /// [`Self::sync_armed`] with the ownership state already locked.
    fn sync_armed_with(&self, armed: &mut FdCustodyInner, selects: &[CorePendingSelect]) {
        let mut bits = 0u8;
        for w in selects {
            match w.interest {
                CoreIoInterest::Read => bits |= INTEREST_READ,
                CoreIoInterest::Write => bits |= INTEREST_WRITE,
                CoreIoInterest::ReadWrite => bits |= INTEREST_READ | INTEREST_WRITE,
            }
        }
        self.interest_bits.store(bits, Ordering::Release);
        if let (Some(&id), Some(key)) = (self.id.get(), self.fd_key) {
            armed.set_nif_armed(id, key, !selects.is_empty());
        }
    }

    fn close_and_take_waiters(&self) -> CloseWaiters {
        // Mark closed under `control` first so any concurrent `register_select`,
        // `monitor_socket`, or `nif_connect` either lands before our drain (and
        // gets aborted below) or observes `ctrl.closed` and refuses to arm.
        let (use_reg, states, pending_selects, pending_monitors, taken_sendfile, participant_pids) = {
            let mut ctrl = self.control();
            let was_open = !ctrl.closed;
            // Publish `closed_flag` before `ctrl.closed` so lock-free readers
            // (`is_closed()` in `ImmutableSendfileYield`) never observe a closed
            // control state while `is_closed()` still reports open.
            self.decrement_open_once();
            ctrl.closed = true;
            let use_reg = ctrl.otp_opts.use_registry;
            let closed_bits = ESOCK_STATE_CLOSING | ESOCK_STATE_CLOSED;
            let states = (
                ctrl.read_state | closed_bits,
                ctrl.write_state | closed_bits,
            );
            let mut participant_pids = Vec::new();
            ctrl.requests.participant_pids(&mut participant_pids);
            for w in &ctrl.selects {
                if w.caller_pid != RawWord::NIL {
                    participant_pids.push(w.caller_pid);
                }
            }
            for &(obs, _) in &ctrl.monitors {
                if obs != RawWord::NIL {
                    participant_pids.push(obs);
                }
            }
            if let ConnectState::Connecting { pid, .. } = ctrl.connect_state
                && pid != RawWord::NIL
            {
                participant_pids.push(pid);
            }
            ctrl.connect_state = ConnectState::Idle;
            let mut taken_selects = core::mem::take(&mut ctrl.selects);
            {
                let mut armed = self.armed.lock();
                // OTP closes an open socket that ever selected with an
                // `enif_select(STOP)`, which takes the descriptor from any
                // other handle selecting it, so that handle's select never
                // fires either. Syncing the now empty select list gives it up.
                // A repeated close stops nothing (OTP checks `IS_OPEN` first).
                if was_open
                    && (ctrl.read_state | ctrl.write_state) & ESOCK_STATE_SELECTED != 0
                    && let (Some(&id), Some(key)) = (self.id.get(), self.fd_key)
                {
                    armed.claim_nif(id, key);
                }
                self.sync_armed_with(&mut armed, &ctrl.selects);
            }
            for requestor in ctrl.requests.take_waiting() {
                if !taken_selects
                    .iter()
                    .any(|s| s.select_ref == requestor.select_ref)
                {
                    taken_selects.push(requestor);
                }
            }
            let taken_monitors = core::mem::take(&mut ctrl.monitors);
            let taken_sendfile = ctrl.sendfile_source.take();
            (
                use_reg,
                states,
                taken_selects,
                taken_monitors,
                taken_sendfile,
                participant_pids,
            )
        };
        #[cfg(unix)]
        let taken_poll_fd = {
            let mut p_guard = self
                .poll_fd
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            p_guard.take()
        };
        let taken = {
            let mut guard = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.take()
        };
        let was_open = taken.is_some();
        #[cfg(unix)]
        drop(taken_poll_fd);
        drop(taken_sendfile);
        drop(taken);
        CloseWaiters {
            was_open,
            use_reg,
            states,
            selects: pending_selects,
            monitors: pending_monitors,
            participant_pids,
        }
    }

    /// Takes the select waiters that readiness for `interest` satisfies.
    fn take_ready_waiters(
        &self,
        ctrl: &mut SocketControlState,
        armed: &mut FdCustodyInner,
        interest: CoreIoInterest,
    ) -> Vec<CorePendingSelect> {
        let (matched, kept): (Vec<_>, Vec<_>) = ctrl.selects.drain(..).partition(|w| {
            matches!(
                (interest, w.interest),
                (CoreIoInterest::ReadWrite, _)
                    | (_, CoreIoInterest::ReadWrite)
                    | (CoreIoInterest::Read, CoreIoInterest::Read)
                    | (CoreIoInterest::Write, CoreIoInterest::Write)
            )
        });
        ctrl.selects = kept;
        if let ConnectState::Connecting {
            select_ref,
            ref mut ready,
            ..
        } = ctrl.connect_state
            && matched.iter().any(|w| w.select_ref == select_ref)
        {
            *ready = true;
        }
        self.sync_armed_with(armed, &ctrl.selects);
        matched
    }

    /// Empties the select list and every request queue, returning each
    /// waiter to abort: armed selects, requestors whose select already fired,
    /// and requestors waiting their turn.
    #[cfg(unix)]
    fn take_all_waiters(
        &self,
        ctrl: &mut SocketControlState,
        armed: &mut FdCustodyInner,
    ) -> Vec<CorePendingSelect> {
        let mut taken_selects = core::mem::take(&mut ctrl.selects);
        self.sync_armed_with(armed, &ctrl.selects);
        for requestor in ctrl.requests.take_waiting() {
            if !taken_selects
                .iter()
                .any(|s| s.select_ref == requestor.select_ref)
            {
                taken_selects.push(requestor);
            }
        }
        taken_selects
    }

    /// Closes and drops the underlying socket backing strictly outside the mutex guard (Guardrail #11).
    pub fn close_socket(&self) -> bool {
        self.close_and_take_waiters().was_open
    }
}

struct CloseWaiters {
    was_open: bool,
    use_reg: bool,
    states: (u16, u16),
    selects: Vec<CorePendingSelect>,
    monitors: Vec<(RawWord, u64)>,
    participant_pids: Vec<RawWord>,
}

impl Drop for CoreSocketResource {
    fn drop(&mut self) {
        self.interest_bits.store(0, Ordering::Release);
        let ctrl = self
            .control
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        ctrl.closed = true;
        let mut pids = Vec::new();
        ctrl.requests.participant_pids(&mut pids);
        for w in &ctrl.selects {
            if w.caller_pid != RawWord::NIL {
                pids.push(w.caller_pid);
            }
        }
        for &(obs, _) in &ctrl.monitors {
            if obs != RawWord::NIL {
                pids.push(obs);
            }
        }
        if let ConnectState::Connecting { pid, .. } = ctrl.connect_state
            && pid != RawWord::NIL
        {
            pids.push(pid);
        }
        let taken_sendfile = ctrl.sendfile_source.take();
        // Empty after an explicit close, which has told the observers.
        let monitors = core::mem::take(&mut ctrl.monitors);
        let use_registry = ctrl.otp_opts.use_registry;
        let closed_bits = ESOCK_STATE_CLOSING | ESOCK_STATE_CLOSED;
        let states = (
            ctrl.read_state | closed_bits,
            ctrl.write_state | closed_bits,
        );
        if let Some(&id) = self.id.get() {
            let mut idx = self
                .registry_index
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let _ = idx.remove_live(id);
            for pid in pids {
                idx.unlink_pid(pid, id);
            }
            drop(idx);
            if let Some(key) = self.fd_key {
                self.armed.lock().set_nif_armed(id, key, false);
            }
        }
        self.decrement_open_once();
        drop(taken_sendfile);
        #[cfg(unix)]
        {
            let _ = self
                .poll_fd
                .get_mut()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take();
        }
        let taken = self
            .inner
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        drop(taken);
        if !monitors.is_empty()
            && let Some(sink) = self.sink.upgrade()
        {
            // This socket's own handle is stale by now, and would not name a
            // socket to whoever gets it in the message.
            let info = ClosedCoreSocketInfo::of(self, use_registry, states, ClosedBy::Runtime);
            let closed = sink.closed_socket(info);
            let notes: Vec<_> = down_notes(monitors, closed.id(), "closed").collect();
            emit_to(&sink, &notes);
        }
    }
}

/// Metadata for a socket opened on an existing descriptor `fd`.
/// `duplicated` mirrors OTP's `closeOnClose`: `dup => true` owns a fresh
/// `F_DUPFD_CLOEXEC` duplicate (`CoreSocketBacking::Owned`), while `dup => false`
/// records the caller's ordinal and identity (`CoreSocketBacking::Unowned`).
#[derive(Debug, Clone, Copy)]
struct CoreSocketFromFd {
    fd: i32,
    duplicated: bool,
}

/// Who closed a socket, which decides whether `finalize_close` is still due.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ClosedBy {
    /// `socket:close/1`: its caller `pid` owes the one `finalize_close`.
    Caller { pid: RawWord, finalized: bool },
    /// The owner's exit or the last handle going away; nobody owes a
    /// finalization.
    Runtime,
}

#[derive(Clone, Copy, Debug)]
struct ClosedCoreSocketInfo {
    domain: i32,
    socktype: i32,
    protocol: i32,
    use_registry: bool,
    counters: CoreSocketCountersSnapshot,
    /// Read and write state bits; a close adds `closing` and `closed` to the
    /// bits the socket had, as OTP's close and stop do.
    states: (u16, u16),
    from_fd: Option<CoreSocketFromFd>,
    closed_by: ClosedBy,
}

impl ClosedCoreSocketInfo {
    fn of(
        res: &CoreSocketResource,
        use_registry: bool,
        states: (u16, u16),
        closed_by: ClosedBy,
    ) -> Self {
        Self {
            domain: res.domain,
            socktype: res.socktype,
            protocol: res.protocol,
            use_registry,
            counters: res.snapshot_counters(),
            states,
            from_fd: res.from_fd,
            closed_by,
        }
    }
}

/// How [`CoreSocketRegistry::finalize_close`] found a socket.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FinalizeClose {
    NotASocket,
    StillOpen,
    Finalized,
    AlreadyClosed,
    /// A process other than the closer asked to finalize.
    InvalidState,
}

/// Two-state socket entry inside [`SharedColdResourceTable`].
///
/// `socket:close/1` or owner exit closes the socket's own descriptor, drops the
/// registry's poll duplicate, and switches the slot from `Open` to `Closed`,
/// which keeps only [`ClosedCoreSocketInfo`] until GC sweeps the last BEAM
/// `$socket` handle. The kernel socket can outlive that briefly: a reactor
/// poll snapshot taken before the close holds its own reference to the
/// duplicate until the snapshot is dropped, and callers that already looked
/// the resource up hold their `Arc` until they return. A descriptor adopted
/// with `dup => false` is released, never closed.
enum CoreSocketSlotState {
    Open(Arc<CoreSocketResource>),
    Closed(Box<ClosedCoreSocketInfo>),
}

struct CoreSocketSlot {
    state: RwLock<CoreSocketSlotState>,
    closed_count: Arc<AtomicU64>,
}

impl Drop for CoreSocketSlot {
    fn drop(&mut self) {
        let guard = self
            .state
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if matches!(*guard, CoreSocketSlotState::Closed(_)) {
            let _ = self
                .closed_count
                .try_update(Ordering::Relaxed, Ordering::Relaxed, |v| {
                    Some(v.saturating_sub(1))
                });
        }
    }
}

/// Audit callback invoked when a sandboxed network policy denies an operation (`(op, target)`).
pub type NetAuditCallback = Arc<dyn Fn(&str, &str) + Send + Sync>;

/// CIDR network prefix used by [`CoreNetPolicy::EgressAllowlist`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IpCidr {
    /// IPv4 network and prefix length (`0..=32`).
    V4 {
        /// Base IPv4 network address.
        network: Ipv4Addr,
        /// Prefix bit length (`0..=32`).
        prefix_len: u8,
    },
    /// IPv6 network and prefix length (`0..=128`).
    V6 {
        /// Base IPv6 network address.
        network: Ipv6Addr,
        /// Prefix bit length (`0..=128`).
        prefix_len: u8,
    },
}

impl IpCidr {
    /// Parses `"A.B.C.D/P"` or `"ADDR6/P"` (or a bare IP address as `/32` or `/128`).
    #[must_use]
    pub fn parse(spec: &str) -> Option<Self> {
        let s = spec.trim();
        if let Some((ip_part, p_part)) = s.split_once('/') {
            let prefix_len: u8 = p_part.parse().ok()?;
            if let Ok(v4) = ip_part.parse::<Ipv4Addr>() {
                if prefix_len > 32 {
                    return None;
                }
                return Some(Self::V4 {
                    network: v4,
                    prefix_len,
                });
            }
            if let Ok(v6) = ip_part.parse::<Ipv6Addr>() {
                if prefix_len > 128 {
                    return None;
                }
                return Some(Self::V6 {
                    network: v6,
                    prefix_len,
                });
            }
            None
        } else if let Ok(v4) = s.parse::<Ipv4Addr>() {
            Some(Self::V4 {
                network: v4,
                prefix_len: 32,
            })
        } else if let Ok(v6) = s.parse::<Ipv6Addr>() {
            Some(Self::V6 {
                network: v6,
                prefix_len: 128,
            })
        } else {
            None
        }
    }

    /// Prefix length in bits.
    #[must_use]
    pub const fn prefix_len(&self) -> u8 {
        match self {
            Self::V4 { prefix_len, .. } | Self::V6 { prefix_len, .. } => *prefix_len,
        }
    }

    /// Returns `true` when `ip` falls inside this CIDR prefix.
    #[must_use]
    pub fn contains(&self, ip: std::net::IpAddr) -> bool {
        match (*self, ip) {
            (
                Self::V4 {
                    network,
                    prefix_len,
                },
                std::net::IpAddr::V4(v4),
            ) => {
                if prefix_len == 0 {
                    return true;
                }
                let mask = u32::MAX << (32 - u32::from(prefix_len.min(32)));
                (u32::from(network) & mask) == (u32::from(v4) & mask)
            }
            (
                Self::V6 {
                    network,
                    prefix_len,
                },
                std::net::IpAddr::V6(v6),
            ) => {
                if prefix_len == 0 {
                    return true;
                }
                let mask = u128::MAX << (128 - u32::from(prefix_len.min(128)));
                (u128::from(network) & mask) == (u128::from(v6) & mask)
            }
            (
                Self::V4 {
                    network,
                    prefix_len,
                },
                std::net::IpAddr::V6(v6),
            ) => v6.to_ipv4_mapped().is_some_and(|v4| {
                Self::V4 {
                    network,
                    prefix_len,
                }
                .contains(std::net::IpAddr::V4(v4))
            }),
            _ => false,
        }
    }
}

/// Returns `true` for loopback, unspecified, broadcast, multicast, RFC1918 private,
/// CGNAT (`100.64.0.0/10`), link-local / cloud metadata (`169.254.0.0/16`, `fe80::/10`),
/// and IPv6 ULA (`fc00::/7`) addresses.
#[must_use]
pub fn is_default_blocked_egress_ip(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v4) => {
            let [a, b, _, _] = v4.octets();
            v4.is_unspecified()
                || v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_broadcast()
                || v4.is_multicast()
                || v4.is_documentation()
                || (a == 100 && (64..=127).contains(&b))
                || (a == 198 && (b == 18 || b == 19))
        }
        std::net::IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_default_blocked_egress_ip(std::net::IpAddr::V4(v4));
            }
            let seg0 = v6.segments()[0];
            v6.is_unspecified()
                || v6.is_loopback()
                || v6.is_multicast()
                || (seg0 & 0xffc0) == 0xfe80
                || (seg0 & 0xfe00) == 0xfc00
        }
    }
}

/// Capability policy governing OS socket operations on a [`CoreSocketRegistry`].
#[derive(Clone, Default)]
pub enum CoreNetPolicy {
    /// Unrestricted host networking (`VmProfile::TrustedNode` default).
    #[default]
    HostUnrestricted,
    /// Deny all OS socket creation, bind, and egress (`eacces` + optional audit callback).
    DenyAll {
        /// Optional audit sink callback.
        audit: Option<NetAuditCallback>,
    },
    /// Permit only outbound IP connections/datagrams to allowlisted CIDRs/ports, denying
    /// loopback, RFC1918, and cloud metadata (`169.254.169.254`) unless explicitly matched by
    /// a non-`/0` CIDR entry.
    EgressAllowlist {
        /// Allowlisted destination CIDRs.
        cidrs: Arc<[IpCidr]>,
        /// Optional destination port allowlist (empty = any port).
        allow_ports: Arc<[u16]>,
        /// Permit binding ephemeral loopback sockets (`127.0.0.1` / `::1`).
        allow_loopback_bind: bool,
        /// Maximum outbound connect/sendto checks before refusing (`u64::MAX` = unlimited).
        max_connects: u64,
        /// Shared counter of permitted outbound egress checks.
        connect_count: Arc<AtomicU64>,
        /// Optional audit sink callback.
        audit: Option<NetAuditCallback>,
    },
}

/// An operation the [`CoreNetPolicy`] denied, and its audit, still to be
/// reported. The audit callback may call back into the VM's sockets and ports,
/// so it runs without their locks.
pub(crate) struct NetDenied {
    audit: Option<NetAuditCallback>,
    op: &'static str,
    target: Cow<'static, str>,
}

impl NetDenied {
    fn new(
        audit: Option<NetAuditCallback>,
        op: &'static str,
        target: impl Into<Cow<'static, str>>,
    ) -> Self {
        Self {
            audit,
            op,
            target: target.into(),
        }
    }

    /// Runs the audit callback, if there is one.
    pub(crate) fn report(self) {
        if let Some(audit) = self.audit {
            audit(self.op, &self.target);
        }
    }
}

/// Reports a denial at once and answers whether the operation may go on.
fn permitted(verdict: Result<(), NetDenied>) -> bool {
    verdict.map_err(NetDenied::report).is_ok()
}

impl core::fmt::Debug for CoreNetPolicy {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::HostUnrestricted => f.write_str("HostUnrestricted"),
            Self::DenyAll { .. } => f.write_str("DenyAll"),
            Self::EgressAllowlist {
                cidrs,
                allow_ports,
                allow_loopback_bind,
                max_connects,
                ..
            } => f
                .debug_struct("EgressAllowlist")
                .field("cidrs", cidrs)
                .field("allow_ports", allow_ports)
                .field("allow_loopback_bind", allow_loopback_bind)
                .field("max_connects", max_connects)
                .finish(),
        }
    }
}

/// Socket handle registry backed by [`SharedColdResourceTable`].
pub struct CoreSocketRegistry {
    table: SharedColdResourceTable,
    open_count: Arc<AtomicU64>,
    closed_count: Arc<AtomicU64>,
    total_opened: AtomicU64,
    default_use_registry: AtomicBool,
    /// The `debug`, `socket_debug`, and `prim_net` `debug` command flags,
    /// reported back by `socket:info/0` and `net:info/0`.
    debug: AtomicBool,
    socket_debug: AtomicBool,
    net_debug: AtomicBool,
    registry_index: SocketRegistryIndex,
    armed: ArmedSockets,
    sink: Arc<NotificationSink>,
    liveness: RwLock<Option<CoreProcessLiveness>>,
    file_descriptors: RwLock<Option<CoreSendfileSourceLookup>>,
    net_policy: RwLock<CoreNetPolicy>,
    #[cfg(unix)]
    waker: Arc<ReactorWaker>,
    #[cfg(all(test, target_os = "linux"))]
    reactor_poll_wakeups: AtomicU64,
    #[cfg(all(test, target_os = "linux"))]
    test_hooks: ReactorTestHooks,
}

/// A place where a test can stop the reactor: while a test holds `gate`, the
/// reactor waits there. `arrivals` counts how often the reactor reached it.
#[cfg(test)]
#[derive(Default)]
struct PausePoint {
    gate: Mutex<()>,
    arrivals: AtomicU64,
}

/// Test-only pause points and pass counters, so a test can order a select,
/// cancel or close against the reactor without relying on timing.
#[cfg(all(test, target_os = "linux"))]
#[derive(Default)]
struct ReactorTestHooks {
    /// Before the reactor applies select changes.
    pass: PausePoint,
    /// In a pass, after reading a socket's owner and before updating its watch.
    apply: PausePoint,
    /// After a wait sampled socket readiness, before it is dispatched.
    dispatch: PausePoint,
    /// In delivery, after reading a socket's owner and before locking it.
    lookup: PausePoint,
    /// Passes begun, numbering them from 1.
    passes_started: AtomicU64,
    /// The errno the first `epoll_ctl` add or modify of the next pass fails
    /// with, if not 0.
    fail_next_ctl: std::sync::atomic::AtomicI32,
    /// Makes the reactor's next wait fail with `EINVAL`.
    fail_next_wait: AtomicBool,
    /// The number of the latest pass that reached its wait for readiness.
    last_completed_pass: AtomicU64,
}

#[cfg(all(test, target_os = "linux"))]
impl ReactorTestHooks {
    fn pause_at(&self, point: &PausePoint) {
        point.arrivals.fetch_add(1, Ordering::SeqCst);
        drop(
            point
                .gate
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
    }
}

impl CoreSocketRegistry {
    /// Creates an empty [`CoreSocketRegistry`] with a descriptor table of its own.
    #[must_use]
    pub fn new() -> Self {
        Self::with_fd_custody(Arc::default())
    }

    /// Creates an empty [`CoreSocketRegistry`] that shares `custody` with the
    /// VM's port host, so a socket and a `gen_tcp` or `gen_udp` port selecting
    /// one descriptor take it from each other as in OTP.
    #[must_use]
    pub fn with_fd_custody(custody: Arc<FdCustodyTable>) -> Self {
        #[cfg(unix)]
        let waker = {
            let waker = Arc::default();
            custody.lock().set_nif_waker(&waker);
            waker
        };
        let table = SharedColdResourceTable::new();
        let closed_count = Arc::new(AtomicU64::new(0));
        let sink = Arc::new(NotificationSink {
            callback: RwLock::new(None),
            table: table.clone(),
            closed_count: Arc::clone(&closed_count),
        });
        Self {
            table,
            open_count: Arc::new(AtomicU64::new(0)),
            closed_count,
            total_opened: AtomicU64::new(0),
            default_use_registry: AtomicBool::new(true),
            debug: AtomicBool::new(false),
            socket_debug: AtomicBool::new(false),
            net_debug: AtomicBool::new(false),
            registry_index: Arc::new(Mutex::new(SocketRegistryIndexInner::default())),
            armed: ArmedSockets::new(custody),
            sink,
            liveness: RwLock::new(None),
            file_descriptors: RwLock::new(None),
            net_policy: RwLock::new(CoreNetPolicy::HostUnrestricted),
            #[cfg(unix)]
            waker,
            #[cfg(all(test, target_os = "linux"))]
            reactor_poll_wakeups: AtomicU64::new(0),
            #[cfg(all(test, target_os = "linux"))]
            test_hooks: ReactorTestHooks::default(),
        }
    }

    /// Configures the [`CoreNetPolicy`] enforced by this socket registry.
    pub fn set_net_policy(&self, policy: CoreNetPolicy) {
        *self
            .net_policy
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = policy;
    }

    /// Returns a clone of this registry's [`CoreNetPolicy`].
    #[must_use]
    pub fn net_policy(&self) -> CoreNetPolicy {
        self.net_policy
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Checks whether opening an OS socket is allowed (`domain_is_ip = AF_INET | AF_INET6`).
    pub fn check_net_open(&self, domain_is_ip: bool, is_raw_or_fd: bool) -> bool {
        permitted(self.net_open_verdict(domain_is_ip, is_raw_or_fd))
    }

    /// [`Self::check_net_open`], leaving the audit of a denial to the caller.
    pub(crate) fn net_open_verdict(
        &self,
        domain_is_ip: bool,
        is_raw_or_fd: bool,
    ) -> Result<(), NetDenied> {
        match self.net_policy() {
            CoreNetPolicy::HostUnrestricted => Ok(()),
            CoreNetPolicy::DenyAll { audit } => Err(NetDenied::new(audit, "open", "socket")),
            CoreNetPolicy::EgressAllowlist { .. } if domain_is_ip && !is_raw_or_fd => Ok(()),
            CoreNetPolicy::EgressAllowlist { audit, .. } => {
                let what = if is_raw_or_fd { "raw_or_fd" } else { "non_ip" };
                Err(NetDenied::new(audit, "open", what))
            }
        }
    }

    /// Checks whether binding an OS socket to `addr` is permitted.
    pub fn check_net_bind(&self, addr: Option<SocketAddr>) -> bool {
        permitted(self.net_bind_verdict(addr))
    }

    /// [`Self::check_net_bind`], leaving the audit of a denial to the caller.
    pub(crate) fn net_bind_verdict(&self, addr: Option<SocketAddr>) -> Result<(), NetDenied> {
        let audit = match self.net_policy() {
            CoreNetPolicy::HostUnrestricted => return Ok(()),
            CoreNetPolicy::DenyAll { audit } => audit,
            CoreNetPolicy::EgressAllowlist {
                allow_loopback_bind,
                audit,
                ..
            } => {
                if allow_loopback_bind && addr.is_some_and(|sa| is_strict_loopback_ip(sa.ip())) {
                    return Ok(());
                }
                audit
            }
        };
        let target = addr.map_or_else(|| "local".to_owned(), |a| a.to_string());
        Err(NetDenied::new(audit, "bind", target))
    }

    /// Returns `true` when the active network policy is `HostUnrestricted`.
    #[must_use]
    pub fn is_net_unrestricted(&self) -> bool {
        matches!(
            &*self
                .net_policy
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
            CoreNetPolicy::HostUnrestricted
        )
    }

    /// Checks whether `listen(2)` on a socket currently bound to `bound_addr` is permitted.
    /// Under `EgressAllowlist`, `allow_loopback_bind` must be true AND the socket must already
    /// be bound to a strict loopback IP (rejecting unbound `0.0.0.0:<ephemeral>` / `[::]:<ephemeral>`).
    pub fn check_net_listen(&self, bound_addr: Option<SocketAddr>) -> bool {
        permitted(self.net_listen_verdict(bound_addr))
    }

    /// [`Self::check_net_listen`], leaving the audit of a denial to the caller.
    pub(crate) fn net_listen_verdict(
        &self,
        bound_addr: Option<SocketAddr>,
    ) -> Result<(), NetDenied> {
        let audit = match self.net_policy() {
            CoreNetPolicy::HostUnrestricted => return Ok(()),
            CoreNetPolicy::DenyAll { audit } => audit,
            CoreNetPolicy::EgressAllowlist {
                allow_loopback_bind,
                audit,
                ..
            } => {
                if allow_loopback_bind
                    && bound_addr.is_some_and(|sa| is_strict_loopback_ip(sa.ip()))
                {
                    return Ok(());
                }
                audit
            }
        };
        let target = bound_addr.map_or_else(|| "unbound".to_owned(), |a| a.to_string());
        Err(NetDenied::new(audit, "listen", target))
    }

    /// Checks whether connecting or sending a datagram to `addr` is permitted BEFORE the OS syscall.
    pub fn check_net_egress(&self, op: &'static str, addr: Option<SocketAddr>) -> bool {
        permitted(self.net_egress_verdict(op, addr))
    }

    /// [`Self::check_net_egress`], leaving the audit of a denial to the caller.
    pub(crate) fn net_egress_verdict(
        &self,
        op: &'static str,
        addr: Option<SocketAddr>,
    ) -> Result<(), NetDenied> {
        self.egress_verdict(op, addr, true)
    }

    /// [`Self::net_egress_verdict`] for a send on an already connected socket,
    /// whose `connect` spent the `max_connects` allowance.
    fn connected_egress_verdict(
        &self,
        op: &'static str,
        addr: Option<SocketAddr>,
    ) -> Result<(), NetDenied> {
        self.egress_verdict(op, addr, false)
    }

    fn egress_verdict(
        &self,
        op: &'static str,
        addr: Option<SocketAddr>,
        connect_charge: bool,
    ) -> Result<(), NetDenied> {
        match self.net_policy() {
            CoreNetPolicy::HostUnrestricted => Ok(()),
            CoreNetPolicy::DenyAll { audit } => {
                let target = addr.map_or_else(|| "local".to_owned(), |a| a.to_string());
                Err(NetDenied::new(audit, op, target))
            }
            CoreNetPolicy::EgressAllowlist {
                cidrs,
                allow_ports,
                max_connects,
                connect_count,
                audit,
                ..
            } => {
                let Some(sa) = addr else {
                    return Err(NetDenied::new(audit, op, "non_ip"));
                };
                let ip = sa.ip();
                let blocked_range = is_default_blocked_egress_ip(ip);
                let allowed = (allow_ports.is_empty() || allow_ports.contains(&sa.port()))
                    && cidrs
                        .iter()
                        .any(|cidr| cidr.contains(ip) && (!blocked_range || cidr.prefix_len() > 0));
                if !allowed {
                    return Err(NetDenied::new(audit, op, sa.to_string()));
                }
                if connect_charge
                    && max_connects != u64::MAX
                    && connect_count.fetch_add(1, Ordering::AcqRel) >= max_connects
                {
                    connect_count.fetch_sub(1, Ordering::AcqRel);
                    return Err(NetDenied::new(audit, op, sa.to_string()));
                }
                Ok(())
            }
        }
    }

    /// Starts the readiness reactor thread unless it is already running.
    ///
    /// The reactor blocks inside `poll(2)` (`epoll_wait` on Linux) at 0% CPU
    /// when idle and wakes only on socket readiness or explicit select
    /// registration, cancellation, or registry drop. Every socket is published
    /// after this succeeds, so the reactor exists before any select is armed.
    /// A failure to create the wake pipe, poller, or thread leaves the
    /// reactor stopped, and the next publication tries again.
    fn ensure_reactor(self: &Arc<Self>) -> io::Result<()> {
        #[cfg(unix)]
        self.waker.start(|rx_fd| {
            #[cfg(target_os = "linux")]
            let poller = {
                let poller = crate::net::raw_sockopt::EpollPoller::new()?;
                poller.add(
                    rx_fd.as_raw_fd(),
                    libc::EPOLLIN as u32,
                    CORE_REACTOR_WAKE_TOKEN,
                )?;
                poller
            };
            let weak_reg = Arc::downgrade(self);
            let waker = Arc::clone(&self.waker);
            std::thread::Builder::new()
                .name("dreamvm-core-sock-poll".to_owned())
                .spawn(move || {
                    #[cfg(target_os = "linux")]
                    run_core_socket_reactor(weak_reg, rx_fd, poller, waker);
                    #[cfg(not(target_os = "linux"))]
                    run_core_socket_reactor(weak_reg, rx_fd, waker);
                })
                .map(drop)
        })?;
        Ok(())
    }

    fn wake_reactor(&self) {
        #[cfg(unix)]
        self.waker.wake();
    }

    /// Installs or clears the lock-free [`CoreSocketSignalSink`] callback.
    pub fn set_notification_sink(
        &self,
        sink: Option<CoreSocketSignalSink>,
    ) -> Option<CoreSocketSignalSink> {
        let mut guard = self
            .sink
            .callback
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        core::mem::replace(&mut *guard, sink)
    }

    /// Installs the process liveness query used when control passes to
    /// another process. Without one, every target is treated as live.
    pub fn set_process_liveness(&self, liveness: Option<CoreProcessLiveness>) {
        *self
            .liveness
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = liveness;
    }

    /// Installs the raw-file descriptor source used by `socket:sendfile`.
    pub fn set_file_descriptor_source(&self, source: Option<CoreFileDescriptorSource>) {
        let mapped = source.map(|src| -> CoreSendfileSourceLookup {
            Arc::new(move |id| src(id).map(dreamvm_resources::SendfileSource::OsFd))
        });
        self.set_sendfile_source_lookup(mapped);
    }

    /// Installs the `SendfileSource` lookup used by `socket:sendfile`, covering
    /// both OS file descriptors and immutable bundled archive bytes.
    pub fn set_sendfile_source_lookup(&self, source: Option<CoreSendfileSourceLookup>) {
        *self
            .file_descriptors
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = source;
    }

    fn duplicate_sendfile_source(
        &self,
        file: ColdHandleId,
    ) -> Option<dreamvm_resources::SendfileSource> {
        let source = self
            .file_descriptors
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        source.and_then(|source| source(file))
    }

    fn is_process_alive(&self, pid: RawWord) -> bool {
        // Cloned first so the callback runs without the lock.
        let liveness = self
            .liveness
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        liveness.is_none_or(|alive| alive(pid))
    }

    fn emit_notifications(&self, notes: &[CoreSocketNotification]) {
        emit_to(&self.sink, notes);
    }

    /// Returns the backing [`SharedColdResourceTable`].
    #[must_use]
    pub fn cold_table(&self) -> &SharedColdResourceTable {
        &self.table
    }

    /// Returns the count of currently open sockets.
    #[must_use]
    pub fn open_socket_count(&self) -> u64 {
        self.open_count.load(Ordering::Relaxed)
    }

    /// Returns the count of closed-socket metadata snapshots still retained by live BEAM handles.
    #[must_use]
    pub fn closed_socket_count(&self) -> u64 {
        self.closed_count.load(Ordering::Relaxed)
    }

    /// Returns cumulative opened sockets.
    #[must_use]
    pub fn total_opened_count(&self) -> u64 {
        self.total_opened.load(Ordering::Relaxed)
    }

    #[cfg(test)]
    fn insert_socket(
        self: &Arc<Self>,
        sock: Socket,
        domain: i32,
        socktype: i32,
        protocol: i32,
        owner_pid: RawWord,
    ) -> ColdRef {
        self.insert_socket_with_init(
            CoreSocketBacking::Owned(sock),
            CoreSocketInit {
                domain,
                socktype,
                protocol,
                owner_pid,
                from_fd: None,
                otp_opts: CoreSocketOtpOpts::default(),
                connected: false,
            },
        )
        .expect("publish a test socket")
    }

    /// Publishes `backing` as an open socket, first starting the readiness
    /// reactor its selects will need. Fails without publishing anything when
    /// the reactor cannot start or the socket cannot be prepared.
    fn insert_socket_with_init(
        self: &Arc<Self>,
        backing: CoreSocketBacking,
        init: CoreSocketInit,
    ) -> io::Result<ColdRef> {
        self.ensure_reactor()?;
        let owner_pid = init.owner_pid;
        let res = Arc::new(CoreSocketResource::new(
            backing,
            init,
            Arc::clone(&self.open_count),
            Arc::clone(&self.registry_index),
            self.armed.clone(),
            Arc::downgrade(&self.sink),
        )?);
        self.open_count.fetch_add(1, Ordering::Relaxed);
        self.total_opened.fetch_add(1, Ordering::Relaxed);
        let slot = CoreSocketSlot {
            state: RwLock::new(CoreSocketSlotState::Open(Arc::clone(&res))),
            closed_count: Arc::clone(&self.closed_count),
        };
        let cold = self.table.alloc_resource_immediate_drop(slot);
        let id = cold.id();
        let _ = res.id.set(id);
        let mut idx = self
            .registry_index
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        idx.insert_live(id, owner_pid);
        Ok(cold)
    }

    fn get_socket(&self, id: ColdHandleId) -> Option<Arc<CoreSocketResource>> {
        if id.kind != ColdKind::Resource {
            return None;
        }
        self.table
            .with_resource::<CoreSocketSlot, _>(id.slot_idx, id.generation, |slot| {
                let guard = slot
                    .state
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                match &*guard {
                    CoreSocketSlotState::Open(arc) => Some(Arc::clone(arc)),
                    CoreSocketSlotState::Closed(_) => None,
                }
            })
            .flatten()
    }

    fn get_closed_info(&self, id: ColdHandleId) -> Option<ClosedCoreSocketInfo> {
        if id.kind != ColdKind::Resource {
            return None;
        }
        self.table
            .with_resource::<CoreSocketSlot, _>(id.slot_idx, id.generation, |slot| {
                let guard = slot
                    .state
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                match &*guard {
                    CoreSocketSlotState::Open(_) => None,
                    CoreSocketSlotState::Closed(info) => Some(**info),
                }
            })
            .flatten()
    }

    /// Transitions a live [`CoreSocketSlot`] from `Open` to `Closed(info)` in place inside
    /// `SharedColdResourceTable` and drops the former `Arc<CoreSocketResource>` strictly outside
    /// all shard and slot locks so only `ClosedCoreSocketInfo` remains until GC sweeps all
    /// BEAM `$socket` `ColdRef`s.
    fn transition_slot_to_closed(&self, id: ColdHandleId, info: ClosedCoreSocketInfo) -> bool {
        let prev_open = self
            .table
            .with_resource::<CoreSocketSlot, _>(id.slot_idx, id.generation, |slot| {
                let mut guard = slot
                    .state
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                match &*guard {
                    CoreSocketSlotState::Open(_) => {
                        self.closed_count.fetch_add(1, Ordering::Relaxed);
                        match core::mem::replace(
                            &mut *guard,
                            CoreSocketSlotState::Closed(Box::new(info)),
                        ) {
                            CoreSocketSlotState::Open(arc) => Some(arc),
                            CoreSocketSlotState::Closed(_) => None,
                        }
                    }
                    CoreSocketSlotState::Closed(_) => None,
                }
            })
            .flatten();
        let transitioned = prev_open.is_some();
        drop(prev_open);
        transitioned
    }

    /// Completes the close that `socket:close/1` admitted, once, for the
    /// process `caller` that closed it (`essio_fin_close` refuses any other).
    fn finalize_close(&self, id: ColdHandleId, caller: RawWord) -> FinalizeClose {
        if id.kind != ColdKind::Resource {
            return FinalizeClose::NotASocket;
        }
        self.table
            .with_resource::<CoreSocketSlot, _>(id.slot_idx, id.generation, |slot| {
                let mut guard = slot
                    .state
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                match &mut *guard {
                    CoreSocketSlotState::Open(_) => FinalizeClose::StillOpen,
                    CoreSocketSlotState::Closed(info) => match &mut info.closed_by {
                        ClosedBy::Caller { pid, finalized } if !*finalized => {
                            if *pid == caller {
                                *finalized = true;
                                FinalizeClose::Finalized
                            } else {
                                FinalizeClose::InvalidState
                            }
                        }
                        _ => FinalizeClose::AlreadyClosed,
                    },
                }
            })
            .unwrap_or(FinalizeClose::NotASocket)
    }

    /// Transfers socket ownership under the socket control and reverse-index
    /// locks and re-checks `is_process_alive(new_owner)` *after* registration
    /// so a concurrent exit of `new_owner` cannot orphan the socket.
    ///
    /// Returns `Err("closed")` if the socket is closed or `Err("not_owner")`
    /// if `caller_pid` is not the current controller.
    fn transfer_owner(
        &self,
        id: ColdHandleId,
        caller_pid: RawWord,
        new_owner: RawWord,
    ) -> Result<(), &'static str> {
        let Some(arc) = self.get_socket(id) else {
            return Err("closed");
        };
        let registered = {
            let ctrl = arc.control();
            if ctrl.closed {
                return Err("closed");
            }
            let old_owner = arc.owner_pid();
            if old_owner != RawWord::NIL && caller_pid != old_owner {
                return Err("not_owner");
            }
            let mut old_referenced = false;
            if old_owner != RawWord::NIL && old_owner != new_owner {
                let mut pids = Vec::new();
                ctrl.requests.participant_pids(&mut pids);
                old_referenced = pids.contains(&old_owner)
                    || ctrl.selects.iter().any(|w| w.caller_pid == old_owner)
                    || ctrl.monitors.iter().any(|&(obs, _)| obs == old_owner)
                    || matches!(
                        ctrl.connect_state,
                        ConnectState::Connecting { pid, .. } if pid == old_owner
                    );
            }
            let mut idx = self
                .registry_index
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some((_, slot)) = idx.live_ids.get_mut(&(id.slot_idx, id.generation)) {
                *slot = new_owner;
                arc.owner_pid.store(new_owner.0, Ordering::Release);
                idx.link_pid(new_owner, id);
                if old_owner != new_owner && !old_referenced {
                    idx.unlink_pid(old_owner, id);
                }
                true
            } else {
                false
            }
        };
        drop(arc);
        if registered && !self.is_process_alive(new_owner) {
            // OTP: `esock_setopt_otp_ctrl_proc` fails to monitor a dead
            // controller and closes the descriptor, as on controller exit.
            let _ = self.retire_socket(id);
        }
        Ok(())
    }

    /// Closes the socket for `closed_by`. Only the caller that takes the
    /// descriptor from an open socket gets `true`; a racing close or a socket
    /// already closed gets `false`.
    fn retire_socket_with_reason(
        &self,
        id: ColdHandleId,
        down_reason: &'static str,
        closed_by: ClosedBy,
    ) -> bool {
        {
            let mut idx = self
                .registry_index
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let _ = idx.remove_live(id);
        }
        let mut notes = Vec::new();
        let mut retired = false;
        let mut had_selects = false;
        if let Some(arc) = self.get_socket(id) {
            let CloseWaiters {
                was_open,
                use_reg,
                states,
                selects,
                monitors,
                participant_pids,
            } = arc.close_and_take_waiters();
            had_selects = !selects.is_empty();
            if !participant_pids.is_empty() {
                let mut idx = self
                    .registry_index
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                for pid in participant_pids {
                    idx.unlink_pid(pid, id);
                }
            }
            let info = ClosedCoreSocketInfo::of(&arc, use_reg, states, closed_by);
            drop(arc);
            // Only the closer that took the descriptor moves the slot, so a
            // racing close cannot replace the record of who closed it.
            if was_open {
                self.transition_slot_to_closed(id, info);
                retired = true;
            }
            if was_open && use_reg {
                notes.push(CoreSocketNotification::Registry {
                    add: false,
                    sock: id,
                    from_pid: RawWord::NIL,
                });
            }
            for s in selects {
                notes.push(CoreSocketNotification::Abort {
                    target_pid: s.caller_pid,
                    sock: id,
                    select_ref: s.select_ref,
                    reason: "closed",
                });
            }
            notes.extend(down_notes(monitors, id, down_reason));
        }
        if retired || had_selects {
            self.wake_reactor();
        }
        self.emit_notifications(&notes);
        retired
    }

    fn retire_socket(&self, id: ColdHandleId) -> bool {
        self.retire_socket_with_reason(id, "closed", ClosedBy::Runtime)
    }

    /// [`Self::retire_socket`] for `socket:close/1`, whose caller finalizes.
    fn close_by_caller(&self, id: ColdHandleId, pid: RawWord) -> bool {
        self.retire_socket_with_reason(
            id,
            "closed",
            ClosedBy::Caller {
                pid,
                finalized: false,
            },
        )
    }

    /// Registers a socket monitor (`erlang:monitor(socket, Sock)`), whose
    /// `'DOWN'` follows when the socket closes or its last handle goes.
    pub fn monitor_socket(
        &self,
        id: ColdHandleId,
        observer_pid: RawWord,
        mon_ref: u64,
    ) -> CoreSocketMonitor {
        let Some(arc) = self.get_socket(id) else {
            return if self.get_closed_info(id).is_some() {
                CoreSocketMonitor::Closed
            } else {
                CoreSocketMonitor::NotASocket
            };
        };
        let mut ctrl = arc.control();
        if ctrl.closed {
            return CoreSocketMonitor::Closed;
        }
        ctrl.monitors.push((observer_pid, mon_ref));
        arc.link_pid(observer_pid);
        CoreSocketMonitor::Attached
    }

    /// Removes a socket monitor registration matching `mon_ref`.
    pub fn demonitor_socket(&self, id: ColdHandleId, mon_ref: u64) -> bool {
        let Some(arc) = self.get_socket(id) else {
            return false;
        };
        let mut ctrl = arc.control();
        let mut removed_pid = None;
        ctrl.monitors.retain(|&(obs, r)| {
            if r == mon_ref {
                removed_pid = Some(obs);
                false
            } else {
                true
            }
        });
        if let Some(obs) = removed_pid {
            arc.unlink_if_unreferenced(&ctrl, obs);
            true
        } else {
            false
        }
    }

    /// Fires `{'$socket', {'$socket', Sock}, select, SelectRef}` notifications for pending
    /// select waiters matching `interest` strictly outside all locks.
    pub fn notify_select_ready(&self, id: ColdHandleId, interest: CoreIoInterest) -> usize {
        let Some(arc) = self.get_socket(id) else {
            return 0;
        };
        let ready = {
            let mut ctrl = arc.control();
            arc.take_ready_waiters(&mut ctrl, &mut self.armed.lock(), interest)
        };
        self.emit_ready(id, arc, ready)
    }

    /// Sends `ready` waiters of socket `id` their select message.
    fn emit_ready(
        &self,
        id: ColdHandleId,
        arc: Arc<CoreSocketResource>,
        ready: Vec<CorePendingSelect>,
    ) -> usize {
        let notes: Vec<CoreSocketNotification> = ready
            .into_iter()
            .map(|w| CoreSocketNotification::Select {
                target_pid: w.caller_pid,
                sock: id,
                select_ref: w.select_ref,
            })
            .collect();
        let count = notes.len();
        // Let go of the socket before its owner can see the message, so a fired
        // select never outlives its notification as a hold on the socket.
        drop(arc);
        self.emit_notifications(&notes);
        count
    }

    /// Runs `take` on the owner of descriptor `key` that `find` names, with its
    /// `control` lock and the ownership state held, retrying if a select moved
    /// ownership between finding the owner and locking it. OTP likewise holds the fd
    /// lock from checking a descriptor's select through consuming it. Returns
    /// the owner and `take`'s result, to be acted on after both locks are
    /// released.
    #[cfg(unix)]
    fn with_owner<R>(
        &self,
        find: impl Fn(&FdCustodyInner) -> Option<ColdHandleId>,
        mut take: impl FnMut(&CoreSocketResource, &mut SocketControlState, &mut FdCustodyInner) -> R,
    ) -> Option<(ColdHandleId, Arc<CoreSocketResource>, R)> {
        loop {
            let id = find(&self.armed.lock())?;
            #[cfg(all(test, target_os = "linux"))]
            self.test_hooks.pause_at(&self.test_hooks.lookup);
            let Some(arc) = self.get_socket(id) else {
                // A retired owner gave the descriptor up when it closed; another
                // handle may have selected it since.
                if find(&self.armed.lock()) == Some(id) {
                    return None;
                }
                continue;
            };
            let taken = {
                let mut ctrl = arc.control();
                let mut armed = self.armed.lock();
                if find(&armed) != Some(id) {
                    continue;
                }
                take(&arc, &mut ctrl, &mut armed)
            };
            return Some((id, arc, taken));
        }
    }

    /// Delivers readiness sampled for `owner`'s watch on `key` to the waiters
    /// of the handle that has the watch now, which a select may have changed
    /// since the sample was taken (OTP resolves a polled event against the
    /// descriptor's current select).
    ///
    /// `valid` is whether the polled target still refers to its socket. It is
    /// asked as the waiters are taken: a donor closed or reused by then is
    /// invalid, not ready.
    #[cfg(unix)]
    fn dispatch_sample(
        &self,
        key: FdKey,
        owner: (ColdHandleId, WatchId),
        valid: impl Fn() -> bool,
        interest: CoreIoInterest,
    ) {
        let delivery = self.with_owner(
            |armed| armed.delivery_owner(key, owner.1),
            |arc, ctrl, armed| valid().then(|| arc.take_ready_waiters(ctrl, armed, interest)),
        );
        let invalid = match delivery {
            Some((id, arc, Some(ready))) => {
                self.emit_ready(id, arc, ready);
                false
            }
            Some((_, _, None)) => true,
            None => !self.armed.lock().is_current(key),
        };
        if invalid {
            self.fail_and_wake_invalid_poll(key, owner);
        }
    }

    /// Cancels a pending select registration by `select_ref`. Returns `true` if cancelled before
    /// readiness fired, or `false` if already sent / not pending.
    pub fn cancel_select(&self, id: ColdHandleId, select_ref: u64) -> bool {
        self.cancel_scoped(id, select_ref, None) == CoreCancel::Cancelled
    }

    /// [`Self::cancel_select`] limited to one caller's request in one queue.
    fn cancel_scoped(
        &self,
        id: ColdHandleId,
        select_ref: u64,
        scope: Option<(CoreRequestKind, RawWord)>,
    ) -> CoreCancel {
        let Some(arc) = self.get_socket(id) else {
            return CoreCancel::NotFound;
        };
        let (outcome, changed, wake, invalid_waiter) = {
            let mut ctrl = arc.control();
            let (outcome, activated) = ctrl.requests.cancel(scope, select_ref);
            // A scoped cancel stops an armed select only when it is the
            // caller's current request of the stated class.
            let stops_select = match scope {
                None => ctrl.selects.iter().any(|w| w.select_ref == select_ref),
                Some(_) => matches!(outcome, CoreRequestCancel::Current(_)),
            };
            let mut stolen = Vec::new();
            let mut claimed = false;
            // OTP stops it with `enif_select(CANCEL)`, which takes the
            // descriptor like a select: a newer select through another handle
            // is dropped, and a select of this handle's that had been stolen
            // is reported as already sent. The sync below gives the
            // descriptor up again if no select is left.
            if stops_select && let Some(key) = arc.fd_key.filter(|_| !ctrl.closed) {
                stolen = arc.claim_descriptor(&mut ctrl, &mut self.armed.lock(), key);
                claimed = true;
            }
            let before = ctrl.selects.len();
            let mut removed_select_pid = None;
            if stops_select {
                ctrl.selects.retain(|w| {
                    if w.select_ref == select_ref {
                        removed_select_pid = Some(w.caller_pid);
                        false
                    } else {
                        true
                    }
                });
            }
            let changed = ctrl.selects.len() != before;
            let mut activated_armed = false;
            let mut invalid_waiter = None;
            if let Some(next) = activated {
                if arc.push_select_locked(&mut ctrl, next, None) {
                    activated_armed = true;
                } else if !ctrl.closed {
                    invalid_waiter = Some(next);
                }
            }
            if !activated_armed {
                arc.sync_armed(&ctrl.selects);
            }
            // OTP `essio_cancel_accept_current`: the socket stops accepting once no
            // acceptor is left.
            if scope.is_some_and(|(kind, _)| kind == CoreRequestKind::Acceptor)
                && ctrl.requests.counts().2 == 0
            {
                ctrl.read_state &= !ESOCK_STATE_ACCEPTING;
            }
            let outcome_pid = match outcome {
                CoreRequestCancel::Current(p) | CoreRequestCancel::Unqueued(p) => Some(p),
                CoreRequestCancel::NotFound => None,
            };
            let stolen_pids = stolen.iter().map(|w| w.caller_pid);
            for candidate in [outcome_pid, removed_select_pid]
                .into_iter()
                .flatten()
                .chain(stolen_pids)
            {
                arc.unlink_if_unreferenced(&ctrl, candidate);
            }
            (outcome, changed, claimed || activated_armed, invalid_waiter)
        };
        drop(arc);
        let cancelled = match outcome {
            CoreRequestCancel::Unqueued(_) => CoreCancel::Cancelled,
            _ if changed => CoreCancel::Cancelled,
            CoreRequestCancel::Current(_) => CoreCancel::SelectSent,
            CoreRequestCancel::NotFound => CoreCancel::NotFound,
        };
        if changed || wake {
            self.wake_reactor();
        }
        if let Some(w) = invalid_waiter {
            self.emit_notifications(&[CoreSocketNotification::Select {
                target_pid: w.caller_pid,
                sock: id,
                select_ref: w.select_ref,
            }]);
        }
        cancelled
    }

    /// Closes all sockets owned by `dead_pid` and scrubs dead select/monitor registrations,
    /// releasing internal locks before closing OS fds or emitting notifications (`Guardrail #11`).
    ///
    /// Returns in `O(1)` with `0` socket locks and `0` reactor wakeups when `dead_pid` holds
    /// no socket ownership, waits, monitors, or pending connects.
    pub fn on_process_exit(&self, dead_pid: RawWord) -> usize {
        if dead_pid == RawWord::NIL {
            return 0;
        }
        let Some((owned_ids, other_ids)) = self
            .registry_index
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take_pid_sockets(dead_pid)
        else {
            return 0;
        };
        if owned_ids.is_empty() && other_ids.is_empty() {
            return 0;
        }

        let mut notes = Vec::new();
        let mut wake_needed = false;
        for id in other_ids {
            if let Some(arc) = self.get_socket(id) {
                let mut ctrl = arc.control();
                let activated = ctrl.requests.drop_pid(dead_pid);
                // OTP `essio_down`: with no acceptor left the socket stops accepting.
                if ctrl.requests.counts().2 == 0 {
                    ctrl.read_state &= !ESOCK_STATE_ACCEPTING;
                }
                let before_selects = ctrl.selects.len();
                ctrl.selects.retain(|w| w.caller_pid != dead_pid);
                let mut any_activated = false;
                if !ctrl.closed {
                    for next in activated {
                        if arc.push_select_locked(&mut ctrl, next, None) {
                            any_activated = true;
                        } else {
                            notes.push(CoreSocketNotification::Select {
                                target_pid: next.caller_pid,
                                sock: id,
                                select_ref: next.select_ref,
                            });
                        }
                    }
                }
                let selects_changed = ctrl.selects.len() != before_selects || any_activated;
                if selects_changed {
                    arc.sync_armed(&ctrl.selects);
                    wake_needed = true;
                }
                ctrl.monitors.retain(|&(obs, _)| obs != dead_pid);
                // OTP `essio_down`: a dead connector's connect is forgotten.
                if matches!(
                    ctrl.connect_state,
                    ConnectState::Connecting { pid, .. } if pid == dead_pid
                ) {
                    ctrl.connect_state = ConnectState::Idle;
                    ctrl.write_state &= !ESOCK_STATE_CONNECTING;
                }
            }
        }
        let mut closed_count = 0usize;
        for id in owned_ids {
            if let Some(arc) = self.get_socket(id) {
                let CloseWaiters {
                    was_open,
                    use_reg,
                    states,
                    selects,
                    monitors,
                    participant_pids,
                } = arc.close_and_take_waiters();
                if !selects.is_empty() || was_open {
                    wake_needed = true;
                }
                if !participant_pids.is_empty() {
                    let mut idx = self
                        .registry_index
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    for pid in participant_pids {
                        if pid != dead_pid {
                            idx.unlink_pid(pid, id);
                        }
                    }
                }
                let info = ClosedCoreSocketInfo::of(&arc, use_reg, states, ClosedBy::Runtime);
                drop(arc);
                // Later calls on any live handle answer `{error, closed}`, and GC sweeps
                // `ClosedCoreSocketInfo` when the last `ColdRef` drops.
                if was_open {
                    self.transition_slot_to_closed(id, info);
                    closed_count += 1;
                }
                if was_open && use_reg {
                    notes.push(CoreSocketNotification::Registry {
                        add: false,
                        sock: id,
                        from_pid: RawWord::NIL,
                    });
                }
                for s in selects {
                    if s.caller_pid != dead_pid {
                        notes.push(CoreSocketNotification::Abort {
                            target_pid: s.caller_pid,
                            sock: id,
                            select_ref: s.select_ref,
                            reason: "closed",
                        });
                    }
                }
                for (obs_pid, mon_ref) in monitors {
                    if obs_pid != dead_pid {
                        notes.push(CoreSocketNotification::Down {
                            target_pid: obs_pid,
                            mon_ref,
                            sock: id,
                            reason: "closed",
                        });
                    }
                }
            }
        }
        if wake_needed {
            self.wake_reactor();
        }
        self.emit_notifications(&notes);
        closed_count
    }

    #[cfg(unix)]
    /// Aborts every armed wait with `reason` after the reactor's poll call
    /// itself failed, so waiters get `{error, Reason}` instead of waiting on a
    /// poller that cannot report readiness. Their sockets stay open.
    fn abort_all_waits(&self, reason: &'static str) {
        let mut notes = Vec::new();
        // Only each socket's current owner has a select to abort; a stolen
        // select was already dropped.
        let owners = self.armed.lock().nif_owners();
        for (key, _, watch) in owners {
            let Some((id, arc, waiters)) = self.with_owner(
                |armed| armed.watch_owner(key, watch),
                |arc, ctrl, armed| arc.take_all_waiters(ctrl, armed),
            ) else {
                continue;
            };
            drop(arc);
            notes.extend(waiters.into_iter().map(|w| CoreSocketNotification::Abort {
                target_pid: w.caller_pid,
                sock: id,
                select_ref: w.select_ref,
                reason,
            }));
        }
        self.emit_notifications(&notes);
    }

    /// Wakes the waiters of handle `id`, whose `watch` on descriptor `key`
    /// could not be installed or reported the descriptor invalid, so each
    /// retries its operation and sees the error. Does nothing if another
    /// handle or a classic port has selected the descriptor since, even if
    /// this handle has it back: the reactor checks the new watch on its next
    /// pass, and this handle's stolen selects never fire.
    #[cfg(unix)]
    fn fail_and_wake_invalid_poll(&self, key: FdKey, (id, watch): (ColdHandleId, WatchId)) {
        let Some(arc) = self.get_socket(id) else {
            return;
        };
        let drained = {
            let mut ctrl = arc.control();
            let taken = {
                let mut armed = self.armed.lock();
                if armed.watch_owner(key, watch) != Some(id) {
                    return;
                }
                let taken = core::mem::take(&mut ctrl.selects);
                arc.sync_armed_with(&mut armed, &ctrl.selects);
                taken
            };
            *arc.poll_fd
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
            taken
        };
        let notes: Vec<CoreSocketNotification> = drained
            .into_iter()
            .map(|w| CoreSocketNotification::Select {
                target_pid: w.caller_pid,
                sock: id,
                select_ref: w.select_ref,
            })
            .collect();
        drop(arc);
        self.emit_notifications(&notes);
    }
}

impl Drop for CoreSocketRegistry {
    fn drop(&mut self) {
        #[cfg(unix)]
        self.waker.stop();
    }
}

#[cfg(target_os = "linux")]
const CORE_REACTOR_WAKE_TOKEN: u64 = u64::MAX;

/// The pause before the socket reactor polls again after its poll call failed.
#[cfg(unix)]
const CORE_REACTOR_FAILURE_BACKOFF: std::time::Duration = std::time::Duration::from_millis(10);

#[cfg(target_os = "linux")]
fn run_core_socket_reactor(
    weak_reg: Weak<CoreSocketRegistry>,
    rx_fd: std::os::fd::OwnedFd,
    mut poller: crate::net::raw_sockopt::EpollPoller,
    waker: Arc<ReactorWaker>,
) {
    const WAKE_TOKEN: u64 = CORE_REACTOR_WAKE_TOKEN;

    /// The `epoll` registration polling one descriptor for its current owner.
    struct Watch {
        id: ColdHandleId,
        watch: WatchId,
        fd: PollTargetFd,
        events: u32,
        token: u64,
    }

    /// At most one watch per descriptor, so one readiness change yields one sample.
    #[derive(Default)]
    struct Watches {
        by_key: HashMap<FdKey, Watch>,
        key_by_fd: HashMap<i32, FdKey>,
        key_by_token: HashMap<u64, FdKey>,
    }

    impl Watches {
        fn insert(&mut self, key: FdKey, watch: Watch) {
            self.key_by_fd.insert(watch.fd.raw_fd(), key);
            self.key_by_token.insert(watch.token, key);
            self.by_key.insert(key, watch);
        }

        /// Forgets `key`'s watch without touching `epoll`.
        fn detach(&mut self, key: FdKey) -> Option<Watch> {
            let watch = self.by_key.remove(&key)?;
            let fd = watch.fd.raw_fd();
            if self.key_by_fd.get(&fd) == Some(&key) {
                self.key_by_fd.remove(&fd);
            }
            self.key_by_token.remove(&watch.token);
            Some(watch)
        }

        /// Removes `key`'s watch from `poller`, returning its owner. A refused
        /// delete sets `need_rebuild`.
        fn remove(
            &mut self,
            key: FdKey,
            poller: &crate::net::raw_sockopt::EpollPoller,
            need_rebuild: &mut bool,
        ) -> Option<(ColdHandleId, WatchId)> {
            let watch = self.detach(key)?;
            delete_epoll_watch(poller, &watch.fd, need_rebuild);
            Some((watch.id, watch.watch))
        }
    }

    let mut stale_keys: Vec<(FdKey, WatchRefused)> = Vec::new();
    let mut invalid_disarms: Vec<(FdKey, (ColdHandleId, WatchId))> = Vec::new();
    // Descriptors the host had no room to watch: tried again soon.
    let mut retry_keys: Vec<FdKey> = Vec::new();
    let mut watches = Watches::default();
    let mut ready_events: Vec<crate::net::raw_sockopt::EpollReadyEvent> = Vec::new();
    let mut next_token: u64 = 1;
    let mut force_rebuild_poller = false;
    let mut last_wait_had_orphan = false;

    loop {
        if waker.is_stopped() {
            break;
        }
        #[cfg(test)]
        if let Some(reg) = weak_reg.upgrade() {
            reg.test_hooks.pause_at(&reg.test_hooks.pass);
        }
        waker.drain(&rx_fd);
        if waker.is_stopped() {
            break;
        }

        let mut need_rebuild_poller = core::mem::take(&mut force_rebuild_poller);
        invalid_disarms.clear();
        #[cfg(test)]
        let pass_number;
        {
            let Some(reg) = weak_reg.upgrade() else {
                break;
            };
            #[cfg(test)]
            {
                pass_number = reg.test_hooks.passes_started.fetch_add(1, Ordering::SeqCst) + 1;
            }
            #[cfg(test)]
            poller
                .fail_next_ctl
                .set(reg.test_hooks.fail_next_ctl.swap(0, Ordering::SeqCst));
            let mut dirty = reg.armed.lock().take_nif_dirty();
            dirty.extend(retry_keys.drain(..));
            for key in dirty {
                // Poll the descriptor for its current owner, if that owner has interest.
                let owner = reg.armed.lock().nif_owner(key);
                let wanted = owner.and_then(|(id, watch)| {
                    let arc = reg.get_socket(id)?;
                    let bits = arc.interest_bits.load(Ordering::Acquire);
                    if bits == 0 || arc.is_closed() {
                        return None;
                    }
                    let mut events: u32 = 0;
                    if (bits & INTEREST_READ) != 0 {
                        events |= libc::EPOLLIN as u32;
                    }
                    if (bits & INTEREST_WRITE) != 0 {
                        events |= libc::EPOLLOUT as u32;
                    }
                    Some((id, watch, arc, events))
                });
                #[cfg(test)]
                reg.test_hooks.pause_at(&reg.test_hooks.apply);
                let Some((id, watch_id, arc, events)) = wanted else {
                    watches.remove(key, &poller, &mut need_rebuild_poller);
                    continue;
                };

                // Same owner: only call `EPOLL_CTL_MOD` if its interest mask changed.
                if let Some(watch) = watches.by_key.get_mut(&key)
                    && watch.id == id
                {
                    watch.watch = watch_id;
                    if watch.events != events {
                        match poller.modify(watch.fd.raw_fd(), events, watch.token) {
                            Ok(()) => watch.events = events,
                            Err(err) => {
                                let refused = WatchRefused::of(&watch.fd, &err);
                                watches.remove(key, &poller, &mut need_rebuild_poller);
                                need_rebuild_poller = true;
                                match refused {
                                    WatchRefused::Invalid => {
                                        invalid_disarms.push((key, (id, watch_id)));
                                    }
                                    WatchRefused::Retry => retry_keys.push(key),
                                }
                            }
                        }
                    }
                    continue;
                }

                // A new owner replaces the watch its predecessor held on this descriptor.
                watches.remove(key, &poller, &mut need_rebuild_poller);
                let poll_fd = arc
                    .poll_fd
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .clone();
                let Some(fd) = poll_fd else {
                    invalid_disarms.push((key, (id, watch_id)));
                    continue;
                };
                let epoll_fd = fd.raw_fd();

                // Another socket's watch on this descriptor number can only remain
                // when a closed unowned ordinal was reused by another socket's
                // `Owned` polling duplicate; keep the `Owned` watch and fail the
                // dead unowned handle.
                if let Some(&other_key) = watches.key_by_fd.get(&epoll_fd) {
                    // An unowned target whose descriptor number now names
                    // another socket is dead; it must not evict that socket's
                    // watch.
                    if !fd.is_valid()
                        || (watches.by_key[&other_key].fd.is_owned() && !fd.is_owned())
                    {
                        invalid_disarms.push((key, (id, watch_id)));
                        continue;
                    }
                    if let Some(old_owner) =
                        watches.remove(other_key, &poller, &mut need_rebuild_poller)
                    {
                        invalid_disarms.push((other_key, old_owner));
                    }
                }

                let token = next_token;
                next_token = next_token.wrapping_add(1);
                if next_token == WAKE_TOKEN {
                    next_token = 1;
                }
                match add_epoll_watch_checked(&poller, &fd, events, token, &mut need_rebuild_poller)
                {
                    Ok(()) => watches.insert(
                        key,
                        Watch {
                            id,
                            watch: watch_id,
                            fd,
                            events,
                            token,
                        },
                    ),
                    Err(WatchRefused::Invalid) => invalid_disarms.push((key, (id, watch_id))),
                    Err(WatchRefused::Retry) => retry_keys.push(key),
                }
            }
            for (bad_key, bad_owner) in invalid_disarms.drain(..) {
                reg.fail_and_wake_invalid_poll(bad_key, bad_owner);
            }
        }

        let mut rebuild_failed = false;
        while need_rebuild_poller {
            need_rebuild_poller = false;
            // Never exit the reactor thread on transient `EMFILE`/`ENOMEM`: keep the
            // existing `poller` alive, mark `force_rebuild_poller = true`, and retry
            // automatically once descriptors become available.
            let Ok(new_poller) = crate::net::raw_sockopt::EpollPoller::new() else {
                force_rebuild_poller = true;
                rebuild_failed = true;
                break;
            };
            if new_poller
                .add(rx_fd.as_raw_fd(), libc::EPOLLIN as u32, WAKE_TOKEN)
                .is_err()
            {
                force_rebuild_poller = true;
                rebuild_failed = true;
                break;
            }
            stale_keys.clear();
            for (&key, watch) in &watches.by_key {
                if let Err(refused) = add_epoll_watch_checked(
                    &new_poller,
                    &watch.fd,
                    watch.events,
                    watch.token,
                    &mut need_rebuild_poller,
                ) {
                    stale_keys.push((key, refused));
                }
            }
            for (key, refused) in stale_keys.drain(..) {
                let removed = watches.detach(key);
                match (refused, removed) {
                    (WatchRefused::Retry, _) => retry_keys.push(key),
                    (WatchRefused::Invalid, Some(w)) => {
                        invalid_disarms.push((key, (w.id, w.watch)))
                    }
                    (WatchRefused::Invalid, None) => {}
                }
            }
            poller = new_poller;
        }

        if !invalid_disarms.is_empty() {
            let Some(reg) = weak_reg.upgrade() else {
                break;
            };
            for (bad_key, bad_owner) in invalid_disarms.drain(..) {
                reg.fail_and_wake_invalid_poll(bad_key, bad_owner);
            }
            continue;
        }

        #[cfg(test)]
        if let Some(reg) = weak_reg.upgrade() {
            reg.test_hooks
                .last_completed_pass
                .store(pass_number, Ordering::SeqCst);
        }
        if rebuild_failed && last_wait_had_orphan {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        let wait_timeout_ms = if force_rebuild_poller || !retry_keys.is_empty() {
            10
        } else {
            -1
        };
        #[cfg(test)]
        let injected_failure = weak_reg
            .upgrade()
            .is_some_and(|reg| reg.test_hooks.fail_next_wait.swap(false, Ordering::SeqCst));
        #[cfg(not(test))]
        let injected_failure = false;
        let waited = if injected_failure {
            Err(io::Error::from_raw_os_error(libc::EINVAL))
        } else {
            poller.wait(&mut ready_events, wait_timeout_ms)
        };
        let n = match waited {
            Ok(n) => n,
            Err(e) if e.raw_os_error() == Some(libc::EINTR) => continue,
            Err(e) => {
                // Never leave waiters on a poller that failed: abort them,
                // rebuild the poller, and keep serving later waits.
                let Some(reg) = weak_reg.upgrade() else {
                    break;
                };
                reg.abort_all_waits(io_reason(&e));
                drop(reg);
                force_rebuild_poller = true;
                std::thread::sleep(CORE_REACTOR_FAILURE_BACKOFF);
                continue;
            }
        };
        if n > 0
            && let Some(_reg) = weak_reg.upgrade()
        {
            #[cfg(test)]
            _reg.reactor_poll_wakeups.fetch_add(1, Ordering::Relaxed);
        }
        last_wait_had_orphan = false;
        if ready_events.is_empty() || waker.is_stopped() {
            continue;
        }
        let Some(reg) = weak_reg.upgrade() else {
            break;
        };
        #[cfg(test)]
        if ready_events.iter().any(|ev| ev.token != WAKE_TOKEN) {
            reg.test_hooks.pause_at(&reg.test_hooks.dispatch);
        }
        for ev in &ready_events {
            if ev.token == WAKE_TOKEN {
                continue;
            }
            let Some(&key) = watches.key_by_token.get(&ev.token) else {
                force_rebuild_poller = true;
                last_wait_had_orphan = true;
                continue;
            };
            let watch = &watches.by_key[&key];
            let rev = ev.events;
            let err_or_hup = (rev & ((libc::EPOLLERR | libc::EPOLLHUP) as u32)) != 0;
            let rd = err_or_hup || (rev & (libc::EPOLLIN as u32)) != 0;
            let wr = err_or_hup || (rev & (libc::EPOLLOUT as u32)) != 0;
            let interest = match (rd, wr) {
                (true, true) => Some(CoreIoInterest::ReadWrite),
                (true, false) => Some(CoreIoInterest::Read),
                (false, true) => Some(CoreIoInterest::Write),
                (false, false) => None,
            };
            // The sample belongs to the descriptor, not the handle this watch polled
            // for: a select since the wait may have moved its ownership.
            if let Some(i) = interest {
                reg.dispatch_sample(key, (watch.id, watch.watch), || watch.fd.is_valid(), i);
            }
        }
    }
}

#[cfg(all(unix, not(target_os = "linux")))]
fn run_core_socket_reactor(
    weak_reg: Weak<CoreSocketRegistry>,
    rx_fd: std::os::fd::OwnedFd,
    waker: Arc<ReactorWaker>,
) {
    // `(owner and its watch, descriptor, poll target, events)` for each descriptor polled.
    let mut watched: Vec<((ColdHandleId, WatchId), FdKey, PollTargetFd, libc::c_short)> =
        Vec::new();
    let mut poll_fds: Vec<libc::pollfd> = Vec::new();
    // `(polled handle and watch, descriptor, donor, revents)` for each sampled
    // descriptor. Only a donor can turn invalid.
    type PollSample = (
        (ColdHandleId, WatchId),
        FdKey,
        Option<PollTargetFd>,
        libc::c_short,
    );
    let mut ready: Vec<PollSample> = Vec::new();
    loop {
        if waker.is_stopped() {
            break;
        }
        waker.drain(&rx_fd);
        if waker.is_stopped() {
            break;
        }

        watched.clear();
        {
            let Some(reg) = weak_reg.upgrade() else {
                break;
            };
            // Each descriptor is polled once, for its current owner.
            let owners = {
                let mut custody = reg.armed.lock();
                // Every pass reads every owner.
                custody.take_nif_dirty();
                custody.nif_owners()
            };
            for (key, id, watch) in owners {
                let Some(arc) = reg.get_socket(id) else {
                    continue;
                };
                let bits = arc.interest_bits.load(Ordering::Acquire);
                if bits == 0 || arc.is_closed() {
                    continue;
                }
                let mut events: libc::c_short = 0;
                if (bits & INTEREST_READ) != 0 {
                    events |= libc::POLLIN;
                }
                if (bits & INTEREST_WRITE) != 0 {
                    events |= libc::POLLOUT;
                }
                let poll_fd = arc
                    .poll_fd
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .clone();
                let Some(fd) = poll_fd else {
                    reg.fail_and_wake_invalid_poll(key, (id, watch));
                    continue;
                };
                if !fd.is_valid() {
                    reg.fail_and_wake_invalid_poll(key, (id, watch));
                    continue;
                }
                watched.push(((id, watch), key, fd, events));
            }
        }

        poll_fds.clear();
        poll_fds.push(libc::pollfd {
            fd: rx_fd.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        });
        for (_, _, fd, events) in &watched {
            poll_fds.push(libc::pollfd {
                fd: fd.raw_fd(),
                events: *events,
                revents: 0,
            });
        }
        match crate::net::raw_sockopt::poll_ordinals(&mut poll_fds, -1) {
            Ok(_) => {}
            Err(e) if e.raw_os_error() == Some(libc::EINTR) => continue,
            Err(e) if matches!(e.raw_os_error(), Some(libc::EAGAIN | libc::ENOMEM)) => {
                std::thread::sleep(CORE_REACTOR_FAILURE_BACKOFF);
                continue;
            }
            Err(e) => {
                // Never leave waiters on a poll that keeps failing (such as
                // `EINVAL` for more watches than the descriptor limit): abort
                // them and keep serving later waits.
                let Some(reg) = weak_reg.upgrade() else {
                    break;
                };
                reg.abort_all_waits(io_reason(&e));
                drop(reg);
                std::thread::sleep(CORE_REACTOR_FAILURE_BACKOFF);
                continue;
            }
        }
        if waker.is_stopped() {
            continue;
        }
        // Copy out the samples and drop the snapshot's references to the
        // sockets it keeps open before dispatch, so a notification that closes a socket
        // closes it at once.
        ready.clear();
        ready.extend(
            watched
                .iter()
                .zip(&poll_fds[1..])
                .filter(|(_, pfd)| pfd.revents != 0)
                .map(|((owner, key, fd, _), pfd)| {
                    let donor = (!fd.is_owned()).then(|| fd.clone());
                    (*owner, *key, donor, pfd.revents)
                }),
        );
        watched.clear();
        let Some(reg) = weak_reg.upgrade() else {
            break;
        };
        // The sample belongs to the socket, not the handle it was polled for:
        // a select during the poll may have moved its ownership.
        for &(owner, key, ref donor, rev) in &ready {
            if (rev & libc::POLLNVAL) != 0
                && (rev & (libc::POLLIN | libc::POLLOUT | libc::POLLERR | libc::POLLHUP)) == 0
            {
                // A handle that selected the socket during the poll is verified
                // by the next pass instead.
                reg.fail_and_wake_invalid_poll(key, owner);
                continue;
            }
            let err_or_hup = (rev & (libc::POLLERR | libc::POLLHUP)) != 0;
            let rd = err_or_hup || (rev & libc::POLLIN) != 0;
            let wr = err_or_hup || (rev & libc::POLLOUT) != 0;
            let interest = match (rd, wr) {
                (true, true) => Some(CoreIoInterest::ReadWrite),
                (true, false) => Some(CoreIoInterest::Read),
                (false, true) => Some(CoreIoInterest::Write),
                (false, false) => None,
            };
            if let Some(i) = interest {
                let valid = || donor.as_ref().is_none_or(PollTargetFd::is_valid);
                reg.dispatch_sample(key, owner, valid, i);
            }
        }
    }
}

impl Default for CoreSocketRegistry {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// Immediate & term codec helpers (0 bounds panics, TAG_OVERFLOW / HDR_BIG_INT guarded)
// ---------------------------------------------------------------------------

#[inline(always)]
fn is_immediate_word(w: RawWord) -> bool {
    (w.0 & TAG_MASK) == TAG_SMALL || (w.0 & 0b110) == 0
}

#[inline(always)]
fn unwrap_object_word(heap: &HeapMut<'_>, w: RawWord) -> RawWord {
    if (w.0 & TAG_MASK) == TAG_OVERFLOW
        && let Some(actual) = heap
            .overflow
            .as_ref()
            .and_then(|o| o.words.get(w.ptr_index()))
            .copied()
    {
        return actual;
    }
    w
}

#[inline(always)]
fn turn_read_for<'a>(heap: &'a HeapMut<'a>) -> TurnRead<'a, 'a> {
    let ovf: &[RawWord] = heap.overflow.as_ref().map_or(&[], |o| o.words.as_slice());
    TurnRead::new([heap.young, heap.old, heap.lit, ovf], heap.bins)
}

fn atom_name_owned(atoms: &AtomTable, w: RawWord) -> Option<String> {
    let idx = if is_immediate_word(w) {
        w.as_atom()?
    } else {
        return None;
    };
    atoms.with_read_slice(|slice| slice.get(idx as usize).map(|a| a.as_str().to_owned()))
}

fn atom_eq(atoms: &AtomTable, w: RawWord, expected: &str) -> bool {
    let Some(idx) = (if is_immediate_word(w) {
        w.as_atom()
    } else {
        None
    }) else {
        return false;
    };
    atoms.with_read_slice(|slice| {
        slice
            .get(idx as usize)
            .is_some_and(|a| a.as_str() == expected)
    })
}

fn read_bool(w: RawWord) -> Option<bool> {
    if w.0 == RawWord::atom(ATOM_TRUE).0 {
        Some(true)
    } else if w.0 == RawWord::atom(ATOM_FALSE).0 {
        Some(false)
    } else {
        None
    }
}

fn read_int_i64(heap: &HeapMut<'_>, w: RawWord) -> Option<i64> {
    if is_immediate_word(w) {
        return w.as_small();
    }
    to_i64_in_heap(heap, w)
}

/// Decodes a native C `int` argument as OTP's `prim_socket` NIFs do with
/// `GET_INT`: an integer outside `i32` answers `{invalid, {integer_range, V}}`
/// (`esock_make_error_integer_range`, which carries no `error` tag), and any
/// non-integer term raises `badarg`.
fn decode_c_int<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    val: BifVal<'call>,
) -> Result<i32, BifRet<'call>> {
    if let Some(n) =
        read_int_i64(&env.ctx.heap, val.raw(BIF_RAW)).and_then(|v| i32::try_from(v).ok())
    {
        return Ok(n);
    }
    Err(if is_integer_word(&env.ctx.heap, val.raw(BIF_RAW)) {
        integer_range_error(env, val)
    } else {
        BifRet::err(BifErr::BadArg)
    })
}

/// An `sctp_assoc_t`, which OTP accepts as a signed or an unsigned 32-bit
/// integer (`decode_sctp_assoc_t`).
fn decode_sctp_assoc_id<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    val: BifVal<'call>,
) -> Result<(), BifRet<'call>> {
    let fits = read_int_i64(&env.ctx.heap, val.raw(BIF_RAW))
        .is_some_and(|v| i32::try_from(v).is_ok() || u32::try_from(v).is_ok());
    if fits {
        return Ok(());
    }
    Err(if is_integer_word(&env.ctx.heap, val.raw(BIF_RAW)) {
        integer_range_error(env, val)
    } else {
        BifRet::err(BifErr::BadArg)
    })
}

fn is_integer_word(heap: &HeapMut<'_>, w: RawWord) -> bool {
    let wu = unwrap_object_word(heap, w);
    w.as_small().is_some()
        || ((wu.0 & TAG_MASK) == TAG_BOXED
            && heap
                .object_tail(wu, TAG_BOXED)
                .and_then(|tail| tail.first())
                .is_some_and(|hdr| (hdr.0 & HDR_SUBTAG_MASK) == HDR_BIG_INT))
}

/// `{invalid, {integer_range, V}}` (`esock_make_error_integer_range`).
fn integer_range_error<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    val: BifVal<'call>,
) -> BifRet<'call> {
    let tag = RawWord::atom(env.meta.atoms.intern("integer_range"));
    let range = alloc_tuple2_raw(env.ctx, tag, val.raw(BIF_RAW));
    let invalid = alloc_tuple2_raw(
        env.ctx,
        RawWord::atom(env.meta.atoms.intern("invalid")),
        range,
    );
    BifRet::ok(env.ctx.brand_raw(invalid))
}

fn decode_msg_flags<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    flags_v: BifVal<'call>,
) -> Result<i32, BifRet<'call>> {
    decode_c_int(env, flags_v)
}

fn read_int_usize_nonneg(heap: &HeapMut<'_>, w: RawWord, max: usize) -> Result<usize, BifErr> {
    if let Some(v) = read_int_i64(heap, w) {
        if v < 0 {
            return Err(BifErr::BadArg);
        }
        let u = v as u64;
        if u > max as u64 {
            return Err(BifErr::SystemLimit);
        }
        return Ok(u as usize);
    }
    let wu = unwrap_object_word(heap, w);
    if (wu.0 & TAG_MASK) == TAG_BOXED
        && let Some(tail) = heap.object_tail(wu, TAG_BOXED)
        && let Some(hdr) = tail.first()
        && (hdr.0 & HDR_SUBTAG_MASK) == HDR_BIG_INT
    {
        return if RawWord::big_int_is_negative(hdr.0) {
            Err(BifErr::BadArg)
        } else {
            Err(BifErr::SystemLimit)
        };
    }
    Err(BifErr::BadArg)
}

fn read_tuple<'a>(heap: &'a HeapMut<'a>, w: RawWord) -> Option<&'a [RawWord]> {
    if w.0 == RawWord::EMPTY_TUPLE.0 {
        return Some(&[]);
    }
    let tail = heap.object_tail(w, TAG_TUPLE)?;
    let hdr = tail.first()?;
    if (hdr.0 & HDR_SUBTAG_MASK) != HDR_TUPLE {
        return None;
    }
    let arity = RawWord::header_payload(hdr.0);
    tail.get(1..1 + arity)
}

fn read_bin_bytes(heap: &HeapMut<'_>, w: RawWord) -> Option<Vec<u8>> {
    let read = turn_read_for(heap);
    read_binary_any_offset_capped(&read, read.brand(w), MAX_INET_IO_BYTES)
        .ok()?
        .map(BinView::into_vec)
}

fn read_iodata(ctx: &BifCtx<'_>, root: RawWord, max_bytes: usize) -> Result<Vec<u8>, BifErr> {
    let read = turn_read_for(&ctx.heap);
    if root.0 == NIL_RAW {
        return Ok(Vec::new());
    }
    if let Some(view) = read_binary_any_offset_capped(&read, read.brand(root), max_bytes)
        .map_err(BifErr::from_heap_err)?
    {
        return Ok(view.into_vec());
    }
    if ctx.as_cons(ctx.brand_raw(root)).is_none() {
        return Err(BifErr::BadArg);
    }

    let mut out = Vec::new();
    let mut stack = Vec::with_capacity(16);
    stack.push((root, 0usize, true));
    let mut elems = 0usize;

    while let Some((w, depth, is_tail)) = stack.pop() {
        if depth > MAX_INET_TERM_DEPTH || elems > MAX_INET_LIST_ELEMS {
            return Err(BifErr::SystemLimit);
        }
        elems += 1;
        if w.0 == NIL_RAW {
            continue;
        }
        if is_immediate_word(w) {
            if !is_tail
                && let Some(n) = w.as_small()
                && (0..=255).contains(&n)
            {
                if out.len() >= max_bytes {
                    return Err(BifErr::SystemLimit);
                }
                out.push(n as u8);
                continue;
            }
            return Err(BifErr::BadArg);
        }
        if let Some((hd, tl)) = ctx.as_cons(ctx.brand_raw(w)) {
            stack.push((tl.raw(BIF_RAW), depth + 1, true));
            stack.push((hd.raw(BIF_RAW), depth + 1, false));
            continue;
        }
        let room = max_bytes.saturating_sub(out.len());
        if let Some(view) = read_binary_any_offset_capped(&read, read.brand(w), room)
            .map_err(BifErr::from_heap_err)?
        {
            out.extend_from_slice(view.as_slice());
            continue;
        }
        return Err(BifErr::BadArg);
    }
    Ok(out)
}

/// OTP `enif_get_string(.., ERL_NIF_LATIN1)` into a `cap`-byte buffer, as the
/// C string that buffer holds: a proper list of bytes with fewer than `cap`
/// elements, ending at its first NUL. `None` for any other term.
fn latin1_c_string(ctx: &BifCtx<'_>, w: RawWord, cap: usize) -> Option<Vec<u8>> {
    let mut bytes = latin1_string(ctx, w, cap)?;
    truncate_at_nul(&mut bytes);
    Some(bytes)
}

fn truncate_at_nul(bytes: &mut Vec<u8>) {
    if let Some(nul) = bytes.iter().position(|&b| b == 0) {
        bytes.truncate(nul);
    }
}

/// The value OTP's `esock_setopt_str_opt` sets for a string option with a
/// `max`-byte buffer: every byte of a string that fits, or a binary up to its
/// first NUL or `max - 1` bytes. `None` for any other term.
///
/// OTP looks for that NUL past the end of a shorter binary; here the binary's
/// end ends the value.
#[cfg(target_os = "linux")]
fn str_opt_value(ctx: &BifCtx<'_>, w: RawWord, max: usize) -> Option<Vec<u8>> {
    if let Some(string) = latin1_string(ctx, w, max) {
        return Some(string);
    }
    let len = read_whole_byte_len_in_heap(&ctx.heap, w)?.min(max - 1);
    let mut bytes = read_binary_range_any_offset_in_heap(&ctx.heap, w, 0, len)?.into_vec();
    truncate_at_nul(&mut bytes);
    Some(bytes)
}

/// The bytes `enif_get_string(.., ERL_NIF_LATIN1)` stores before its final NUL,
/// including any NUL in the list itself.
fn latin1_string(ctx: &BifCtx<'_>, w: RawWord, cap: usize) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    let mut cur = w;
    while let Some((hd, tl)) = ctx.as_cons(ctx.brand_raw(cur)) {
        if bytes.len() + 1 >= cap {
            return None;
        }
        bytes.push(u8::try_from(hd.raw(BIF_RAW).as_small()?).ok()?);
        cur = tl.raw(BIF_RAW);
    }
    (cur == RawWord::NIL).then_some(bytes)
}

fn alloc_list_words(ctx: &mut BifCtx<'_>, elems: &[RawWord]) -> RawWord {
    ctx.heap.alloc_word_list(elems)
}

fn alloc_charlist(ctx: &mut BifCtx<'_>, bytes: &[u8]) -> Result<RawWord, BifErr> {
    if bytes.len() > MAX_INET_LIST_ELEMS {
        return Err(BifErr::SystemLimit);
    }
    Ok(ctx.heap.alloc_byte_list(bytes))
}

fn alloc_i64_word(heap: &mut HeapMut<'_>, v: i64) -> RawWord {
    if (SMALL_MIN..=SMALL_MAX).contains(&v) {
        RawWord::small(v)
    } else {
        from_i64(heap, v)
    }
}

fn alloc_u64_word(heap: &mut HeapMut<'_>, v: u64) -> RawWord {
    if v <= SMALL_MAX as u64 {
        RawWord::small(v as i64)
    } else {
        from_u64(heap, v)
    }
}

fn alloc_tuple2_raw(ctx: &mut BifCtx<'_>, a: RawWord, b: RawWord) -> RawWord {
    let ab = ctx.brand_raw(a);
    let bb = ctx.brand_raw(b);
    ctx.tuple2(ab, bb).raw(BIF_RAW)
}

fn alloc_tuple4_raw(
    ctx: &mut BifCtx<'_>,
    a: RawWord,
    b: RawWord,
    c: RawWord,
    d: RawWord,
) -> RawWord {
    let arr = [
        ctx.brand_raw(a),
        ctx.brand_raw(b),
        ctx.brand_raw(c),
        ctx.brand_raw(d),
    ];
    ctx.tuple(&arr).raw(BIF_RAW)
}

fn alloc_ok_tuple<'call>(ctx: &mut BifCtx<'call>, val: RawWord) -> BifRet<'call> {
    let ok = RawWord::atom(ATOM_OK);
    let w = alloc_tuple2_raw(ctx, ok, val);
    BifRet::ok(ctx.brand_raw(w))
}

fn alloc_error_word(ctx: &mut BifCtx<'_>, atoms: &AtomTable, reason: &str) -> RawWord {
    let err = RawWord::atom(atoms.intern("error"));
    let r = RawWord::atom(atoms.intern(reason));
    alloc_tuple2_raw(ctx, err, r)
}

fn alloc_error_atom<'call>(
    ctx: &mut BifCtx<'call>,
    atoms: &AtomTable,
    reason: &str,
) -> BifRet<'call> {
    let w = alloc_error_word(ctx, atoms, reason);
    BifRet::ok(ctx.brand_raw(w))
}

fn alloc_io_error<'call>(
    ctx: &mut BifCtx<'call>,
    atoms: &AtomTable,
    err: &io::Error,
) -> BifRet<'call> {
    alloc_error_atom(ctx, atoms, io_reason(err))
}

fn alloc_map_from_raw_pairs(ctx: &mut BifCtx<'_>, pairs: &[(RawWord, RawWord)]) -> RawWord {
    alloc_flatmap_pairs_raw(&mut ctx.heap, pairs).unwrap_or(RawWord::NIL)
}

fn extract_socket_handle(
    ctx: &BifCtx<'_>,
    atoms: &AtomTable,
    w: RawWord,
) -> Result<ColdHandleId, BifErr> {
    if let Some(id) = read_cold_handle_in_heap(&ctx.heap, w) {
        return Ok(id);
    }
    // Also accept `{'$socket', SRef}` or `{'$inet', Mod, {_Server, {'$socket', SRef}}}` tuples.
    if let Some(tup) = read_tuple(&ctx.heap, w) {
        if let [tag, inner] = tup
            && atom_eq(atoms, *tag, "$socket")
            && let Some(id) = read_cold_handle_in_heap(&ctx.heap, *inner)
        {
            return Ok(id);
        }
        if let [inner, _] = tup
            && let Some(id) = read_cold_handle_in_heap(&ctx.heap, *inner)
        {
            return Ok(id);
        }
        if let [tag, _mod, pair] = tup
            && atom_eq(atoms, *tag, "$inet")
        {
            if let Some(id) = read_cold_handle_in_heap(&ctx.heap, *pair) {
                return Ok(id);
            }
            if let Some([_srv, esock]) = read_tuple(&ctx.heap, *pair) {
                if let Some(id) = read_cold_handle_in_heap(&ctx.heap, *esock) {
                    return Ok(id);
                }
                if let Some([stag, inner]) = read_tuple(&ctx.heap, *esock)
                    && atom_eq(atoms, *stag, "$socket")
                    && let Some(id) = read_cold_handle_in_heap(&ctx.heap, *inner)
                {
                    return Ok(id);
                }
            }
        }
    }
    Err(BifErr::BadArg)
}

fn resolve_socket_resource<'call>(
    ctx: &mut BifCtx<'call>,
    atoms: &AtomTable,
    w: RawWord,
) -> Result<(ColdHandleId, Arc<CoreSocketResource>), BifRet<'call>> {
    let id = match extract_socket_handle(ctx, atoms, w) {
        Ok(id) => id,
        Err(e) => return Err(BifRet::err(e)),
    };
    let reg = socket_registry_from_ctx(ctx);
    if let Some(res) = reg.get_socket(id) {
        if res.is_closed() {
            return Err(alloc_error_atom(ctx, atoms, "closed"));
        }
        return Ok((id, res));
    }
    if reg.get_closed_info(id).is_some() {
        return Err(alloc_error_atom(ctx, atoms, "closed"));
    }
    Err(BifRet::err(BifErr::BadArg))
}

fn alloc_socket_handle_word(ctx: &mut BifCtx<'_>, cold: &ColdRef) -> RawWord {
    alloc_cold_handle_in_heap(&mut ctx.heap, cold)
}

/// Whether `w` is a reference, local or external, as `is_reference/1` sees it.
fn is_reference_word(heap: &HeapMut<'_>, w: RawWord) -> bool {
    let wu = unwrap_object_word(heap, w);
    (wu.0 & TAG_MASK) == TAG_BOXED
        && heap
            .object_tail(wu, TAG_BOXED)
            .and_then(|tail| tail.first())
            .is_some_and(|hdr| match hdr.0 & HDR_SUBTAG_MASK {
                HDR_LOCAL_REF => true,
                dreamvm_core_word::HDR_EXTERNAL_ID => {
                    // The kind is the header flags' low two bits, as
                    // `is_reference/1` reads them.
                    dreamvm_core_word::HeaderWord(hdr.0).flags() & 0b11
                        == dreamvm_core_word::erly_bridge::EXT_ID_KIND_REF
                }
                _ => false,
            })
}

fn parse_select_ref_id(heap: &HeapMut<'_>, w: RawWord) -> Option<u64> {
    let wu = unwrap_object_word(heap, w);
    if (wu.0 & TAG_MASK) == TAG_BOXED
        && let Some(tail) = heap.object_tail(wu, TAG_BOXED)
        && let Some(hdr) = tail.first()
        && (hdr.0 & HDR_SUBTAG_MASK) == HDR_LOCAL_REF
        && let Some(payload) = tail.get(1)
    {
        return Some(payload.0);
    }
    None
}

// ---------------------------------------------------------------------------
// SockAddr encode / decode (inet, inet6, local)
// ---------------------------------------------------------------------------

fn decode_ipv4_tuple(heap: &HeapMut<'_>, w: RawWord) -> Result<Ipv4Addr, BifErr> {
    let tup = read_tuple(heap, w).ok_or(BifErr::BadArg)?;
    let [a, b, c, d] = tup else {
        return Err(BifErr::BadArg);
    };
    let Some(a) = read_int_i64(heap, *a).and_then(|v| u8::try_from(v).ok()) else {
        return Err(BifErr::BadArg);
    };
    let Some(b) = read_int_i64(heap, *b).and_then(|v| u8::try_from(v).ok()) else {
        return Err(BifErr::BadArg);
    };
    let Some(c) = read_int_i64(heap, *c).and_then(|v| u8::try_from(v).ok()) else {
        return Err(BifErr::BadArg);
    };
    let Some(d) = read_int_i64(heap, *d).and_then(|v| u8::try_from(v).ok()) else {
        return Err(BifErr::BadArg);
    };
    Ok(Ipv4Addr::new(a, b, c, d))
}

fn decode_ipv6_tuple(heap: &HeapMut<'_>, w: RawWord) -> Result<Ipv6Addr, BifErr> {
    let tup = read_tuple(heap, w).ok_or(BifErr::BadArg)?;
    let [s0, s1, s2, s3, s4, s5, s6, s7] = tup else {
        return Err(BifErr::BadArg);
    };
    let segs = [s0, s1, s2, s3, s4, s5, s6, s7];
    let mut out = [0u16; 8];
    for (slot, word) in out.iter_mut().zip(segs.iter()) {
        let Some(v) = read_int_i64(heap, **word).and_then(|n| u16::try_from(n).ok()) else {
            return Err(BifErr::BadArg);
        };
        *slot = v;
    }
    Ok(Ipv6Addr::from(out))
}

/// The value under atom `key` in map `map_w`; `None` when the key is absent
/// or `map_w` is not a map.
fn map_lookup(heap: &HeapMut<'_>, atoms: &AtomTable, map_w: RawWord, key: &str) -> Option<RawWord> {
    let key_w = RawWord::atom(atoms.intern(key));
    let read = turn_read_for(heap);
    map_get_general(
        &read,
        Some(atoms),
        unwrap_object_word(heap, map_w),
        key_w,
        None,
    )
    .ok()
    .flatten()
}

/// Decodes a `socket:sockaddr()` map as OTP's `esock_decode_sockaddr` does:
/// the family first, then exactly the fields that family's native address
/// takes, each of which must be present.
fn decode_sockaddr(ctx: &BifCtx<'_>, atoms: &AtomTable, w: RawWord) -> Result<SockAddr, BifErr> {
    let heap = &ctx.heap;
    let field = |key: &str| map_lookup(heap, atoms, w, key).ok_or(BifErr::BadArg);
    let c_int = |key: &str| -> Result<i32, BifErr> {
        read_int_i64(heap, field(key)?)
            .and_then(|v| i32::try_from(v).ok())
            .ok_or(BifErr::BadArg)
    };
    let c_uint = |key: &str| -> Result<u32, BifErr> {
        read_int_i64(heap, field(key)?)
            .and_then(|v| u32::try_from(v).ok())
            .ok_or(BifErr::BadArg)
    };
    // `esock_decode_sockaddr_native`: `addr` is the bytes after the family,
    // as iodata (OTP's `GET_BIN` reads any iolist).
    let native = |family: i32| -> Result<SockAddr, BifErr> {
        let bytes = read_iodata(ctx, field("addr")?, 256)?;
        crate::net::raw_sockopt::native_sockaddr(family, &bytes).ok_or(BifErr::BadArg)
    };
    // OTP passes the port through `htons`, so it keeps the low 16 bits of
    // any C `int`.
    let port = || c_int("port").map(|p| p as u16);
    let family_w = field("family")?;
    if let Some(family) = read_int_i64(heap, family_w) {
        return native(i32::try_from(family).map_err(|_| BifErr::BadArg)?);
    }
    match atom_name_owned(atoms, family_w).as_deref() {
        Some("unspec") => native(libc::AF_UNSPEC),
        Some("inet") => {
            let port = port()?;
            let addr = field("addr")?;
            let ip = match atom_name_owned(atoms, addr).as_deref() {
                Some("any") => Ipv4Addr::UNSPECIFIED,
                Some("loopback") => Ipv4Addr::LOCALHOST,
                Some("broadcast") => Ipv4Addr::BROADCAST,
                Some(_) => return Err(BifErr::BadArg),
                None => decode_ipv4_tuple(heap, addr)?,
            };
            Ok(SockAddr::from(SocketAddrV4::new(ip, port)))
        }
        Some("inet6") => {
            let port = port()?;
            let flowinfo = c_uint("flowinfo")?;
            let scope_id = c_uint("scope_id")?;
            let addr = field("addr")?;
            let ip = match atom_name_owned(atoms, addr).as_deref() {
                Some("any") => Ipv6Addr::UNSPECIFIED,
                Some("loopback") => Ipv6Addr::LOCALHOST,
                Some(_) => return Err(BifErr::BadArg),
                None => decode_ipv6_tuple(heap, addr)?,
            };
            // OTP `socket_util.c` (`esock_decode_sockaddr_in6`): `sin6_flowinfo` is
            // passed verbatim without `htonl` byte-swapping.
            Ok(crate::net::raw_sockopt::sockaddr_v6_raw(
                ip, port, flowinfo, scope_id,
            ))
        }
        // `esock_decode_sockaddr_un`: `path` is iodata that fits `sun_path`.
        Some("local") => {
            let path = read_iodata(ctx, field("path")?, 256)?;
            crate::net::raw_sockopt::sendto_local_address(&path).ok_or(BifErr::BadArg)
        }
        _ => Err(BifErr::BadArg),
    }
}

fn encode_sockaddr(ctx: &mut BifCtx<'_>, atoms: &AtomTable, sa: &SockAddr) -> RawWord {
    if let Some(SocketAddr::V4(v4)) = sa.as_socket() {
        let [a, b, c, d] = v4.ip().octets();
        let ip_t = alloc_tuple4_raw(
            ctx,
            RawWord::small(i64::from(a)),
            RawWord::small(i64::from(b)),
            RawWord::small(i64::from(c)),
            RawWord::small(i64::from(d)),
        );
        let pairs = [
            (RawWord::atom(atoms.intern("addr")), ip_t),
            (
                RawWord::atom(atoms.intern("family")),
                RawWord::atom(atoms.intern("inet")),
            ),
            (
                RawWord::atom(atoms.intern("port")),
                RawWord::small(i64::from(v4.port())),
            ),
        ];
        return alloc_map_from_raw_pairs(ctx, &pairs);
    }
    if let Some((segs, port, flowinfo, scope_id)) =
        crate::net::raw_sockopt::sockaddr_v6_raw_fields(sa)
    {
        return encode_ipv6_sockaddr(ctx, atoms, segs, port, flowinfo, scope_id);
    }
    #[cfg(unix)]
    if i32::from(sa.family()) == libc::AF_UNIX {
        return encode_local_sockaddr(ctx, atoms, crate::net::raw_sockopt::local_sun_path(sa));
    }
    let pairs = [(
        RawWord::atom(atoms.intern("family")),
        RawWord::atom(atoms.intern("unspec")),
    )];
    alloc_map_from_raw_pairs(ctx, &pairs)
}

/// `esock_encode_sockaddr_un`: `sun_path` is the part of the address its
/// reported length covers. The path ends at its first zero byte, except that a
/// Linux abstract name (a leading zero) keeps the whole reported length; an
/// unnamed endpoint is the empty path.
fn encode_local_sockaddr(ctx: &mut BifCtx<'_>, atoms: &AtomTable, sun_path: &[u8]) -> RawWord {
    if sun_path.len() > 255 {
        return RawWord::atom(atoms.intern("bad_data"));
    }
    let mut len = sun_path
        .iter()
        .position(|b| *b == 0)
        .unwrap_or(sun_path.len());
    if cfg!(target_os = "linux") && len == 0 {
        len = sun_path.len();
    }
    let path_w = alloc_binary_raw(&mut ctx.heap, &sun_path[..len]);
    let pairs = [
        (
            RawWord::atom(atoms.intern("family")),
            RawWord::atom(atoms.intern("local")),
        ),
        (RawWord::atom(atoms.intern("path")), path_w),
    ];
    alloc_map_from_raw_pairs(ctx, &pairs)
}

fn encode_ipv4_sockaddr(
    ctx: &mut BifCtx<'_>,
    atoms: &AtomTable,
    octets: [u8; 4],
    port: u16,
) -> RawWord {
    let ip_t = alloc_tuple4_raw(
        ctx,
        RawWord::small(i64::from(octets[0])),
        RawWord::small(i64::from(octets[1])),
        RawWord::small(i64::from(octets[2])),
        RawWord::small(i64::from(octets[3])),
    );
    let pairs = [
        (RawWord::atom(atoms.intern("addr")), ip_t),
        (
            RawWord::atom(atoms.intern("family")),
            RawWord::atom(atoms.intern("inet")),
        ),
        (
            RawWord::atom(atoms.intern("port")),
            RawWord::small(i64::from(port)),
        ),
    ];
    alloc_map_from_raw_pairs(ctx, &pairs)
}

fn encode_ipv6_sockaddr(
    ctx: &mut BifCtx<'_>,
    atoms: &AtomTable,
    segs: [u16; 8],
    port: u16,
    flowinfo: u32,
    scope_id: u32,
) -> RawWord {
    let seg_words = [
        ctx.brand_raw(RawWord::small(i64::from(segs[0]))),
        ctx.brand_raw(RawWord::small(i64::from(segs[1]))),
        ctx.brand_raw(RawWord::small(i64::from(segs[2]))),
        ctx.brand_raw(RawWord::small(i64::from(segs[3]))),
        ctx.brand_raw(RawWord::small(i64::from(segs[4]))),
        ctx.brand_raw(RawWord::small(i64::from(segs[5]))),
        ctx.brand_raw(RawWord::small(i64::from(segs[6]))),
        ctx.brand_raw(RawWord::small(i64::from(segs[7]))),
    ];
    let ip_t = ctx.tuple(&seg_words).raw(BIF_RAW);
    let flow = alloc_u64_word(&mut ctx.heap, u64::from(flowinfo));
    let scope = alloc_u64_word(&mut ctx.heap, u64::from(scope_id));
    let pairs = [
        (RawWord::atom(atoms.intern("addr")), ip_t),
        (
            RawWord::atom(atoms.intern("family")),
            RawWord::atom(atoms.intern("inet6")),
        ),
        (RawWord::atom(atoms.intern("flowinfo")), flow),
        (
            RawWord::atom(atoms.intern("port")),
            RawWord::small(i64::from(port)),
        ),
        (RawWord::atom(atoms.intern("scope_id")), scope),
    ];
    alloc_map_from_raw_pairs(ctx, &pairs)
}

fn encode_sockaddr_owned(ctx: &mut BifCtx<'_>, atoms: &AtomTable, sa: &SockAddrOwned) -> RawWord {
    match sa {
        SockAddrOwned::V4 { port, octets } => encode_ipv4_sockaddr(ctx, atoms, *octets, *port),
        SockAddrOwned::V6 {
            port,
            segs,
            flowinfo,
            scope_id,
        } => encode_ipv6_sockaddr(ctx, atoms, *segs, *port, *flowinfo, *scope_id),
        SockAddrOwned::Other => RawWord::atom(atoms.intern("undefined")),
    }
}

// ---------------------------------------------------------------------------
// prim_socket lifecycle & data plane BIFs
// ---------------------------------------------------------------------------

fn flag_atom(on: bool) -> u32 {
    if on { ATOM_TRUE } else { ATOM_FALSE }
}

/// The `command` and `data` of a `nif_command/1` map; `badarg` when either
/// is missing, as OTP's `nif_command` answers.
fn command_fields(env: &CoreBifEnv<'_, '_, '_>, cmd: RawWord) -> Option<(RawWord, RawWord)> {
    Some((
        map_field(env, cmd, "command")?,
        map_field(env, cmd, "data")?,
    ))
}

/// Raises `{invalid, {What, Term}}`, OTP's `esock_raise_invalid`.
fn raise_invalid_of<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    what: &str,
    term: RawWord,
) -> BifRet<'call> {
    let detail = alloc_tuple2_raw(env.ctx, RawWord::atom(env.meta.atoms.intern(what)), term);
    let reason = alloc_tuple2_raw(
        env.ctx,
        RawWord::atom(env.meta.atoms.intern("invalid")),
        detail,
    );
    raise_cold_raw(ExcClass::Error, reason)
}

/// `prim_socket:nif_command/1`: sets the `debug`, `socket_debug`, or
/// `use_registry` flag. OTP: `esock_command`, which passes any other command
/// to the I/O backend; the Unix backend's `essio_command` answers `ok` for it.
pub fn cbif_prim_socket_nif_command_1<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [cmd] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let Some((command, data)) = command_fields(env, cmd.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    let reg = socket_registry_from_env(env);
    let flag = match atom_name_owned(env.meta.atoms, command).as_deref() {
        Some("debug") => &reg.debug,
        Some("socket_debug") => &reg.socket_debug,
        Some("use_registry") => &reg.default_use_registry,
        _ => return BifRet::ok(env.ctx.brand_raw(RawWord::atom(ATOM_OK))),
    };
    let Some(on) = read_bool(data) else {
        return raise_invalid_of(env, "data", data);
    };
    flag.store(on, Ordering::Release);
    BifRet::ok(env.ctx.brand_raw(RawWord::atom(ATOM_OK)))
}

/// `prim_net:nif_command/1`: sets `prim_net`'s `debug` flag, its only
/// command. OTP: `enet_command`.
pub fn cbif_prim_net_nif_command_1<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [cmd] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let Some((command, data)) = command_fields(env, cmd.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    if !atom_eq(env.meta.atoms, command, "debug") {
        return raise_invalid_of(env, "command", command);
    }
    let Some(on) = read_bool(data) else {
        return raise_invalid_of(env, "data", data);
    };
    socket_registry_from_env(env)
        .net_debug
        .store(on, Ordering::Release);
    BifRet::ok(env.ctx.brand_raw(RawWord::atom(ATOM_OK)))
}

/// The name OTP's `esock_encode_domain` gives `domain`, if it has one.
fn domain_name(domain: i32) -> Option<&'static str> {
    match domain {
        libc::AF_INET => Some("inet"),
        libc::AF_INET6 => Some("inet6"),
        libc::AF_UNIX => Some("local"),
        libc::AF_UNSPEC => Some("unspec"),
        _ => None,
    }
}

/// The name OTP's `esock_encode_type` gives `socktype`, if it has one.
fn type_name(socktype: i32) -> Option<&'static str> {
    match socktype {
        libc::SOCK_STREAM => Some("stream"),
        libc::SOCK_DGRAM => Some("dgram"),
        libc::SOCK_RAW => Some("raw"),
        libc::SOCK_SEQPACKET => Some("seqpacket"),
        libc::SOCK_RDM => Some("rdm"),
        _ => None,
    }
}

/// OTP `esock_encode_domain`: the domain's name, or its number when it has none.
fn domain_term(atoms: &AtomTable, domain: i32) -> RawWord {
    domain_name(domain).map_or(RawWord::small(i64::from(domain)), |name| {
        RawWord::atom(atoms.intern(name))
    })
}

/// OTP `esock_encode_type`: the type's name, or its number when it has none.
fn type_term(atoms: &AtomTable, socktype: i32) -> RawWord {
    type_name(socktype).map_or(RawWord::small(i64::from(socktype)), |name| {
        RawWord::atom(atoms.intern(name))
    })
}

/// OTP `esock_decode_domain`: `inet`, `inet6`, `local`, `unspec`, or a C
/// `int` taken as a native domain.
fn parse_domain(heap: &HeapMut<'_>, atoms: &AtomTable, w: RawWord) -> Option<i32> {
    match atom_name_owned(atoms, w).as_deref() {
        Some("inet") => Some(libc::AF_INET),
        Some("inet6") => Some(libc::AF_INET6),
        Some("local") => Some(libc::AF_UNIX),
        Some("unspec") => Some(libc::AF_UNSPEC),
        Some(_) => None,
        None => read_int_i64(heap, w).and_then(|v| i32::try_from(v).ok()),
    }
}

/// OTP `esock_decode_type`: `stream`, `dgram`, `raw`, `seqpacket`, or a C
/// `int` taken as a native type.
fn parse_type(heap: &HeapMut<'_>, atoms: &AtomTable, w: RawWord) -> Option<i32> {
    match atom_name_owned(atoms, w).as_deref() {
        Some("stream") => Some(libc::SOCK_STREAM),
        Some("dgram") => Some(libc::SOCK_DGRAM),
        Some("raw") => Some(libc::SOCK_RAW),
        Some("seqpacket") => Some(libc::SOCK_SEQPACKET),
        Some(_) => None,
        None => read_int_i64(heap, w).and_then(|v| i32::try_from(v).ok()),
    }
}

/// Returns `true` if `ip` is strictly loopback (`127.0.0.0/8`, `::1`, or `::ffff:127.0.0.0/104`).
#[inline]
fn is_strict_loopback_ip(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v4) => v4.is_loopback(),
        std::net::IpAddr::V6(v6) => {
            v6.is_loopback() || v6.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback())
        }
    }
}

/// `prim_socket:nif_open/4` (`(Domain, Type, Protocol, Opts) -> {ok, SRef} |
/// {error, Reason} | {invalid, domain | type}`), checking its arguments in
/// OTP `nif_open`'s order before creating the socket. `prim_socket` passes
/// the protocol as a number.
pub fn cbif_prim_socket_nif_open_4<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [dom_v, typ_v, proto_v, opts_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let proto_raw = match decode_c_int(env, *proto_v) {
        Ok(p) => p,
        Err(ret) => return ret,
    };
    if !is_map_word(env, opts_v.raw(BIF_RAW)) {
        return BifRet::err(BifErr::BadArg);
    }
    let Some(dom_raw) = parse_domain(&env.ctx.heap, env.meta.atoms, dom_v.raw(BIF_RAW)) else {
        return alloc_nif_invalid(env.ctx, env.meta.atoms, "domain");
    };
    let Some(typ_raw) = parse_type(&env.ctx.heap, env.meta.atoms, typ_v.raw(BIF_RAW)) else {
        return alloc_nif_invalid(env.ctx, env.meta.atoms, "type");
    };
    let (domain, socktype) = (Domain::from(dom_raw), Type::from(typ_raw));
    let proto = (proto_raw != 0).then(|| Protocol::from(proto_raw));
    let reg = socket_registry_from_env(env);
    // A restricted policy admits only the plain stream, datagram, and
    // seqpacket types; a native type number with modifier bits counts as raw.
    let plain_type = matches!(
        typ_raw,
        libc::SOCK_STREAM | libc::SOCK_DGRAM | libc::SOCK_SEQPACKET
    );
    if !reg.check_net_open(
        matches!(dom_raw, libc::AF_INET | libc::AF_INET6),
        !plain_type,
    ) {
        return alloc_error_atom(env.ctx, env.meta.atoms, "eacces");
    }
    // OTP `open_get_netns`: a binary `netns`, at any bit offset and of any
    // length, names the namespace file; any other value is ignored.
    // `prim_socket:open/4` has already encoded a string path to a binary.
    let netns = map_field(env, opts_v.raw(BIF_RAW), "netns").and_then(|w| {
        let read = turn_read_for(&env.ctx.heap);
        read_binary_bytes_any_offset(&read, read.brand(w))
    });
    let created = match netns {
        None => Socket::new(domain, socktype, proto),
        Some(_) if !reg.is_net_unrestricted() => Err(io::Error::from_raw_os_error(libc::EACCES)),
        // Opening the namespace file can wait (a FIFO's open waits for a
        // writer), so the socket is made on the dirty I/O pool.
        #[cfg(target_os = "linux")]
        Some(path) => {
            return run_dirty_job(
                env,
                args,
                TypedDirtySchedule::Io,
                move || {
                    let created = crate::net::in_network_namespace(&path, || {
                        Socket::new(domain, socktype, proto)
                    });
                    (dom_raw, typ_raw, proto_raw, created)
                },
                finish_open_4,
            );
        }
        #[cfg(not(target_os = "linux"))]
        Some(_) => Socket::new(domain, socktype, proto),
    };
    finish_open_4(env, args, (dom_raw, typ_raw, proto_raw, created))
}

/// Registers a socket `nif_open/4` created, or answers its creation error.
fn finish_open_4<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
    (dom_raw, typ_raw, proto_raw, created): (i32, i32, i32, io::Result<Socket>),
) -> BifRet<'call> {
    let opts_v = args[3];
    let reg = socket_registry_from_env(env);
    match created {
        Ok(sock) => {
            let option = |key| map_field(env, opts_v.raw(BIF_RAW), key).and_then(read_bool);
            let use_reg = option("use_registry")
                .unwrap_or_else(|| reg.default_use_registry.load(Ordering::Acquire));
            // OTP `essio_open4`: the `socket_debug` command sets the default.
            let debug = option("debug").unwrap_or_else(|| reg.socket_debug.load(Ordering::Acquire));
            // OTP `essio_open4`: a default protocol is read back from the
            // kernel, so an inet stream reports `tcp`; a local socket keeps 0.
            let protocol = proto_raw;
            #[cfg(target_os = "linux")]
            let protocol = if protocol == 0 {
                let mut buf = [0u8; 4];
                if let Ok(4) =
                    raw_getsockopt_into(sock.as_fd(), libc::SOL_SOCKET, libc::SO_PROTOCOL, &mut buf)
                {
                    i32::from_ne_bytes(buf)
                } else {
                    protocol
                }
            } else {
                protocol
            };
            let cold = reg.insert_socket_with_init(
                CoreSocketBacking::Owned(sock),
                CoreSocketInit {
                    domain: dom_raw,
                    socktype: typ_raw,
                    protocol,
                    owner_pid: env.meta.self_pid,
                    from_fd: None,
                    otp_opts: CoreSocketOtpOpts {
                        debug,
                        use_registry: use_reg,
                        ..CoreSocketOtpOpts::default()
                    },
                    connected: false,
                },
            );
            let cold = match cold {
                Ok(cold) => cold,
                Err(e) => return alloc_io_error(env.ctx, env.meta.atoms, &e),
            };
            let id = cold.id();
            if use_reg {
                reg.emit_notifications(&[CoreSocketNotification::Registry {
                    add: true,
                    sock: id,
                    from_pid: env.meta.self_pid,
                }]);
            }
            let h = alloc_socket_handle_word(env.ctx, &cold);
            alloc_ok_tuple(env.ctx, h)
        }
        Err(e) => alloc_io_error(env.ctx, env.meta.atoms, &e),
    }
}

/// `prim_socket:nif_open/2` (`(FD, Opts)`): adopt a caller descriptor, via a
/// fresh `fcntl(F_DUPFD_CLOEXEC, 0)` duplicate by default or directly when
/// `dup => false`. Domain, type, and protocol come from the descriptor, falling
/// back to the options. OTP: `nif_open` / `essio_open_with_fd`.
pub fn cbif_prim_socket_nif_open_2<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    nif_open_2_with_dup(env, args, crate::net::raw_sockopt::duplicate_descriptor)
}

fn nif_open_2_with_dup<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
    dup_fd: impl FnOnce(i32) -> std::io::Result<std::os::fd::OwnedFd>,
) -> BifRet<'call> {
    let [fd_v, opts_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let fd = match decode_c_int(env, *fd_v) {
        Ok(fd) => fd,
        Err(ret) => return ret,
    };
    let opts_w = opts_v.raw(BIF_RAW);
    if !is_map_word(env, opts_w) {
        return BifRet::err(BifErr::BadArg);
    }
    let reg = socket_registry_from_env(env);
    if !reg.check_net_open(true, true) {
        return alloc_error_atom(env.ctx, env.meta.atoms, "eacces");
    }
    let bool_option = |name: &str, default: bool| {
        map_field(env, opts_w, name)
            .and_then(read_bool)
            .unwrap_or(default)
    };
    let duplicate = bool_option("dup", true);
    let use_registry = bool_option(
        "use_registry",
        reg.default_use_registry.load(Ordering::Acquire),
    );
    let debug = bool_option("debug", reg.socket_debug.load(Ordering::Acquire));

    // Pin the donor for metadata probes in either mode. OTP defers EBADF
    // until after domain and type validation when these are given as hints.
    let probe = if duplicate {
        dup_fd(fd)
    } else {
        crate::net::raw_sockopt::duplicate_descriptor(fd)
    };
    if let Err(ref e) = probe
        && e.raw_os_error() != Some(libc::EBADF)
    {
        return alloc_io_error(env.ctx, env.meta.atoms, e);
    }
    let probe_fd = probe.as_ref().ok().map(AsRawFd::as_raw_fd);
    let host = |opt| {
        let raw = probe_fd?;
        crate::net::raw_sockopt::raw_getsockopt_int_ordinal(raw, libc::SOL_SOCKET, opt).ok()
    };
    let option_atom =
        |name: &str| map_field(env, opts_w, name).and_then(|w| atom_name_owned(env.meta.atoms, w));
    #[cfg(not(target_os = "linux"))]
    let domain: Option<i32> = None;
    #[cfg(target_os = "linux")]
    let domain = host(libc::SO_DOMAIN);
    let domain = domain
        .filter(|d| matches!(*d, libc::AF_INET | libc::AF_INET6 | libc::AF_UNIX))
        .or_else(|| match option_atom("domain").as_deref() {
            Some("inet") => Some(libc::AF_INET),
            Some("inet6") => Some(libc::AF_INET6),
            Some("local") => Some(libc::AF_UNIX),
            _ => None,
        });
    let Some(domain) = domain else {
        return alloc_nif_invalid(env.ctx, env.meta.atoms, "domain");
    };
    let socktype = host(libc::SO_TYPE)
        .filter(|t| {
            matches!(
                *t,
                libc::SOCK_STREAM | libc::SOCK_DGRAM | libc::SOCK_SEQPACKET | libc::SOCK_RAW
            )
        })
        .or_else(|| match option_atom("type").as_deref() {
            Some("stream") => Some(libc::SOCK_STREAM),
            Some("dgram") => Some(libc::SOCK_DGRAM),
            Some("seqpacket") => Some(libc::SOCK_SEQPACKET),
            Some("raw") => Some(libc::SOCK_RAW),
            _ => None,
        });
    let Some(socktype) = socktype else {
        return alloc_nif_invalid(env.ctx, env.meta.atoms, "type");
    };
    #[cfg(not(target_os = "linux"))]
    let protocol: Option<i32> = None;
    #[cfg(target_os = "linux")]
    let protocol = host(libc::SO_PROTOCOL);
    let protocol = protocol
        .or_else(|| {
            map_field(env, opts_w, "protocol")
                .and_then(|w| read_int_i64(&env.ctx.heap, w))
                .and_then(|v| i32::try_from(v).ok())
        })
        .unwrap_or(0);
    // OTP restores CONNECTED only; BOUND and LISTENING follow this
    // handle's own bind and listen calls.
    let connected =
        probe_fd.is_some_and(|fd| crate::net::raw_sockopt::peer_sockaddr_ordinal(fd).is_ok());
    let backing = if duplicate {
        match probe {
            Ok(owned) => CoreSocketBacking::Owned(Socket::from(owned)),
            Err(e) => return alloc_io_error(env.ctx, env.meta.atoms, &e),
        }
    } else if let Some(probe_fd) = probe_fd {
        #[cfg(unix)]
        let origin = match crate::net::raw_sockopt::fd_inode_identity(probe_fd) {
            Ok(identity) => Some(identity),
            Err(e) => return alloc_io_error(env.ctx, env.meta.atoms, &e),
        };
        #[cfg(not(unix))]
        let origin = {
            let _ = probe_fd;
            None
        };
        CoreSocketBacking::Unowned(fd, origin)
    } else {
        // Explicit hints permit an already closed donor. Report its original
        // ordinal, but never direct I/O to its next use.
        CoreSocketBacking::Unowned(-1, None)
    };
    let cold = reg.insert_socket_with_init(
        backing,
        CoreSocketInit {
            domain,
            socktype,
            protocol,
            owner_pid: env.meta.self_pid,
            from_fd: Some(CoreSocketFromFd {
                fd,
                duplicated: duplicate,
            }),
            otp_opts: CoreSocketOtpOpts {
                debug,
                use_registry,
                ..CoreSocketOtpOpts::default()
            },
            connected,
        },
    );
    let cold = match cold {
        Ok(cold) => cold,
        Err(e) => return alloc_io_error(env.ctx, env.meta.atoms, &e),
    };
    let id = cold.id();
    if !duplicate && let Some(probe_fd) = probe_fd {
        // OTP enables O_NONBLOCK best-effort. The verified probe duplicate
        // already shares the donor's open file description without needing
        // another descriptor slot.
        crate::net::raw_sockopt::set_nonblocking_best_effort_ordinal(probe_fd);
    }
    if use_registry {
        reg.emit_notifications(&[CoreSocketNotification::Registry {
            add: true,
            sock: id,
            from_pid: env.meta.self_pid,
        }]);
    }
    let h = alloc_socket_handle_word(env.ctx, &cold);
    alloc_ok_tuple(env.ctx, h)
}

/// `prim_socket:nif_bind/2` (`(SRef, SockAddr) -> ok | {error, Reason}`)
pub fn cbif_prim_socket_nif_bind_2<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [sock_v, addr_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let (_id, res) = match resolve_socket_resource(env.ctx, env.meta.atoms, sock_v.raw(BIF_RAW)) {
        Ok(p) => p,
        Err(ret) => return ret,
    };
    // OTP answers `{invalid, sockaddr}` for any address it cannot decode.
    let Ok(sa) = decode_sockaddr(env.ctx, env.meta.atoms, addr_v.raw(BIF_RAW)) else {
        return alloc_nif_invalid(env.ctx, env.meta.atoms, "sockaddr");
    };
    if !socket_registry_from_env(env).check_net_bind(sa.as_socket()) {
        return alloc_error_atom(env.ctx, env.meta.atoms, "eacces");
    }
    let guard = res
        .inner
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(sock) = guard.as_ref() else {
        return alloc_error_atom(env.ctx, env.meta.atoms, "closed");
    };
    match sock.bind(&sa) {
        Ok(()) => {
            res.set_read_state(ESOCK_STATE_BOUND);
            BifRet::ok(env.ctx.brand_raw(RawWord::atom(ATOM_OK)))
        }
        Err(e) => alloc_io_error(env.ctx, env.meta.atoms, &e),
    }
}

/// `prim_socket:nif_bind/3` (`(SRef, Addrs, Action)`): multi-address SCTP
/// `sctp_bindx` operation. Matches pinned OTP 29.1.2 (`!HAVE_SCTP_H`): raises
/// `error:badarg` for non-socket terms and `error:notsup` for any known live
/// or closed socket handle.
pub fn cbif_prim_socket_nif_bind_3<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [sock_v, _addrs_v, _action_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let id = match extract_socket_handle(env.ctx, env.meta.atoms, sock_v.raw(BIF_RAW)) {
        Ok(id) => id,
        Err(e) => return BifRet::err(e),
    };
    let reg = socket_registry_from_env(env);
    if reg.get_socket(id).is_none() && reg.get_closed_info(id).is_none() {
        return BifRet::err(BifErr::BadArg);
    }
    raise_cold_raw(
        ExcClass::Error,
        RawWord::atom(env.meta.atoms.intern("notsup")),
    )
}

/// `prim_socket:nif_listen/2` (`(SRef, Backlog) -> ok | {error, Reason}`)
pub fn cbif_prim_socket_nif_listen_2<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [sock_v, backlog_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let id = match extract_socket_handle(env.ctx, env.meta.atoms, sock_v.raw(BIF_RAW)) {
        Ok(id) => id,
        Err(e) => return BifRet::err(e),
    };
    let reg = socket_registry_from_env(env);
    let res_opt = reg.get_socket(id);
    if res_opt.is_none() && reg.get_closed_info(id).is_none() {
        return BifRet::err(BifErr::BadArg);
    }
    let backlog = match decode_c_int(env, *backlog_v) {
        Ok(b) => b,
        Err(ret) => return ret,
    };
    let Some(res) = res_opt.filter(|r| !r.is_closed()) else {
        return alloc_error_atom(env.ctx, env.meta.atoms, "closed");
    };
    if !reg.is_net_unrestricted() {
        let bound_sa = {
            let guard = res
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(sock) = guard.as_ref() else {
                return alloc_error_atom(env.ctx, env.meta.atoms, "closed");
            };
            sock.local_addr().ok().and_then(|a| a.as_socket())
        };
        if !reg.check_net_listen(bound_sa) {
            return alloc_error_atom(env.ctx, env.meta.atoms, "eacces");
        }
    }
    let guard = res
        .inner
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(sock) = guard.as_ref() else {
        return alloc_error_atom(env.ctx, env.meta.atoms, "closed");
    };
    match sock.listen(backlog) {
        Ok(()) => {
            res.set_read_state(ESOCK_STATE_LISTENING);
            BifRet::ok(env.ctx.brand_raw(RawWord::atom(ATOM_OK)))
        }
        Err(e) => alloc_io_error(env.ctx, env.meta.atoms, &e),
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_socket_would_block<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    res: &CoreSocketResource,
    op: CoreIoOp,
    interest: CoreIoInterest,
    select_ref: Option<u64>,
) -> BifRet<'call> {
    if res.is_closed() {
        return alloc_error_atom(env.ctx, env.meta.atoms, "closed");
    }
    if res.raw_fd < 0 || !res.has_valid_poll_target() {
        return alloc_io_error(
            env.ctx,
            env.meta.atoms,
            &io::Error::from_raw_os_error(libc::EBADF),
        );
    }
    // OTP's NIFs answer `select` and arm the caller's select handle, so the
    // caller gets `{'$socket', Sock, select, Ref}` on readiness. `prim_socket`
    // always passes a handle to an operation that can wait.
    let Some(ref_id) = select_ref else {
        return BifRet::err(BifErr::BadArg);
    };
    let waiter = CorePendingSelect {
        caller_pid: env.meta.self_pid,
        interest,
        select_ref: ref_id,
    };
    if !res.register_operation_select(waiter, Some(op)) {
        if res.is_closed() {
            return alloc_error_atom(env.ctx, env.meta.atoms, "closed");
        }
        return alloc_io_error(
            env.ctx,
            env.meta.atoms,
            &io::Error::from_raw_os_error(libc::EBADF),
        );
    }
    res.counters.waited(op);
    let reg = socket_registry_from_env(env);
    reg.wake_reactor();
    BifRet::ok(
        env.ctx
            .brand_raw(RawWord::atom(env.meta.atoms.intern("select"))),
    )
}

/// `{ok, Value}`, or with `{otp, select_read}` and a select handle,
/// `{select_read, Value}` with a read select armed for the next data, as
/// OTP's `recv_check_select` does.
fn alloc_received<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    res: &CoreSocketResource,
    select_ref: Option<u64>,
    value: RawWord,
) -> BifRet<'call> {
    let select_read = res.control().otp_opts.select_read;
    let Some(ref_id) = select_ref.filter(|_| select_read) else {
        return alloc_ok_tuple(env.ctx, value);
    };
    if !res.register_select(CorePendingSelect {
        caller_pid: env.meta.self_pid,
        interest: CoreIoInterest::Read,
        select_ref: ref_id,
    }) {
        return alloc_ok_tuple(env.ctx, value);
    }
    let reg = socket_registry_from_env(env);
    reg.wake_reactor();
    let tag = RawWord::atom(env.meta.atoms.intern("select_read"));
    let tup = alloc_tuple2_raw(env.ctx, tag, value);
    BifRet::ok(env.ctx.brand_raw(tup))
}

/// `prim_socket:nif_accept/2` (`(ListenSRef, AccRef) -> {ok, ConnSRef} | select | {error, Reason}`)
pub fn cbif_prim_socket_nif_accept_2<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let (Some(sock_v), Some(ref_v)) = (args.first(), args.get(1)) else {
        return cbif_prim_socket_nif_accept_2_now(env, args);
    };
    queued_request(env, CoreRequestKind::Acceptor, *sock_v, *ref_v, |env| {
        cbif_prim_socket_nif_accept_2_now(env, args)
    })
}

/// [`cbif_prim_socket_nif_accept_2`] once the caller holds the acceptor turn.
fn cbif_prim_socket_nif_accept_2_now<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [sock_v, ref_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let (_id, res) = match resolve_socket_resource(env.ctx, env.meta.atoms, sock_v.raw(BIF_RAW)) {
        Ok(p) => p,
        Err(ret) => return ret,
    };
    let select_ref = parse_select_ref_id(&env.ctx.heap, ref_v.raw(BIF_RAW));
    let accepted = {
        let guard = res
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(sock) = guard.as_ref() else {
            return alloc_error_atom(env.ctx, env.meta.atoms, "closed");
        };
        sock.accept()
    };
    res.counters.accept_tried(match &accepted {
        Ok(_) => Some(true),
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => None,
        Err(_) => Some(false),
    });
    match accepted {
        Ok(conn_sock) => {
            let (debug, iow, rcvbuf, rcvctrlbuf, sndctrlbuf, use_reg, select_read) = {
                let mut ctrl = res.control();
                ctrl.read_state &= !ESOCK_STATE_ACCEPTING;
                let p = &ctrl.otp_opts;
                (
                    p.debug,
                    p.iow,
                    p.rcvbuf,
                    p.rcvctrlbuf,
                    p.sndctrlbuf,
                    p.use_registry,
                    p.select_read,
                )
            };
            let reg = socket_registry_from_env(env);
            let child = reg.insert_socket_with_init(
                CoreSocketBacking::Owned(conn_sock),
                CoreSocketInit {
                    domain: res.domain,
                    socktype: res.socktype,
                    protocol: res.protocol,
                    owner_pid: env.meta.self_pid,
                    from_fd: None,
                    otp_opts: CoreSocketOtpOpts {
                        debug,
                        iow,
                        rcvbuf,
                        rcvctrlbuf,
                        sndctrlbuf,
                        use_registry: use_reg,
                        select_read,
                        meta: None,
                    },
                    connected: true,
                },
            );
            let child = match child {
                Ok(child) => child,
                Err(e) => return alloc_io_error(env.ctx, env.meta.atoms, &e),
            };
            let child_id = child.id();
            if use_reg {
                reg.emit_notifications(&[CoreSocketNotification::Registry {
                    add: true,
                    sock: child_id,
                    from_pid: env.meta.self_pid,
                }]);
            }
            let h = alloc_socket_handle_word(env.ctx, &child);
            alloc_ok_tuple(env.ctx, h)
        }
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
            if res.control().read_state & ESOCK_STATE_ACCEPTING != 0 {
                res.counters.accept_rewaited();
            }
            handle_socket_would_block(
                env,
                &res,
                CoreIoOp::Accept,
                CoreIoInterest::Read,
                select_ref,
            )
        }
        Err(e) => alloc_io_error(env.ctx, env.meta.atoms, &e),
    }
}

/// `prim_socket:nif_connect/3` (`(SRef, ConnectRef, SockAddr) -> ok | select |
/// {invalid, sockaddr} | {error, Reason}`)
pub fn cbif_prim_socket_nif_connect_3<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [sock_v, a1_v, a2_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let (_id, res) = match resolve_socket_resource(env.ctx, env.meta.atoms, sock_v.raw(BIF_RAW)) {
        Ok(p) => p,
        Err(ret) => return ret,
    };
    let (ref_raw, addr_raw) = (a1_v.raw(BIF_RAW), a2_v.raw(BIF_RAW));
    // OTP `nif_connect` checks the handle before the address.
    if !is_reference_word(&env.ctx.heap, ref_raw) {
        return BifRet::err(BifErr::BadArg);
    }
    // OTP answers `{invalid, sockaddr}` for any address it cannot decode.
    let Ok(sa) = decode_sockaddr(env.ctx, env.meta.atoms, addr_raw) else {
        return alloc_nif_invalid(env.ctx, env.meta.atoms, "sockaddr");
    };
    if !socket_registry_from_env(env).check_net_egress("connect", sa.as_socket()) {
        return alloc_error_atom(env.ctx, env.meta.atoms, "eacces");
    }
    let select_ref = parse_select_ref_id(&env.ctx.heap, ref_raw);
    let prev_connect_state = {
        let mut ctrl = res.control();
        if ctrl.closed {
            return alloc_error_atom(env.ctx, env.meta.atoms, "closed");
        }
        match ctrl.connect_state {
            ConnectState::Connecting { pid, .. } if pid == env.meta.self_pid => {
                drop(ctrl);
                return finish_connect(env, &res);
            }
            ConnectState::Connecting { .. } => {
                return alloc_error_atom(env.ctx, env.meta.atoms, "already");
            }
            prev @ (ConnectState::Idle | ConnectState::Connected) => {
                // Claim the connecting slot atomically before releasing `control`
                // so a concurrent `connect/3` from another process observes `already`.
                ctrl.connect_state = ConnectState::Connecting {
                    pid: env.meta.self_pid,
                    select_ref: select_ref.unwrap_or(0),
                    ready: false,
                };
                prev
            }
        }
    };
    let conn_res = {
        let guard = res
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(sock) = guard.as_ref() else {
            drop(guard);
            let mut ctrl = res.control();
            ctrl.connect_state = ConnectState::Idle;
            return alloc_error_atom(env.ctx, env.meta.atoms, "closed");
        };
        sock.connect(&sa)
    };
    match conn_res {
        Ok(()) => {
            let mut ctrl = res.control();
            ctrl.connect_state = ConnectState::Connected;
            ctrl.write_state &= !ESOCK_STATE_CONNECTING;
            ctrl.write_state |= ESOCK_STATE_CONNECTED;
            BifRet::ok(env.ctx.brand_raw(RawWord::atom(ATOM_OK)))
        }
        Err(e)
            if e.kind() == io::ErrorKind::WouldBlock
                || e.raw_os_error() == Some(libc::EINPROGRESS) =>
        {
            let ret = handle_socket_would_block(
                env,
                &res,
                CoreIoOp::Connect,
                CoreIoInterest::Write,
                select_ref,
            );
            let armed = ret
                .into_result()
                .is_ok_and(|v| atom_eq(env.meta.atoms, v.raw(BIF_RAW), "select"));
            if !armed {
                let mut ctrl = res.control();
                if matches!(
                    ctrl.connect_state,
                    ConnectState::Connecting { pid, .. } if pid == env.meta.self_pid
                ) {
                    ctrl.connect_state = prev_connect_state;
                    ctrl.write_state &= !ESOCK_STATE_CONNECTING;
                }
            }
            ret
        }
        Err(e) => {
            let mut ctrl = res.control();
            if matches!(
                ctrl.connect_state,
                ConnectState::Connecting { pid, .. } if pid == env.meta.self_pid
            ) {
                ctrl.connect_state = prev_connect_state;
                ctrl.write_state &= !ESOCK_STATE_CONNECTING;
            }
            alloc_io_error(env.ctx, env.meta.atoms, &e)
        }
    }
}

/// Whether a connect is pending on `res`, and if so whether `pid` started
/// it (OTP's `connectorP`).
fn pending_connector(res: &CoreSocketResource, pid: RawWord) -> Option<bool> {
    match res.control().connect_state {
        ConnectState::Connecting { pid: connector, .. } => Some(connector == pid),
        ConnectState::Idle | ConnectState::Connected => None,
    }
}

/// Completes the caller's pending connect once readiness is verified (`ready`
/// from the reactor or a nonblocking writability poll + `SO_ERROR == 0` +
/// `getpeername(2)`), instead of prematurely reporting `ok` while SYN is still
/// `EINPROGRESS`.
fn finish_connect<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    res: &CoreSocketResource,
) -> BifRet<'call> {
    let (conn_select_ref, was_ready) = {
        let ctrl = res.control();
        if ctrl.closed {
            return alloc_error_atom(env.ctx, env.meta.atoms, "closed");
        }
        match ctrl.connect_state {
            ConnectState::Connecting {
                pid,
                select_ref,
                ready,
            } if pid == env.meta.self_pid => (select_ref, ready),
            _ => return raise_invalid_state(env),
        }
    };
    let disarm_connect_select = |res: &CoreSocketResource, ctrl: &mut SocketControlState| {
        let before = ctrl.selects.len();
        ctrl.selects.retain(|w| w.select_ref != conn_select_ref);
        if ctrl.selects.len() != before {
            res.sync_armed(&ctrl.selects);
        }
        res.unlink_if_unreferenced(ctrl, env.meta.self_pid);
    };
    enum ConnectProbe {
        Connected,
        StillInProgress,
        Failed(io::Error),
        Closed,
    }
    let probe = {
        let guard = res
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(sock) = guard.as_ref() else {
            return alloc_error_atom(env.ctx, env.meta.atoms, "closed");
        };
        #[cfg(unix)]
        if !was_ready {
            match sock.with_fd(crate::net::raw_sockopt::poll_connect_ready_ordinal) {
                Ok(true) => {}
                Ok(false) => {
                    return alloc_error_atom(env.ctx, env.meta.atoms, "einprogress");
                }
                Err(e) => {
                    drop(guard);
                    let mut ctrl = res.control();
                    ctrl.connect_state = ConnectState::Idle;
                    ctrl.write_state &= !ESOCK_STATE_CONNECTING;
                    disarm_connect_select(res, &mut ctrl);
                    return alloc_io_error(env.ctx, env.meta.atoms, &e);
                }
            }
        }
        match sock.take_error() {
            Ok(Some(e)) | Err(e) => ConnectProbe::Failed(e),
            Ok(None) => match sock.peer_addr() {
                Ok(_) => ConnectProbe::Connected,
                Err(e) if e.raw_os_error() == Some(libc::ENOTCONN) => match sock.take_error() {
                    Ok(Some(err)) | Err(err) => ConnectProbe::Failed(err),
                    Ok(None) if !was_ready => ConnectProbe::StillInProgress,
                    Ok(None) => ConnectProbe::Failed(e),
                },
                Err(e) => ConnectProbe::Failed(e),
            },
        }
    };
    let _ = ConnectProbe::Closed;
    match probe {
        ConnectProbe::StillInProgress => alloc_error_atom(env.ctx, env.meta.atoms, "einprogress"),
        ConnectProbe::Connected => {
            let mut ctrl = res.control();
            ctrl.connect_state = ConnectState::Connected;
            ctrl.write_state &= !ESOCK_STATE_CONNECTING;
            ctrl.write_state |= ESOCK_STATE_CONNECTED;
            disarm_connect_select(res, &mut ctrl);
            BifRet::ok(env.ctx.brand_raw(RawWord::atom(ATOM_OK)))
        }
        ConnectProbe::Failed(e) => {
            let mut ctrl = res.control();
            ctrl.connect_state = ConnectState::Idle;
            ctrl.write_state &= !ESOCK_STATE_CONNECTING;
            disarm_connect_select(res, &mut ctrl);
            alloc_io_error(env.ctx, env.meta.atoms, &e)
        }
        ConnectProbe::Closed => alloc_error_atom(env.ctx, env.meta.atoms, "closed"),
    }
}

/// `prim_socket:nif_connect/1` (`(SRef) -> ok | {error, Reason}`): finalizes
/// the caller's pending connect. Without one, as when another process
/// started it, OTP raises `{invalid, state}`.
pub fn cbif_prim_socket_nif_connect_1<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [sock_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let (_id, res) = match resolve_socket_resource(env.ctx, env.meta.atoms, sock_v.raw(BIF_RAW)) {
        Ok(p) => p,
        Err(ret) => return ret,
    };
    if pending_connector(&res, env.meta.self_pid) != Some(true) {
        return raise_invalid_state(env);
    }
    finish_connect(env, &res)
}

/// [`cbif_prim_socket_nif_send_4`] once the caller holds the writer turn.
fn cbif_prim_socket_nif_send_4_now<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [sock_v, data_v, flags_v, ref_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let (_id, res) = match resolve_socket_resource(env.ctx, env.meta.atoms, sock_v.raw(BIF_RAW)) {
        Ok(p) => p,
        Err(ret) => return ret,
    };
    let flags = match decode_msg_flags(env, *flags_v) {
        Ok(flags) => flags,
        Err(ret) => return ret,
    };
    let select_ref = parse_select_ref_id(&env.ctx.heap, ref_v.raw(BIF_RAW));
    res.counters.write_tried();
    let (send_res, data_len) = {
        let read = turn_read_for(&env.ctx.heap);
        let data = read.brand(data_v.raw(BIF_RAW));
        let whole = match read_binary_any_offset_capped(&read, data, MAX_INET_IO_BYTES) {
            Ok(whole) => whole,
            Err(e) => return BifRet::err(BifErr::from_heap_err(e)),
        };
        if let Some(view) = whole {
            let slice = view.as_slice();
            let r = {
                let guard = res
                    .inner
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let Some(sock) = guard.as_ref() else {
                    return alloc_error_atom(env.ctx, env.meta.atoms, "closed");
                };
                sock.send_with_flags(slice, flags)
            };
            (r, slice.len())
        } else if flags == 0
            && let Some(vectored) = try_send_vectored_iodata(&read, data_v.raw(BIF_RAW), &res)
        {
            match vectored {
                Ok(v) => v,
                Err(VectoredSendAbort::Closed) => {
                    return alloc_error_atom(env.ctx, env.meta.atoms, "closed");
                }
                Err(VectoredSendAbort::SystemLimit) => {
                    return BifRet::err(BifErr::SystemLimit);
                }
            }
        } else {
            let data = match read_iodata(env.ctx, data_v.raw(BIF_RAW), MAX_INET_IO_BYTES) {
                Ok(d) => d,
                Err(e) => return BifRet::err(e),
            };
            let r = {
                let guard = res
                    .inner
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let Some(sock) = guard.as_ref() else {
                    return alloc_error_atom(env.ctx, env.meta.atoms, "closed");
                };
                sock.send_with_flags(&data, flags)
            };
            (r, data.len())
        }
    };
    match send_res {
        Ok(n) if n >= data_len => {
            res.counters.write_done(n);
            BifRet::ok(env.ctx.brand_raw(RawWord::atom(ATOM_OK)))
        }
        Ok(n) => {
            res.counters.write_partial(n);
            if let Some(ref_id) = select_ref
                && res.register_select(CorePendingSelect {
                    caller_pid: env.meta.self_pid,
                    interest: CoreIoInterest::Write,
                    select_ref: ref_id,
                })
            {
                res.counters.waited(CoreIoOp::Send);
                let reg = socket_registry_from_env(env);
                reg.wake_reactor();
                // OTP `send_check_retry`: a partial write arms the write
                // select and answers `{select, Written}`.
                let written_w = alloc_u64_word(&mut env.ctx.heap, n as u64);
                let sel = RawWord::atom(env.meta.atoms.intern("select"));
                let tup = alloc_tuple2_raw(env.ctx, sel, written_w);
                BifRet::ok(env.ctx.brand_raw(tup))
            } else {
                res.counters.write_done(0);
                let written_w = alloc_u64_word(&mut env.ctx.heap, n as u64);
                alloc_ok_tuple(env.ctx, written_w)
            }
        }
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
            handle_socket_would_block(env, &res, CoreIoOp::Send, CoreIoInterest::Write, select_ref)
        }
        Err(e) => {
            res.counters.write_failed();
            alloc_io_error(env.ctx, env.meta.atoms, &e)
        }
    }
}

/// `prim_socket:nif_send/4` (`(SRef, Data, Flags, Ref) -> ok | {ok, Written} |
/// select | {select, Written} | {error, Reason}`)
pub fn cbif_prim_socket_nif_send_4<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let (Some(sock_v), Some(ref_v)) = (args.first(), args.get(3)) else {
        return cbif_prim_socket_nif_send_4_now(env, args);
    };
    if let Err(ret) = require_send_ref(env, *ref_v) {
        return ret;
    }
    queued_request(env, CoreRequestKind::Writer, *sock_v, *ref_v, |env| {
        cbif_prim_socket_nif_send_4_now(env, args)
    })
}

/// `prim_socket:nif_sendv/3` (`(SRef, IOV, Ref)`) using vectored `writev` (`IoSlice`)
/// without flattening borrowed binaries into a temporary `Vec<u8>`.
pub fn cbif_prim_socket_nif_sendv_3<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let (Some(sock_v), Some(ref_v)) = (args.first(), args.get(2)) else {
        return cbif_prim_socket_nif_sendv_3_now(env, args);
    };
    if let Err(ret) = require_send_ref(env, *ref_v) {
        return ret;
    }
    queued_request(env, CoreRequestKind::Writer, *sock_v, *ref_v, |env| {
        cbif_prim_socket_nif_sendv_3_now(env, args)
    })
}

/// Binaries one vectored send hands the kernel: the host's `IOV_MAX`, which a
/// longer vector sends window by window.
fn host_iov_max() -> usize {
    static IOV_MAX: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *IOV_MAX.get_or_init(|| {
        nix::unistd::sysconf(nix::unistd::SysconfVar::IOV_MAX)
            .ok()
            .flatten()
            .and_then(|limit| usize::try_from(limit).ok())
            .filter(|limit| *limit > 0)
            .unwrap_or(IOV_MAX_FALLBACK)
    })
}

/// The binaries one vectored send hands the kernel, and what follows them.
struct IovWindow<'r> {
    views: Vec<BinView<'r>>,
    total_len: usize,
    /// The list after the window: `[]` when the window holds the whole vector.
    tail: RawWord,
}

/// Takes the first [`host_iov_max`] terms of `iov`, empty binaries included,
/// as OTP's `enif_inspect_iovec` does. `None` is `{invalid, iov}`: a term in
/// the window that is no binary, or a list that does not end in `[]`.
fn inspect_iov<'r>(
    ctx: &BifCtx<'_>,
    read: &'r TurnRead<'_, '_>,
    iov: RawWord,
) -> Result<Option<IovWindow<'r>>, BifErr> {
    let limit = host_iov_max();
    let mut views = Vec::new();
    let mut total_len = 0usize;
    let mut cur = iov;
    while views.len() < limit
        && let Some((hd, tl)) = ctx.as_cons(ctx.brand_raw(cur))
    {
        let room = MAX_INET_IO_BYTES - total_len;
        let view = match read_binary_any_offset_capped(read, read.brand(hd.raw(BIF_RAW)), room) {
            Ok(Some(view)) => view,
            Ok(None) => return Ok(None),
            Err(e) => return Err(BifErr::from_heap_err(e)),
        };
        total_len += view.as_slice().len();
        views.push(view);
        cur = tl.raw(BIF_RAW);
    }
    if cur != RawWord::NIL && ctx.as_cons(ctx.brand_raw(cur)).is_none() {
        return Ok(None);
    }
    Ok(Some(IovWindow {
        views,
        total_len,
        tail: cur,
    }))
}

/// `tail` without its leading empty binaries: `[]` when no data follows.
fn skip_empty_binaries(
    ctx: &BifCtx<'_>,
    read: &TurnRead<'_, '_>,
    mut tail: RawWord,
) -> Result<RawWord, BifErr> {
    let mut skipped = 0usize;
    while let Some((hd, tl)) = ctx.as_cons(ctx.brand_raw(tail)) {
        match read_binary_any_offset_capped(read, read.brand(hd.raw(BIF_RAW)), 0) {
            Ok(Some(view)) if view.as_slice().is_empty() => {}
            _ => break,
        }
        skipped += 1;
        if skipped > MAX_INET_LIST_ELEMS {
            return Err(BifErr::SystemLimit);
        }
        tail = tl.raw(BIF_RAW);
    }
    Ok(tail)
}

/// OTP's send NIFs raise `badarg` for a send reference that is no reference;
/// without one a send would not join its writer queue.
fn require_send_ref<'call>(
    env: &CoreBifEnv<'_, 'call, '_>,
    ref_v: BifVal<'call>,
) -> Result<(), BifRet<'call>> {
    if is_reference_word(&env.ctx.heap, ref_v.raw(BIF_RAW)) {
        Ok(())
    } else {
        Err(BifRet::err(BifErr::BadArg))
    }
}

/// `{iov, Written}`: a stream send put its window out whole and the vector
/// goes on. The caller sends the rest at once under the same writer turn, so
/// nothing else writes in between.
fn reply_iov_continuation<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    res: &CoreSocketResource,
    select_ref: Option<u64>,
    written: usize,
) -> BifRet<'call> {
    res.counters.write_partial(written);
    if let Some(ref_id) = select_ref {
        res.control().requests.mark_armed(ref_id);
    }
    let written_w = alloc_u64_word(&mut env.ctx.heap, written as u64);
    let iov = RawWord::atom(env.meta.atoms.intern("iov"));
    let tup = alloc_tuple2_raw(env.ctx, iov, written_w);
    BifRet::ok(env.ctx.brand_raw(tup))
}

fn cbif_prim_socket_nif_sendv_3_now<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [sock_v, iov_v, ref_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let (_id, res) = match resolve_socket_resource(env.ctx, env.meta.atoms, sock_v.raw(BIF_RAW)) {
        Ok(p) => p,
        Err(ret) => return ret,
    };
    let select_ref = parse_select_ref_id(&env.ctx.heap, ref_v.raw(BIF_RAW));
    res.counters.write_tried();

    let (send_res, total_len, tail_remains) = {
        let read = turn_read_for(&env.ctx.heap);
        let window = match inspect_iov(env.ctx, &read, iov_v.raw(BIF_RAW)) {
            Ok(Some(window)) => window,
            Ok(None) => return alloc_nif_invalid(env.ctx, env.meta.atoms, "iov"),
            Err(e) => return BifRet::err(e),
        };
        // OTP's `essio_sendv` takes the tail as it stands, empty binaries
        // included, where `essio_sendmsg` skips them.
        let tail_remains = window.tail != RawWord::NIL;
        // A packet cannot be sent in pieces, so a datagram socket refuses a
        // vector that overflows the window.
        if tail_remains && res.base_socktype() != libc::SOCK_STREAM {
            return alloc_nif_invalid(env.ctx, env.meta.atoms, "iov");
        }
        let slices: Vec<io::IoSlice<'_>> = window
            .views
            .iter()
            .filter_map(|v| {
                let s = v.as_slice();
                (!s.is_empty()).then(|| io::IoSlice::new(s))
            })
            .collect();
        let guard = res
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(sock) = guard.as_ref() else {
            return alloc_error_atom(env.ctx, env.meta.atoms, "closed");
        };
        let r = if slices.is_empty() {
            sock.send(&[])
        } else {
            sock.send_vectored(&slices)
        };
        (r, window.total_len, tail_remains)
    };

    match send_res {
        Ok(n) if n >= total_len && tail_remains => reply_iov_continuation(env, &res, select_ref, n),
        Ok(n) if n >= total_len => {
            res.counters.write_done(n);
            BifRet::ok(env.ctx.brand_raw(RawWord::atom(ATOM_OK)))
        }
        Ok(n) => {
            res.counters.write_partial(n);
            if let Some(ref_id) = select_ref
                && res.register_select(CorePendingSelect {
                    caller_pid: env.meta.self_pid,
                    interest: CoreIoInterest::Write,
                    select_ref: ref_id,
                })
            {
                res.counters.waited(CoreIoOp::Send);
                let reg = socket_registry_from_env(env);
                reg.wake_reactor();
                let written_w = alloc_u64_word(&mut env.ctx.heap, n as u64);
                let sel = RawWord::atom(env.meta.atoms.intern("select"));
                let tup = alloc_tuple2_raw(env.ctx, sel, written_w);
                BifRet::ok(env.ctx.brand_raw(tup))
            } else {
                res.counters.write_done(0);
                let written_w = alloc_u64_word(&mut env.ctx.heap, n as u64);
                alloc_ok_tuple(env.ctx, written_w)
            }
        }
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
            handle_socket_would_block(env, &res, CoreIoOp::Send, CoreIoInterest::Write, select_ref)
        }
        Err(e) => {
            res.counters.write_failed();
            alloc_io_error(env.ctx, env.meta.atoms, &e)
        }
    }
}

/// [`cbif_prim_socket_nif_sendto_5`] once the caller holds the writer turn.
fn cbif_prim_socket_nif_sendto_5_now<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [sock_v, data_v, dest_v, flags_v, ref_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let (_id, res) = match resolve_socket_resource(env.ctx, env.meta.atoms, sock_v.raw(BIF_RAW)) {
        Ok(p) => p,
        Err(ret) => return ret,
    };
    let flags = match decode_msg_flags(env, *flags_v) {
        Ok(flags) => flags,
        Err(ret) => return ret,
    };
    let data = match read_iodata(env.ctx, data_v.raw(BIF_RAW), MAX_INET_IO_BYTES) {
        Ok(d) => d,
        Err(e) => return BifRet::err(e),
    };
    // OTP answers `{invalid, sockaddr}` for any address it cannot decode.
    let Ok(sa) = decode_sockaddr(env.ctx, env.meta.atoms, dest_v.raw(BIF_RAW)) else {
        return alloc_nif_invalid(env.ctx, env.meta.atoms, "sockaddr");
    };
    if !socket_registry_from_env(env).check_net_egress("sendto", sa.as_socket()) {
        return alloc_error_atom(env.ctx, env.meta.atoms, "eacces");
    }
    let select_ref = parse_select_ref_id(&env.ctx.heap, ref_v.raw(BIF_RAW));
    res.counters.write_tried();
    let send_res = {
        let guard = res
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(sock) = guard.as_ref() else {
            return alloc_error_atom(env.ctx, env.meta.atoms, "closed");
        };
        sock.send_to_with_flags(&data, &sa, flags)
    };
    match send_res {
        Ok(n) if n >= data.len() => {
            res.counters.write_done(n);
            BifRet::ok(env.ctx.brand_raw(RawWord::atom(ATOM_OK)))
        }
        Ok(n) => {
            res.counters.write_done(n);
            let written_w = alloc_u64_word(&mut env.ctx.heap, n as u64);
            alloc_ok_tuple(env.ctx, written_w)
        }
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => handle_socket_would_block(
            env,
            &res,
            CoreIoOp::SendTo,
            CoreIoInterest::Write,
            select_ref,
        ),
        Err(e) => {
            res.counters.write_failed();
            alloc_io_error(env.ctx, env.meta.atoms, &e)
        }
    }
}

/// `prim_socket:nif_sendto/5` (`(SRef, Data, DestAddr, Flags, Ref)`)
pub fn cbif_prim_socket_nif_sendto_5<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let (Some(sock_v), Some(ref_v)) = (args.first(), args.get(4)) else {
        return cbif_prim_socket_nif_sendto_5_now(env, args);
    };
    if let Err(ret) = require_send_ref(env, *ref_v) {
        return ret;
    }
    queued_request(env, CoreRequestKind::Writer, *sock_v, *ref_v, |env| {
        cbif_prim_socket_nif_sendto_5_now(env, args)
    })
}

/// `prim_socket:nif_sendmsg/5` (`(SRef, Msg, Flags, SendRef, IOV)`). `Msg`
/// carries the optional `addr` and `ctrl`; the data to send is `IOV`, which
/// `prim_socket:sendmsg/4` shortens to the unsent rest after a partial write
/// while `Msg` keeps its original `iov`.
pub fn cbif_prim_socket_nif_sendmsg_5<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [sock_v, msg_v, flags_v, ref_v, _iov_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    if let Err(ret) = require_send_ref(env, *ref_v) {
        return ret;
    }
    if !is_map_word(env, msg_v.raw(BIF_RAW)) {
        return BifRet::err(BifErr::BadArg);
    }
    // Invalid flags fail even behind another writer, as OTP decodes them
    // before `send_check_writer`.
    let flags = match decode_msg_flags(env, *flags_v) {
        Ok(flags) => flags,
        Err(ret) => return ret,
    };
    queued_request(env, CoreRequestKind::Writer, *sock_v, *ref_v, |env| {
        cbif_prim_socket_nif_sendmsg_5_now(env, args, flags)
    })
}

/// [`cbif_prim_socket_nif_sendmsg_5`] once the caller holds the writer turn.
fn cbif_prim_socket_nif_sendmsg_5_now<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
    flags: i32,
) -> BifRet<'call> {
    let [sock_v, msg_v, _flags_v, ref_v, iov_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let (_id, res) = match resolve_socket_resource(env.ctx, env.meta.atoms, sock_v.raw(BIF_RAW)) {
        Ok(p) => p,
        Err(ret) => return ret,
    };
    // `essio_sendmsg` names the message field: `{invalid, addr}`.
    let address = match map_field(env, msg_v.raw(BIF_RAW), "addr")
        .map(|w| decode_sockaddr(env.ctx, env.meta.atoms, w))
        .transpose()
    {
        Ok(a) => a,
        Err(_) => return alloc_nif_invalid(env.ctx, env.meta.atoms, "addr"),
    };
    let select_ref = parse_select_ref_id(&env.ctx.heap, ref_v.raw(BIF_RAW));
    let (chunks, total_len, tail_remains) = {
        let read = turn_read_for(&env.ctx.heap);
        let window = match inspect_iov(env.ctx, &read, iov_v.raw(BIF_RAW)) {
            Ok(Some(window)) => window,
            Ok(None) => return alloc_nif_invalid(env.ctx, env.meta.atoms, "iov"),
            Err(e) => return BifRet::err(e),
        };
        let tail_remains = match skip_empty_binaries(env.ctx, &read, window.tail) {
            Ok(tail) => tail != RawWord::NIL,
            Err(e) => return BifRet::err(e),
        };
        let chunks: Vec<Vec<u8>> = window
            .views
            .iter()
            .map(|view| view.as_slice().to_vec())
            .collect();
        (chunks, window.total_len, tail_remains)
    };
    // A packet cannot be sent in pieces, so a datagram socket refuses a
    // vector that overflows the window.
    if tail_remains && res.base_socktype() != libc::SOCK_STREAM {
        return alloc_nif_invalid(env.ctx, env.meta.atoms, "iov");
    }
    let control = match map_field(env, msg_v.raw(BIF_RAW), "ctrl") {
        None => Vec::new(),
        Some(ctrl_w) => {
            let capacity = usize::try_from(res.control().otp_opts.sndctrlbuf).unwrap_or(0);
            match ancillary::encode_send_controls(env, ctrl_w, capacity) {
                Some(control) => control,
                None => return alloc_nif_invalid(env.ctx, env.meta.atoms, "ctrl"),
            }
        }
    };
    // The destination is checked under the lock the send takes, so a
    // concurrent `connect` cannot move a message without an address between
    // the verdict and the syscall. A denial is reported once the lock is gone,
    // as the audit hook is the embedder's code.
    let reg = socket_registry_from_env(env);
    let sent = {
        let guard = res
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(sock) = guard.as_ref() else {
            return alloc_error_atom(env.ctx, env.meta.atoms, "closed");
        };
        let verdict = if reg.is_net_unrestricted() {
            Ok(())
        } else {
            let target = match &address {
                Some(sa) => sa.as_socket(),
                None => sock.peer_addr().ok().and_then(|a| a.as_socket()),
            };
            if address.is_some() {
                reg.net_egress_verdict("sendmsg", target)
            } else {
                reg.connected_egress_verdict("sendmsg", target)
            }
        };
        verdict.map(|()| {
            res.counters.write_tried();
            sock.with_fd(|fd| {
                crate::net::raw_sockopt::sendmsg_ordinal(
                    fd,
                    &chunks,
                    flags | libc::MSG_NOSIGNAL,
                    address.as_ref(),
                    &control,
                )
            })
        })
    };
    let sent = match sent {
        Ok(sent) => sent,
        Err(denied) => {
            denied.report();
            return alloc_error_atom(env.ctx, env.meta.atoms, "eacces");
        }
    };
    match sent {
        Ok(n) if n >= total_len && tail_remains => reply_iov_continuation(env, &res, select_ref, n),
        Ok(n) if n >= total_len => {
            res.counters.write_done(n);
            BifRet::ok(env.ctx.brand_raw(RawWord::atom(ATOM_OK)))
        }
        Ok(n) => {
            // OTP `send_check_retry`: a stream's short write waits to send
            // the rest as part of the same packet, answering `{select, N}`;
            // a datagram's is a finished packet, answering `{ok, N}`.
            let waits = res.base_socktype() == libc::SOCK_STREAM
                && select_ref.is_some_and(|ref_id| {
                    res.register_select(CorePendingSelect {
                        caller_pid: env.meta.self_pid,
                        interest: CoreIoInterest::Write,
                        select_ref: ref_id,
                    })
                });
            let written = alloc_u64_word(&mut env.ctx.heap, n as u64);
            if !waits {
                res.counters.write_done(n);
                return alloc_ok_tuple(env.ctx, written);
            }
            res.counters.write_partial(n);
            res.counters.waited(CoreIoOp::Send);
            let reg = socket_registry_from_env(env);
            reg.wake_reactor();
            let sel = RawWord::atom(env.meta.atoms.intern("select"));
            let tup = alloc_tuple2_raw(env.ctx, sel, written);
            BifRet::ok(env.ctx.brand_raw(tup))
        }
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => handle_socket_would_block(
            env,
            &res,
            CoreIoOp::SendTo,
            CoreIoInterest::Write,
            select_ref,
        ),
        Err(e) => {
            res.counters.write_failed();
            alloc_io_error(env.ctx, env.meta.atoms, &e)
        }
    }
}

/// `prim_socket:nif_sendmmsg/4`
pub fn cbif_prim_socket_nif_sendmmsg_4<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let (Some(sock_v), Some(ref_v)) = (args.first(), args.get(3)) else {
        return cbif_prim_socket_nif_sendmmsg_4_now(env, args);
    };
    if let Err(ret) = require_send_ref(env, *ref_v) {
        return ret;
    }
    queued_request(env, CoreRequestKind::Writer, *sock_v, *ref_v, |env| {
        cbif_prim_socket_nif_sendmmsg_4_now(env, args)
    })
}

/// [`cbif_prim_socket_nif_sendmmsg_4`] once the caller holds the writer turn.
fn cbif_prim_socket_nif_sendmmsg_4_now<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [sock_v, msgs_v, flags_v, ref_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let (_id, res) = match resolve_socket_resource(env.ctx, env.meta.atoms, sock_v.raw(BIF_RAW)) {
        Ok(p) => p,
        Err(ret) => return ret,
    };
    let flags = match decode_msg_flags(env, *flags_v) {
        Ok(flags) => flags,
        Err(ret) => return ret,
    };
    let capacity = usize::try_from(res.control().otp_opts.sndctrlbuf).unwrap_or(0);
    // OTP's `essio_sendmmsg` checks that every entry is a map, then decodes
    // and submits only the first `SENDMMSG_BATCH_MAX` of them.
    let mut entries = Vec::new();
    let mut total_msgs = 0usize;
    let mut cur = msgs_v.raw(BIF_RAW);
    while let Some((hd, tl)) = env.ctx.as_cons(env.ctx.brand_raw(cur)) {
        if total_msgs >= MAX_INET_LIST_ELEMS {
            return BifRet::err(BifErr::SystemLimit);
        }
        if !is_map_word(env, hd.raw(BIF_RAW)) {
            return BifRet::err(BifErr::BadArg);
        }
        if entries.len() < SENDMMSG_BATCH_MAX {
            entries.push(hd.raw(BIF_RAW));
        }
        total_msgs += 1;
        cur = tl.raw(BIF_RAW);
    }
    if cur != RawWord::NIL {
        return BifRet::err(BifErr::BadArg);
    }
    let mut messages = Vec::with_capacity(entries.len());
    for msg_w in entries {
        let address = match map_field(env, msg_w, "addr")
            .map(|w| decode_sockaddr(env.ctx, env.meta.atoms, w))
            .transpose()
        {
            Ok(a) => a,
            Err(_) => return alloc_nif_invalid(env.ctx, env.meta.atoms, "addr"),
        };
        let Some(iov_w) = map_field(env, msg_w, "iov") else {
            return BifRet::err(BifErr::BadArg);
        };
        let data = match read_iodata(env.ctx, iov_w, MAX_INET_IO_BYTES) {
            Ok(d) => d,
            Err(e) => return BifRet::err(e),
        };
        let control = match map_field(env, msg_w, "ctrl") {
            None => Vec::new(),
            Some(ctrl_w) => match ancillary::encode_send_controls(env, ctrl_w, capacity) {
                Some(control) => control,
                None => {
                    let inv = RawWord::atom(env.meta.atoms.intern("invalid"));
                    let cause = RawWord::atom(env.meta.atoms.intern("ctrl"));
                    let tup = alloc_tuple2_raw(env.ctx, inv, cause);
                    return BifRet::ok(env.ctx.brand_raw(tup));
                }
            },
        };
        messages.push((data, address, control));
    }
    if messages.is_empty() {
        return BifRet::ok(env.ctx.brand_raw(RawWord::atom(ATOM_OK)));
    }
    let batch: Vec<crate::net::raw_sockopt::SendMmsgMessage<'_>> = messages
        .iter()
        .map(
            |(data, address, control)| crate::net::raw_sockopt::SendMmsgMessage {
                data,
                address: address.as_ref(),
                control,
            },
        )
        .collect();
    let select_ref = parse_select_ref_id(&env.ctx.heap, ref_v.raw(BIF_RAW));
    res.counters.write_tried();
    let sent = {
        let guard = res
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(sock) = guard.as_ref() else {
            return alloc_error_atom(env.ctx, env.meta.atoms, "closed");
        };
        let reg = socket_registry_from_env(env);
        if !reg.is_net_unrestricted() {
            let peer_sa = sock.peer_addr().ok().and_then(|a| a.as_socket());
            for (_, address, _) in &messages {
                let target_sa = match address {
                    Some(sa) => sa.as_socket(),
                    None => peer_sa,
                };
                if !reg.check_net_egress("sendmmsg", target_sa) {
                    return alloc_error_atom(env.ctx, env.meta.atoms, "eacces");
                }
            }
        }
        sock.with_fd(|fd| {
            crate::net::raw_sockopt::sendmmsg_ordinal(fd, &batch, flags | libc::MSG_NOSIGNAL)
        })
    };
    match sent {
        Ok(written) => {
            let mut partial = Vec::new();
            for (index, (length, (data, _, _))) in written.iter().zip(&messages).enumerate() {
                res.counters.write_done(*length);
                if *length != data.len() {
                    let length = alloc_u64_word(&mut env.ctx.heap, *length as u64);
                    partial.push(alloc_tuple2_raw(
                        env.ctx,
                        RawWord::small(index as i64),
                        length,
                    ));
                }
            }
            // Preserve any unsent tail within the submitted batch
            // `messages[written.len()..messages.len()]` as `{Index, 0}` (matching
            // OTP `essio_sendmmsg`'s `0..vlen` cap so entries past `SENDMMSG_BATCH_MAX`
            // are only map-checked, not inspected by `socket:sendmmsg_rest`).
            for index in written.len()..messages.len() {
                partial.push(alloc_tuple2_raw(
                    env.ctx,
                    RawWord::small(index as i64),
                    RawWord::small(0),
                ));
            }
            if partial.is_empty() {
                return BifRet::ok(env.ctx.brand_raw(RawWord::atom(ATOM_OK)));
            }
            let list = alloc_list_words(env.ctx, &partial);
            alloc_ok_tuple(env.ctx, list)
        }
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => handle_socket_would_block(
            env,
            &res,
            CoreIoOp::SendTo,
            CoreIoInterest::Write,
            select_ref,
        ),
        Err(e) => {
            res.counters.write_failed();
            alloc_io_error(env.ctx, env.meta.atoms, &e)
        }
    }
}

/// `prim_socket:nif_recv/4` (`(SRef, Length, Flags, Ref) -> {ok, Bin} | select |
/// {select, Bin} | timeout | {timeout, Bin} | {error, Reason}`)
pub fn cbif_prim_socket_nif_recv_4<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let (Some(sock_v), Some(ref_v)) = (args.first(), args.get(3)) else {
        return cbif_prim_socket_nif_recv_4_now(env, args);
    };
    queued_request(env, CoreRequestKind::Reader, *sock_v, *ref_v, |env| {
        cbif_prim_socket_nif_recv_4_now(env, args)
    })
}

/// [`cbif_prim_socket_nif_recv_4`] once the caller holds the reader turn.
fn cbif_prim_socket_nif_recv_4_now<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [sock_v, len_v, flags_v, ref_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let (_id, res) = match resolve_socket_resource(env.ctx, env.meta.atoms, sock_v.raw(BIF_RAW)) {
        Ok(p) => p,
        Err(ret) => return ret,
    };
    let req_len = match read_int_usize_nonneg(&env.ctx.heap, len_v.raw(BIF_RAW), MAX_INET_IO_BYTES)
    {
        Ok(l) => l,
        Err(e) => return BifRet::err(e),
    };
    let zero_plan = res.control().otp_opts.rcvbuf.plan();
    let flags_i32 = match decode_msg_flags(env, *flags_v) {
        Ok(flags) => flags,
        Err(ret) => return ret,
    };
    let msg_flags = nix::sys::socket::MsgFlags::from_bits_truncate(flags_i32);
    // OTP's `zero` handle polls: a would-block answers at once with `timeout`.
    let poll = atom_eq(env.meta.atoms, ref_v.raw(BIF_RAW), "zero");
    let select_ref = parse_select_ref_id(&env.ctx.heap, ref_v.raw(BIF_RAW));
    res.counters.read_tried();

    TLS_RECV_BUF.with(|cell| {
        let mut scratch = cell.borrow_mut();
        let attempt = {
            let guard = res
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(sock) = guard.as_ref() else {
                return alloc_error_atom(env.ctx, env.meta.atoms, "closed");
            };
            match sock.with_fd(|fd| {
                Ok(if res.base_socktype() == libc::SOCK_STREAM {
                    read_stream_now(fd, req_len, zero_plan, msg_flags, scratch.as_mut_slice())
                } else {
                    read_message_now(fd, req_len, zero_plan.1, msg_flags, scratch.as_mut_slice())
                })
            }) {
                Ok(attempt) => attempt,
                Err(e) => ReadNow::Error(io_reason(&e), Vec::new()),
            }
        };
        match attempt {
            ReadNow::InScratch(n) => {
                res.counters.read_done(n);
                let bin = alloc_binary_raw(&mut env.ctx.heap, &scratch[..n]);
                alloc_received(env, &res, select_ref, bin)
            }
            ReadNow::Data(bytes) => {
                res.counters.read_done(bytes.len());
                let bin = if bytes.len() <= dreamvm_core_heap::binary::ON_HEAP_BIN_LIMIT {
                    alloc_binary_raw(&mut env.ctx.heap, &bytes)
                } else {
                    let shared = Arc::new(dreamvm_core_heap::region::TrackedBinBox::from(bytes));
                    dreamvm_core_heap::binary::alloc_shared_refc_bin_raw(&mut env.ctx.heap, shared)
                };
                alloc_received(env, &res, select_ref, bin)
            }
            ReadNow::Error(reason, bytes) => {
                if req_len == 0 {
                    res.counters.read_buffered(bytes.len());
                } else if !bytes.is_empty() {
                    res.counters.read_partial(bytes.len());
                }
                res.counters.read_failed();
                alloc_recv_error(env, reason, &bytes)
            }
            ReadNow::WouldBlock(bytes) if poll => {
                if !bytes.is_empty() {
                    res.counters.read_done(bytes.len());
                }
                alloc_recv_partial(env, "timeout", &bytes)
            }
            ReadNow::WouldBlock(bytes) if select_ref.is_some() && !bytes.is_empty() => {
                res.counters.read_partial(bytes.len());
                let ret = handle_socket_would_block(
                    env,
                    &res,
                    CoreIoOp::Recv,
                    CoreIoInterest::Read,
                    select_ref,
                );
                if !ret
                    .into_result()
                    .is_ok_and(|v| atom_eq(env.meta.atoms, v.raw(BIF_RAW), "select"))
                {
                    return ret;
                }
                alloc_recv_partial(env, "select", &bytes)
            }
            ReadNow::WouldBlock(bytes) if !bytes.is_empty() => {
                res.counters.read_done(bytes.len());
                let bin = alloc_binary_raw(&mut env.ctx.heap, &bytes);
                alloc_ok_tuple(env.ctx, bin)
            }
            ReadNow::WouldBlock(_) => handle_socket_would_block(
                env,
                &res,
                CoreIoOp::Recv,
                CoreIoInterest::Read,
                select_ref,
            ),
        }
    })
}

enum VectoredSendAbort {
    Closed,
    SystemLimit,
}

/// The send's result and the total bytes it was given.
type VectoredSendResult = Result<(io::Result<usize>, usize), VectoredSendAbort>;

/// Zero-copy `writev` (`send_vectored`) fast path for nested binary iodata lists (such as TLS
/// `[Header5B, Ciphertext16KiB]`) containing up to `16` binaries. Aligned binaries are
/// sent in place; a bit-shifted one is realigned into its own view.
fn try_send_vectored_iodata(
    read: &TurnRead<'_, '_>,
    root: RawWord,
    res: &CoreSocketResource,
) -> Option<VectoredSendResult> {
    use dreamvm_core_word::TAG_CONS;

    if root.is_nil() {
        return None;
    }
    let mut stack = [RawWord::nil(); 16];
    let mut sp = 0usize;
    stack[0] = root;
    sp += 1;

    let mut views: [Option<BinView<'_>>; 16] = [const { None }; 16];
    let mut view_cnt = 0usize;
    let mut total_len = 0usize;

    while sp > 0 {
        sp -= 1;
        let mut cur = stack[sp];
        while !cur.is_nil() {
            let room = MAX_INET_IO_BYTES - total_len;
            let Ok(view) = read_binary_any_offset_capped(read, read.brand(cur), room) else {
                return Some(Err(VectoredSendAbort::SystemLimit));
            };
            if let Some(v) = view {
                let len = v.as_slice().len();
                if len != 0 {
                    total_len += len;
                    if view_cnt >= views.len() {
                        return None;
                    }
                    views[view_cnt] = Some(v);
                    view_cnt += 1;
                }
                break;
            }
            if (cur.0 & TAG_MASK) != TAG_CONS {
                return None;
            }
            let (head_bw, tail_bw) = read.as_cons(read.brand(cur))?;
            let head = head_bw.raw();
            let tail = tail_bw.raw();
            if head.is_nil() {
                cur = tail;
                continue;
            }
            let room = MAX_INET_IO_BYTES - total_len;
            let Ok(view) = read_binary_any_offset_capped(read, head_bw, room) else {
                return Some(Err(VectoredSendAbort::SystemLimit));
            };
            if let Some(v) = view {
                let len = v.as_slice().len();
                if len != 0 {
                    total_len += len;
                    if view_cnt >= views.len() {
                        return None;
                    }
                    views[view_cnt] = Some(v);
                    view_cnt += 1;
                }
                cur = tail;
                continue;
            }
            if (head.0 & TAG_MASK) == TAG_CONS {
                if !tail.is_nil() {
                    if sp >= stack.len() {
                        return None;
                    }
                    stack[sp] = tail;
                    sp += 1;
                }
                cur = head;
                continue;
            }
            return None;
        }
    }

    if view_cnt == 0 {
        return None;
    }

    let mut iov = [io::IoSlice::new(&[]); 16];
    for i in 0..view_cnt {
        if let Some(ref v) = views[i] {
            iov[i] = io::IoSlice::new(v.as_slice());
        }
    }
    let r = {
        let guard = res
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(sock) = guard.as_ref() else {
            return Some(Err(VectoredSendAbort::Closed));
        };
        sock.send_vectored(&iov[..view_cnt])
    };
    Some(Ok((r, total_len)))
}

/// One nonblocking receive attempt; bytes already consumed travel with every
/// outcome so a stream never loses data it read before blocking or failing.
enum ReadNow {
    /// Complete single-shot read stored in `&scratch[..n]` (`0` `Vec<u8>` allocs).
    InScratch(usize),
    Data(dreamvm_core_heap::region::TrackedBinVec),
    Error(&'static str, Vec<u8>),
    WouldBlock(Vec<u8>),
}

/// Stream receive. `Length == 0` reads up to the `{otp, rcvbuf}` plan of
/// `reads` buffers of `size` bytes (at most [`MAX_INET_IO_BYTES`] in all),
/// ending at the first short read (OTP's `recv_check_full_maybe_done`);
/// `Length > 0` collects exactly that many bytes or stops when the socket
/// would block.
fn read_stream_now(
    fd: i32,
    want: usize,
    (reads, size): (usize, usize),
    flags: nix::sys::socket::MsgFlags,
    scratch: &mut [u8],
) -> ReadNow {
    use dreamvm_core_heap::origin_alloc::OriginAlloc;
    use dreamvm_core_heap::region::TrackedBinVec;

    let peek = flags.contains(nix::sys::socket::MsgFlags::MSG_PEEK);
    let chunk_cap = DEFAULT_RECV_CHUNK_BYTES.min(scratch.len());
    // Fast single-shot path (`0` Vec allocation on common recv / WouldBlock).
    if want == 0 && reads == 1 && size <= chunk_cap {
        return match nix::sys::socket::recv(fd, &mut scratch[..size], flags) {
            Ok(0) => ReadNow::Error("closed", Vec::new()),
            Ok(n) => ReadNow::InScratch(n),
            Err(errno) => {
                let e = io::Error::from_raw_os_error(errno as i32);
                if e.kind() == io::ErrorKind::WouldBlock {
                    ReadNow::WouldBlock(Vec::new())
                } else {
                    ReadNow::Error(io_reason(&e), Vec::new())
                }
            }
        };
    }
    if want > 0 && want <= chunk_cap {
        match nix::sys::socket::recv(fd, &mut scratch[..want], flags) {
            Ok(0) => return ReadNow::Error("closed", Vec::new()),
            Ok(n) if n >= want || peek => return ReadNow::InScratch(n),
            Ok(n) => {
                let mut output: TrackedBinVec = Vec::with_capacity_in(want, OriginAlloc::new());
                output.extend_from_slice(&scratch[..n]);
                loop {
                    let take = (want - output.len()).min(chunk_cap);
                    match nix::sys::socket::recv(fd, &mut scratch[..take], flags) {
                        Ok(0) => return ReadNow::Error("closed", output.to_vec()),
                        Ok(m) => {
                            output.extend_from_slice(&scratch[..m]);
                            if output.len() >= want || peek {
                                return ReadNow::Data(output);
                            }
                        }
                        Err(errno) => {
                            let e = io::Error::from_raw_os_error(errno as i32);
                            if e.kind() == io::ErrorKind::WouldBlock {
                                return ReadNow::WouldBlock(output.to_vec());
                            }
                            return ReadNow::Error(io_reason(&e), output.to_vec());
                        }
                    }
                }
            }
            Err(errno) => {
                let e = io::Error::from_raw_os_error(errno as i32);
                if e.kind() == io::ErrorKind::WouldBlock {
                    return ReadNow::WouldBlock(Vec::new());
                }
                return ReadNow::Error(io_reason(&e), Vec::new());
            }
        }
    }

    let mut output: TrackedBinVec = if want > 0 {
        Vec::with_capacity_in(want, OriginAlloc::new())
    } else {
        Vec::new_in(OriginAlloc::new())
    };
    let mut recv_into = |output: &mut TrackedBinVec, take: usize| -> Result<usize, io::Error> {
        let n = nix::sys::socket::recv(fd, &mut scratch[..take], flags)
            .map_err(|errno| io::Error::from_raw_os_error(errno as i32))?;
        output.extend_from_slice(&scratch[..n]);
        Ok(n)
    };
    let closed = |output: TrackedBinVec| ReadNow::Error("closed", output.to_vec());
    if want == 0 {
        'reads: for _ in 0..reads {
            let mut remaining = size;
            while remaining > 0 {
                let take = remaining.min(chunk_cap);
                match recv_into(&mut output, take) {
                    Ok(0) => return closed(output),
                    Ok(n) => {
                        remaining -= n;
                        if n < take || peek {
                            break 'reads;
                        }
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        if output.is_empty() {
                            return ReadNow::WouldBlock(Vec::new());
                        }
                        break 'reads;
                    }
                    Err(e) => return ReadNow::Error(io_reason(&e), output.to_vec()),
                }
            }
        }
        return ReadNow::Data(output);
    }
    loop {
        let take = (want - output.len()).min(chunk_cap);
        match recv_into(&mut output, take) {
            Ok(0) => return closed(output),
            Ok(_) if output.len() >= want || peek => return ReadNow::Data(output),
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                return ReadNow::WouldBlock(output.to_vec());
            }
            Err(e) => return ReadNow::Error(io_reason(&e), output.to_vec()),
        }
    }
}

/// Message sockets consume exactly one message per receive, even an empty one.
fn read_message_now(
    fd: i32,
    want: usize,
    default_size: usize,
    flags: nix::sys::socket::MsgFlags,
    scratch: &mut [u8],
) -> ReadNow {
    let cap = if want == 0 { default_size } else { want };
    if cap <= scratch.len() {
        return match nix::sys::socket::recv(fd, &mut scratch[..cap], flags) {
            Ok(n) => ReadNow::InScratch(n.min(cap)),
            Err(errno) => {
                let e = io::Error::from_raw_os_error(errno as i32);
                if e.kind() == io::ErrorKind::WouldBlock {
                    ReadNow::WouldBlock(Vec::new())
                } else {
                    ReadNow::Error(io_reason(&e), Vec::new())
                }
            }
        };
    }
    let mut output: dreamvm_core_heap::region::TrackedBinVec =
        Vec::with_capacity_in(cap, dreamvm_core_heap::origin_alloc::OriginAlloc::new());
    output.resize(cap, 0);
    match nix::sys::socket::recv(fd, &mut output, flags) {
        Ok(n) => {
            // MSG_TRUNC may report the original length; keep initialized bytes.
            output.truncate(n.min(output.len()));
            ReadNow::Data(output)
        }
        Err(errno) => {
            let e = io::Error::from_raw_os_error(errno as i32);
            if e.kind() == io::ErrorKind::WouldBlock {
                ReadNow::WouldBlock(Vec::new())
            } else {
                ReadNow::Error(io_reason(&e), Vec::new())
            }
        }
    }
}

/// `Tag` alone, or `{Tag, Bin}` when a stream read consumed bytes first.
fn alloc_recv_partial<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    tag: &str,
    bytes: &[u8],
) -> BifRet<'call> {
    let tag_w = RawWord::atom(env.meta.atoms.intern(tag));
    if bytes.is_empty() {
        return BifRet::ok(env.ctx.brand_raw(tag_w));
    }
    let bin = alloc_binary_raw(&mut env.ctx.heap, bytes);
    let tup = alloc_tuple2_raw(env.ctx, tag_w, bin);
    BifRet::ok(env.ctx.brand_raw(tup))
}

/// `{error, Reason}`, or `{error, {Reason, Bin}}` after a partial stream read.
fn alloc_recv_error<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    reason: &str,
    bytes: &[u8],
) -> BifRet<'call> {
    if bytes.is_empty() {
        return alloc_error_atom(env.ctx, env.meta.atoms, reason);
    }
    let reason_w = RawWord::atom(env.meta.atoms.intern(reason));
    let bin = alloc_binary_raw(&mut env.ctx.heap, bytes);
    let detail = alloc_tuple2_raw(env.ctx, reason_w, bin);
    let err = RawWord::atom(env.meta.atoms.intern("error"));
    let tup = alloc_tuple2_raw(env.ctx, err, detail);
    BifRet::ok(env.ctx.brand_raw(tup))
}

/// Safe `recvfrom` via `nix::sys::socket::recvfrom::<nix::sys::socket::SockaddrStorage>` (0 `unsafe`!).
pub fn cbif_prim_socket_nif_recvfrom_safe_4<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let (Some(sock_v), Some(ref_v)) = (args.first(), args.get(3)) else {
        return cbif_prim_socket_nif_recvfrom_safe_4_now(env, args);
    };
    queued_request(env, CoreRequestKind::Reader, *sock_v, *ref_v, |env| {
        cbif_prim_socket_nif_recvfrom_safe_4_now(env, args)
    })
}

/// [`cbif_prim_socket_nif_recvfrom_safe_4`] once the caller holds the reader turn.
fn cbif_prim_socket_nif_recvfrom_safe_4_now<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [sock_v, len_v, flags_v, ref_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let (_id, res) = match resolve_socket_resource(env.ctx, env.meta.atoms, sock_v.raw(BIF_RAW)) {
        Ok(p) => p,
        Err(ret) => return ret,
    };
    let req_len = match read_int_usize_nonneg(&env.ctx.heap, len_v.raw(BIF_RAW), MAX_INET_IO_BYTES)
    {
        Ok(l) => l,
        Err(e) => return BifRet::err(e),
    };
    let flags = match decode_msg_flags(env, *flags_v) {
        Ok(flags) => flags,
        Err(ret) => return ret,
    };
    // A zero length reads one `{otp, rcvbuf}` buffer, as OTP does.
    let cap = if req_len == 0 {
        res.control().otp_opts.rcvbuf.plan().1
    } else {
        req_len
    };
    let select_ref = parse_select_ref_id(&env.ctx.heap, ref_v.raw(BIF_RAW));
    res.counters.read_tried();

    let mut finish_recvfrom =
        |recv_res: Option<io::Result<crate::net::raw_sockopt::ReceivedMessage>>,
         buf: &[u8]|
         -> BifRet<'call> {
            let Some(recv_res) = recv_res else {
                return alloc_error_atom(env.ctx, env.meta.atoms, "closed");
            };
            match recv_res {
                // OTP `recv_check_result`: a stream's zero-byte read is the
                // peer's end of stream; an empty datagram is data.
                Ok(message) if res.base_socktype() == libc::SOCK_STREAM && message.count == 0 => {
                    res.counters.read_failed();
                    alloc_error_atom(env.ctx, env.meta.atoms, "closed")
                }
                Ok(message) => {
                    // MSG_TRUNC may report the original length; keep initialized bytes.
                    let n = message.count.min(buf.len());
                    res.counters.read_done(n);
                    let bin = alloc_binary_raw(&mut env.ctx.heap, &buf[..n]);
                    let src_w = ancillary::alloc_native_sockaddr(env, &message.address);
                    let pair = alloc_tuple2_raw(env.ctx, src_w, bin);
                    alloc_received(env, &res, select_ref, pair)
                }
                Err(e)
                    if e.kind() == io::ErrorKind::WouldBlock
                        && atom_eq(env.meta.atoms, ref_v.raw(BIF_RAW), "zero") =>
                {
                    BifRet::ok(
                        env.ctx
                            .brand_raw(RawWord::atom(env.meta.atoms.intern("timeout"))),
                    )
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => handle_socket_would_block(
                    env,
                    &res,
                    CoreIoOp::RecvFrom,
                    CoreIoInterest::Read,
                    select_ref,
                ),
                Err(e) => {
                    res.counters.read_failed();
                    alloc_io_error(env.ctx, env.meta.atoms, &e)
                }
            }
        };

    let recv = |buf: &mut [u8]| {
        res.with_fd(|fd| crate::net::raw_sockopt::recvmsg_ordinal(fd, buf, 0, flags))
    };
    if cap <= TLS_RECV_BUF_LEN {
        TLS_RECV_BUF.with(|cell| {
            let mut scratch = cell.borrow_mut();
            let buf = &mut scratch[..cap];
            finish_recvfrom(recv(buf), buf)
        })
    } else {
        let mut buf = vec![0u8; cap];
        finish_recvfrom(recv(&mut buf), &buf)
    }
}

/// `prim_socket:nif_recvmsg/5` (`(SRef, BufSz, CtrlSz, Flags, Ref)`)
pub fn cbif_prim_socket_nif_recvmsg_5<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [sock_v, buf_sz_v, ctrl_sz_v, flags_v, ref_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    receive_messages(env, *sock_v, None, *buf_sz_v, *ctrl_sz_v, *flags_v, *ref_v)
}

/// `prim_socket:nif_recvmmsg/6` (`(SRef, VLen, BufSz, CtrlSz, Flags, Ref)`)
pub fn cbif_prim_socket_nif_recvmmsg_6<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [sock_v, vlen_v, buf_sz_v, ctrl_sz_v, flags_v, ref_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    // OTP bounds the batch by the host's UIO_MAXIOV.
    let vlen = match read_int_usize_nonneg(&env.ctx.heap, vlen_v.raw(BIF_RAW), 1024) {
        Ok(0) | Err(_) => return BifRet::err(BifErr::BadArg),
        Ok(vlen) => vlen,
    };
    receive_messages(
        env,
        *sock_v,
        Some(vlen),
        *buf_sz_v,
        *ctrl_sz_v,
        *flags_v,
        *ref_v,
    )
}

/// One `recvmsg(2)`, or one `recvmmsg(2)` of up to `batch` messages.
fn receive_messages<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    sock_v: BifVal<'call>,
    batch: Option<usize>,
    buf_sz_v: BifVal<'call>,
    ctrl_sz_v: BifVal<'call>,
    flags_v: BifVal<'call>,
    ref_v: BifVal<'call>,
) -> BifRet<'call> {
    queued_request(env, CoreRequestKind::Reader, sock_v, ref_v, |env| {
        receive_messages_now(env, sock_v, batch, buf_sz_v, ctrl_sz_v, flags_v, ref_v)
    })
}

/// [`receive_messages`] once the caller holds the reader turn.
fn receive_messages_now<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    sock_v: BifVal<'call>,
    batch: Option<usize>,
    buf_sz_v: BifVal<'call>,
    ctrl_sz_v: BifVal<'call>,
    flags_v: BifVal<'call>,
    ref_v: BifVal<'call>,
) -> BifRet<'call> {
    let (_id, res) = match resolve_socket_resource(env.ctx, env.meta.atoms, sock_v.raw(BIF_RAW)) {
        Ok(p) => p,
        Err(ret) => return ret,
    };
    let (buf_sz, ctrl_sz) = match (
        read_int_usize_nonneg(&env.ctx.heap, buf_sz_v.raw(BIF_RAW), MAX_INET_IO_BYTES),
        read_int_usize_nonneg(&env.ctx.heap, ctrl_sz_v.raw(BIF_RAW), MAX_INET_IO_BYTES),
    ) {
        (Ok(b), Ok(c)) => (b, c),
        (Err(e), _) | (_, Err(e)) => return BifRet::err(e),
    };
    let flags = match decode_msg_flags(env, flags_v) {
        Ok(flags) => flags,
        Err(ret) => return ret,
    };
    let (buf_sz, ctrl_sz) = {
        let ctrl = res.control();
        let opts = &ctrl.otp_opts;
        (
            if buf_sz == 0 {
                opts.rcvbuf.plan().1
            } else {
                buf_sz
            },
            if ctrl_sz == 0 {
                usize::try_from(opts.rcvctrlbuf)
                    .unwrap_or(1024)
                    .min(MAX_INET_IO_BYTES)
            } else {
                ctrl_sz
            },
        )
    };
    // OTP sizes one pool for the whole batch and stops the emulator when it
    // cannot allocate it; DREAM answers `{error, enomem}` above a fixed cap.
    if let Some(count) = batch
        && buf_sz
            .checked_add(ctrl_sz)
            .and_then(|entry| entry.checked_mul(count))
            .is_none_or(|backing| backing > RECVMMSG_BACKING_MAX)
    {
        return alloc_error_atom(env.ctx, env.meta.atoms, "enomem");
    }
    let poll = atom_eq(env.meta.atoms, ref_v.raw(BIF_RAW), "zero");
    let select_ref = parse_select_ref_id(&env.ctx.heap, ref_v.raw(BIF_RAW));
    res.counters.read_tried();
    if batch.is_none() && buf_sz <= TLS_RECV_BUF_LEN {
        return TLS_RECV_BUF.with(|cell| {
            let mut scratch = cell.borrow_mut();
            let Some(single) = res.with_fd(|fd| {
                crate::net::raw_sockopt::recvmsg_ordinal(fd, &mut scratch[..buf_sz], ctrl_sz, flags)
            }) else {
                return alloc_error_atom(env.ctx, env.meta.atoms, "closed");
            };
            match single {
                Ok(message) if res.base_socktype() == libc::SOCK_STREAM && message.count == 0 => {
                    res.counters.read_failed();
                    alloc_error_atom(env.ctx, env.meta.atoms, "closed")
                }
                Ok(message) => {
                    let n = message.count.min(buf_sz);
                    res.counters.read_done(n);
                    let value = ancillary::alloc_received_message(env, &scratch[..n], &message);
                    alloc_received(env, &res, select_ref, value)
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock && poll => BifRet::ok(
                    env.ctx
                        .brand_raw(RawWord::atom(env.meta.atoms.intern("timeout"))),
                ),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => handle_socket_would_block(
                    env,
                    &res,
                    CoreIoOp::RecvFrom,
                    CoreIoInterest::Read,
                    select_ref,
                ),
                Err(e) => {
                    res.counters.read_failed();
                    alloc_io_error(env.ctx, env.meta.atoms, &e)
                }
            }
        });
    }

    let Some(received) = res.with_fd(|fd| match batch {
        Some(count) => crate::net::raw_sockopt::recvmmsg_ordinal(fd, count, buf_sz, ctrl_sz, flags),
        None => {
            let mut bytes = vec![0u8; buf_sz];
            crate::net::raw_sockopt::recvmsg_ordinal(fd, &mut bytes, ctrl_sz, flags).map(
                |message| {
                    bytes.truncate(message.count.min(buf_sz));
                    vec![crate::net::raw_sockopt::ReceivedBatchMessage { bytes, message }]
                },
            )
        }
    }) else {
        return alloc_error_atom(env.ctx, env.meta.atoms, "closed");
    };
    match received {
        Ok(messages)
            if res.base_socktype() == libc::SOCK_STREAM
                && messages.first().is_none_or(|m| m.message.count == 0) =>
        {
            res.counters.read_failed();
            alloc_error_atom(env.ctx, env.meta.atoms, "closed")
        }
        Ok(messages) => {
            let mut terms = Vec::with_capacity(messages.len());
            for received in &messages {
                res.counters.read_done(received.bytes.len());
                terms.push(ancillary::alloc_received_message(
                    env,
                    &received.bytes,
                    &received.message,
                ));
            }
            let value = match batch {
                Some(_) => alloc_list_words(env.ctx, &terms),
                None => terms[0],
            };
            alloc_received(env, &res, select_ref, value)
        }
        Err(e) if e.kind() == io::ErrorKind::WouldBlock && poll => BifRet::ok(
            env.ctx
                .brand_raw(RawWord::atom(env.meta.atoms.intern("timeout"))),
        ),
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => handle_socket_would_block(
            env,
            &res,
            CoreIoOp::RecvFrom,
            CoreIoInterest::Read,
            select_ref,
        ),
        Err(e) => {
            res.counters.read_failed();
            alloc_io_error(env.ctx, env.meta.atoms, &e)
        }
    }
}

/// `prim_socket:nif_close/1` (`essio_close`): admits the close of an open
/// socket. DREAM's stop callback has nothing to wait for, so the descriptor is
/// released here and the answer is the plain `ok` that tells `socket:close/1`
/// to finalize at once. A closed socket answers `{error, closed}` and a handle
/// that is not a socket is `badarg`.
pub fn cbif_prim_socket_nif_close_1<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [sock_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let Ok(id) = extract_socket_handle(env.ctx, env.meta.atoms, sock_v.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    let reg = socket_registry_from_env(env);
    if reg.get_socket(id).is_none() && reg.get_closed_info(id).is_none() {
        return BifRet::err(BifErr::BadArg);
    }
    if reg.close_by_caller(id, env.meta.self_pid) {
        BifRet::ok(env.ctx.brand_raw(RawWord::atom(ATOM_OK)))
    } else {
        alloc_error_atom(env.ctx, env.meta.atoms, "closed")
    }
}

/// `prim_socket:nif_finalize_close/1` (`essio_fin_close`): completes a close
/// that [`cbif_prim_socket_nif_close_1`] admitted, once. Finalizing a socket
/// that was never closed raises `{invalid, state}` as OTP does for a socket
/// that is not closing; one that is finalized, or that closed when its owner
/// exited, answers `{error, closed}`. The descriptor is released by then.
pub fn cbif_prim_socket_nif_finalize_close_1<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [sock_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let Ok(id) = extract_socket_handle(env.ctx, env.meta.atoms, sock_v.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    match socket_registry_from_env(env).finalize_close(id, env.meta.self_pid) {
        FinalizeClose::NotASocket => BifRet::err(BifErr::BadArg),
        FinalizeClose::StillOpen | FinalizeClose::InvalidState => raise_invalid_state(env),
        FinalizeClose::Finalized => BifRet::ok(env.ctx.brand_raw(RawWord::atom(ATOM_OK))),
        FinalizeClose::AlreadyClosed => alloc_error_atom(env.ctx, env.meta.atoms, "closed"),
    }
}

/// `prim_socket:nif_shutdown/2` (`(SRef, read | write | read_write) -> ok | {error, Reason}`)
pub fn cbif_prim_socket_nif_shutdown_2<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [sock_v, how_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let id = match extract_socket_handle(env.ctx, env.meta.atoms, sock_v.raw(BIF_RAW)) {
        Ok(id) => id,
        Err(e) => return BifRet::err(e),
    };
    // A bare reference is not a socket; a closed socket keeps its identity.
    let reg = socket_registry_from_env(env);
    let res = reg.get_socket(id);
    if res.is_none() && reg.get_closed_info(id).is_none() {
        return BifRet::err(BifErr::BadArg);
    }
    let how = match atom_name_owned(env.meta.atoms, how_v.raw(BIF_RAW)).as_deref() {
        Some("read") => Shutdown::Read,
        Some("write") => Shutdown::Write,
        Some("read_write") => Shutdown::Both,
        // esock_decode_shutdown_how: error:{invalid, {how, How}}.
        _ => {
            let invalid = RawWord::atom(env.meta.atoms.intern("invalid"));
            let how_tag = RawWord::atom(env.meta.atoms.intern("how"));
            let detail = alloc_tuple2_raw(env.ctx, how_tag, how_v.raw(BIF_RAW));
            let reason = alloc_tuple2_raw(env.ctx, invalid, detail);
            return raise_cold_raw(ExcClass::Error, reason);
        }
    };
    let Some(res) = res else {
        return alloc_error_atom(env.ctx, env.meta.atoms, "closed");
    };
    let guard = res
        .inner
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(sock) = guard.as_ref() else {
        return alloc_error_atom(env.ctx, env.meta.atoms, "closed");
    };
    match sock.shutdown(how) {
        Ok(()) => BifRet::ok(env.ctx.brand_raw(RawWord::atom(ATOM_OK))),
        Err(e) => alloc_io_error(env.ctx, env.meta.atoms, &e),
    }
}

/// `prim_socket:nif_sockname/1` & `prim_socket:nif_socknames/2`
pub fn cbif_prim_socket_nif_sockname_1<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [sock_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let (_id, res) = match resolve_socket_resource(env.ctx, env.meta.atoms, sock_v.raw(BIF_RAW)) {
        Ok(p) => p,
        Err(ret) => return ret,
    };
    let addr_res = {
        let guard = res
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(sock) = guard.as_ref() else {
            return alloc_error_atom(env.ctx, env.meta.atoms, "closed");
        };
        sock.local_addr()
    };
    match addr_res {
        Ok(sa) => {
            let m = encode_sockaddr(env.ctx, env.meta.atoms, &sa);
            alloc_ok_tuple(env.ctx, m)
        }
        Err(e) => alloc_io_error(env.ctx, env.meta.atoms, &e),
    }
}

/// `prim_socket:nif_socknames/2`
pub fn cbif_prim_socket_nif_socknames_2<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    socket_names(env, args, cbif_prim_socket_nif_sockname_1)
}

/// The plural `socknames`/`peernames` adapters: `(SRef, AssocId)` where
/// `AssocId` is an `sctp_assoc_t` (`decode_sctp_assoc_t`, checked once the
/// handle names a socket, open or not), answering the one address of the
/// socket's single endpoint as a list. DREAM does not host SCTP multihoming,
/// so every association of a socket shares that endpoint.
fn socket_names<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
    name: impl FnOnce(&mut CoreBifEnv<'ctx, 'call, 'vm>, &[BifVal<'call>]) -> BifRet<'call>,
) -> BifRet<'call> {
    let [sock_v, assoc_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let Ok(id) = extract_socket_handle(env.ctx, env.meta.atoms, sock_v.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    let reg = socket_registry_from_env(env);
    if reg.get_socket(id).is_none() && reg.get_closed_info(id).is_none() {
        return BifRet::err(BifErr::BadArg);
    }
    if let Err(ret) = decode_sctp_assoc_id(env, *assoc_v) {
        return ret;
    }
    let r = name(env, &[*sock_v]);
    let Ok(val) = r.into_result() else {
        return r;
    };
    if let Some(tup) = read_tuple(&env.ctx.heap, val.raw(BIF_RAW))
        && let [tag, sa] = tup
        && tag.0 == RawWord::atom(ATOM_OK).0
    {
        let list = alloc_list_words(env.ctx, &[*sa]);
        return alloc_ok_tuple(env.ctx, list);
    }
    BifRet::ok(val)
}

/// `prim_socket:nif_peername/1`
pub fn cbif_prim_socket_nif_peername_1<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [sock_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let (_id, res) = match resolve_socket_resource(env.ctx, env.meta.atoms, sock_v.raw(BIF_RAW)) {
        Ok(p) => p,
        Err(ret) => return ret,
    };
    let addr_res = {
        let guard = res
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(sock) = guard.as_ref() else {
            return alloc_error_atom(env.ctx, env.meta.atoms, "closed");
        };
        sock.peer_addr()
    };
    match addr_res {
        Ok(sa) => {
            let m = encode_sockaddr(env.ctx, env.meta.atoms, &sa);
            alloc_ok_tuple(env.ctx, m)
        }
        Err(e) => alloc_io_error(env.ctx, env.meta.atoms, &e),
    }
}

/// `prim_socket:nif_peernames/2`
pub fn cbif_prim_socket_nif_peernames_2<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    socket_names(env, args, cbif_prim_socket_nif_peername_1)
}

#[derive(Clone, Copy)]
enum ResolvedOptTarget {
    Plain(&'static crate::net::socket_nif::option_tables::PlainOpt),
    SocketLinger,
    #[cfg(target_os = "linux")]
    SocketDomain,
    SocketType,
    #[cfg(target_os = "linux")]
    SocketProtocol,
    Otp(i32),
    Raw {
        level: i32,
        opt: i32,
    },
    /// An `ip`/`ipv6` option whose value has an OTP-specific encoding.
    Structured {
        kind: (&'static str, &'static str),
        level: i32,
        opt: i32,
    },
}

fn structured_level(level: &str) -> Option<i32> {
    match level {
        "ip" => Some(libc::IPPROTO_IP),
        "ipv6" => Some(libc::IPPROTO_IPV6),
        _ => None,
    }
}

fn structured_target_by_numbers(level_num: i32, opt: i32) -> Option<ResolvedOptTarget> {
    STRUCTURED_OPTIONS.iter().find_map(|(level, options)| {
        if structured_level(level)? != level_num {
            return None;
        }
        let entry = options.iter().find(|entry| entry.sys_opt == Some(opt))?;
        Some(ResolvedOptTarget::Structured {
            kind: (level, entry.name),
            level: level_num,
            opt,
        })
    })
}

/// Where `nif_getopt` and `nif_setopt` look an option up: `otp`'s own
/// options, or a host level (`socket` or a number) and option number.
enum NifOptLevel {
    Otp,
    Host(i32),
}

/// Decodes a NIF option level and number as OTP's `nif_getopt` and
/// `nif_setopt` do: the number first (`badarg` unless an integer,
/// `{invalid, {integer_range, N}}` beyond a C `int`), then the level (`otp`,
/// `socket`, or an integer, with the same range rule).
fn decode_nif_level_opt<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    level_v: BifVal<'call>,
    opt_v: BifVal<'call>,
) -> Result<(NifOptLevel, i32), BifRet<'call>> {
    let opt = decode_c_int(env, opt_v)?;
    if atom_eq(env.meta.atoms, level_v.raw(BIF_RAW), "otp") {
        return Ok((NifOptLevel::Otp, opt));
    }
    if atom_eq(env.meta.atoms, level_v.raw(BIF_RAW), "socket") {
        return Ok((NifOptLevel::Host(libc::SOL_SOCKET), opt));
    }
    Ok((NifOptLevel::Host(decode_c_int(env, level_v)?), opt))
}

/// The option a host `(level, opt)` names, read or written natively when
/// `native_value`.
fn resolve_host_opt(level: i32, opt: i32, native_value: bool) -> Option<ResolvedOptTarget> {
    if native_value {
        return Some(ResolvedOptTarget::Raw { level, opt });
    }
    if level == libc::SOL_SOCKET {
        match opt {
            libc::SO_LINGER => return Some(ResolvedOptTarget::SocketLinger),
            #[cfg(target_os = "linux")]
            libc::SO_DOMAIN => return Some(ResolvedOptTarget::SocketDomain),
            libc::SO_TYPE => return Some(ResolvedOptTarget::SocketType),
            #[cfg(target_os = "linux")]
            libc::SO_PROTOCOL => return Some(ResolvedOptTarget::SocketProtocol),
            _ => {}
        }
    }
    find_plain_option_by_numbers(level, opt)
        .map(ResolvedOptTarget::Plain)
        .or_else(|| structured_target_by_numbers(level, opt))
}

/// The NIF-level `{invalid, Reason}` that `prim_socket` turns into its
/// `{error, {invalid, ...}}` result.
fn alloc_nif_invalid<'call>(
    ctx: &mut BifCtx<'call>,
    atoms: &AtomTable,
    reason: &str,
) -> BifRet<'call> {
    let inv = RawWord::atom(atoms.intern("invalid"));
    let r = RawWord::atom(atoms.intern(reason));
    let tup = alloc_tuple2_raw(ctx, inv, r);
    BifRet::ok(ctx.brand_raw(tup))
}

fn map_field(env: &CoreBifEnv<'_, '_, '_>, map_w: RawWord, key: &str) -> Option<RawWord> {
    map_lookup(&env.ctx.heap, env.meta.atoms, map_w, key)
}

fn decode_ipv4_option_address(env: &CoreBifEnv<'_, '_, '_>, w: RawWord) -> Option<[u8; 4]> {
    if let Some(name) = atom_name_owned(env.meta.atoms, w) {
        return match name.as_str() {
            "any" => Some([0, 0, 0, 0]),
            "loopback" => Some([127, 0, 0, 1]),
            "broadcast" => Some([255, 255, 255, 255]),
            _ => None,
        };
    }
    let parts = read_tuple(&env.ctx.heap, w)?;
    if parts.len() != 4 {
        return None;
    }
    let mut address = [0u8; 4];
    for (byte, part) in address.iter_mut().zip(parts) {
        *byte = read_int_i64(&env.ctx.heap, *part).and_then(|v| u8::try_from(v).ok())?;
    }
    Some(address)
}

/// `ip_mreq` / `ip_mreq_source` bytes; OTP: `esock_setopt_in_update_membership`
/// and `esock_setopt_in_update_source`.
fn decode_ipv4_membership(
    env: &CoreBifEnv<'_, '_, '_>,
    w: RawWord,
    source: bool,
) -> Option<Vec<u8>> {
    let mut payload = Vec::with_capacity(12);
    let fields: &[&str] = if source {
        &["multiaddr", "interface", "sourceaddr"]
    } else {
        &["multiaddr", "interface"]
    };
    for field in fields {
        payload.extend_from_slice(&decode_ipv4_option_address(env, map_field(env, w, field)?)?);
    }
    Some(payload)
}

/// Linux `ipv6_mreq`: the network-order group address, then the native
/// interface index. OTP: `esock_setopt_in6_update_membership`.
fn decode_ipv6_membership(env: &CoreBifEnv<'_, '_, '_>, w: RawWord) -> Option<Vec<u8>> {
    let mut payload = vec![0u8; 20];
    let multiaddr = map_field(env, w, "multiaddr")?;
    if atom_eq(env.meta.atoms, multiaddr, "loopback") {
        payload[15] = 1;
    } else if !atom_eq(env.meta.atoms, multiaddr, "any") {
        let parts = read_tuple(&env.ctx.heap, multiaddr)?;
        if parts.len() != 8 {
            return None;
        }
        for (bytes, part) in payload[..16].as_chunks_mut::<2>().0.iter_mut().zip(parts) {
            let part = read_int_i64(&env.ctx.heap, *part).and_then(|v| u16::try_from(v).ok())?;
            bytes.copy_from_slice(&part.to_be_bytes());
        }
    }
    let interface = map_field(env, w, "interface")
        .filter(|w| is_immediate_word(*w))
        .and_then(RawWord::as_small)
        .and_then(|v| u32::try_from(v).ok())?;
    payload[16..].copy_from_slice(&interface.to_ne_bytes());
    Some(payload)
}

/// Linux `ip_msfilter` bytes; `null` is OTP's filter reset with no payload.
/// OTP: `esock_setopt_msfilter`.
fn decode_ipv4_filter(env: &CoreBifEnv<'_, '_, '_>, w: RawWord) -> Option<Vec<u8>> {
    if atom_eq(env.meta.atoms, w, "null") {
        return Some(Vec::new());
    }
    let mut payload = decode_ipv4_membership(env, w, false)?;
    let mode = map_field(env, w, "mode")?;
    let mode: u32 = if atom_eq(env.meta.atoms, mode, "include") {
        1
    } else if atom_eq(env.meta.atoms, mode, "exclude") {
        0
    } else {
        return None;
    };
    let mut sources = Vec::new();
    let mut cur = map_field(env, w, "slist")?;
    while let Some((hd, tl)) = env.ctx.as_cons(env.ctx.brand_raw(cur)) {
        sources.push(decode_ipv4_option_address(env, hd.raw(BIF_RAW))?);
        cur = tl.raw(BIF_RAW);
    }
    if cur != RawWord::NIL {
        return None;
    }
    payload.extend_from_slice(&mode.to_ne_bytes());
    payload.extend_from_slice(&u32::try_from(sources.len()).ok()?.to_ne_bytes());
    for source in sources {
        payload.extend_from_slice(&source);
    }
    Some(payload)
}

/// The integer an `ip`/`ipv6` structured option writes; OTP:
/// `decode_ip_tos`, `decode_ip_pmtudisc`, `decode_ipv6_pmtudisc`,
/// `esock_setopt_addrform`, and `esock_setopt_hops`.
fn decode_structured_int(
    env: &CoreBifEnv<'_, '_, '_>,
    kind: (&str, &str),
    w: RawWord,
) -> Option<i32> {
    if let Some(name) = atom_name_owned(env.meta.atoms, w) {
        let name = name.as_str();
        return match kind {
            ("ip", "tos") => ip_tos_code(IP_TOS_LEGACY_CODES, name)
                .filter(|_| name != "default")
                .map(|value| value << 1)
                .or_else(|| ip_tos_code(IP_TOS_DSCP_CODES, name).map(|value| value << 2)),
            ("ip", "mtu_discover") => ip_tos_code(IP_MTU_DISCOVER_MODES, name),
            ("ipv6", "mtu_discover") => ip_tos_code(IPV6_MTU_DISCOVER_MODES, name),
            ("ipv6", "addrform") => match name {
                "inet" => Some(libc::AF_INET),
                "inet6" => Some(libc::AF_INET6),
                "local" => Some(libc::AF_UNIX),
                "unspec" => Some(libc::AF_UNSPEC),
                _ => None,
            },
            ("ipv6", "multicast_hops" | "unicast_hops") if name == "default" => Some(-1),
            _ => None,
        };
    }
    if let Some(integer) = read_int_i64(&env.ctx.heap, w) {
        let integer = i32::try_from(integer).ok()?;
        let hops = matches!(kind.1, "multicast_hops" | "unicast_hops");
        return (!hops || (0..=255).contains(&integer)).then_some(integer);
    }
    if kind != ("ip", "tos") || !is_map_word(env, w) {
        return None;
    }
    // OTP truncates numeric map fields to unsigned char before masking.
    let field = |key: &str, codes: &[(&str, i32)]| -> Option<i32> {
        let v = map_field(env, w, key)?;
        match atom_name_owned(env.meta.atoms, v) {
            Some(name) => ip_tos_code(codes, &name),
            None => read_int_i64(&env.ctx.heap, v)
                .and_then(|v| u32::try_from(v).ok())
                .map(|v| i32::from(v as u8)),
        }
    };
    let precedence = field("precedence", IP_TOS_PRECEDENCE_CODES)?;
    let tos = field("tos", IP_TOS_LEGACY_CODES)?;
    Some(((precedence << 5) & 0xe0) | ((tos << 1) & 0x1e))
}

fn is_map_word(env: &CoreBifEnv<'_, '_, '_>, w: RawWord) -> bool {
    let wu = unwrap_object_word(&env.ctx.heap, w);
    (wu.0 & TAG_MASK) == TAG_BOXED
        && env
            .ctx
            .heap
            .object_tail(wu, TAG_BOXED)
            .and_then(|tail| tail.first())
            .is_some_and(|hdr| matches!(hdr.0 & HDR_SUBTAG_MASK, HDR_FLATMAP | HDR_HAMT_NODE))
}

/// The bytes a supported structured option writes, `Err` for an option this
/// host does not set, or `Ok(None)` for an invalid value.
fn structured_set_payload(
    env: &CoreBifEnv<'_, '_, '_>,
    kind: (&'static str, &'static str),
    w: RawWord,
) -> Result<Option<Vec<u8>>, ()> {
    Ok(match kind {
        ("ip", "msfilter") => decode_ipv4_filter(env, w),
        ("ip", "add_membership" | "drop_membership") => decode_ipv4_membership(env, w, false),
        (
            "ip",
            "add_source_membership" | "drop_source_membership" | "block_source" | "unblock_source",
        ) => decode_ipv4_membership(env, w, true),
        ("ipv6", "add_membership" | "drop_membership") => decode_ipv6_membership(env, w),
        ("ip", "multicast_if") => decode_ipv4_option_address(env, w).map(Vec::from),
        ("ip" | "ipv6", "mtu_discover")
        | ("ipv6", "addrform" | "multicast_hops" | "unicast_hops")
        | ("ip", "tos") => {
            decode_structured_int(env, kind, w).map(|value| value.to_ne_bytes().to_vec())
        }
        _ => return Err(()),
    })
}

fn alloc_ip_tos_map(ctx: &mut BifCtx<'_>, atoms: &AtomTable, value: i32) -> RawWord {
    let name_or_int = |codes: &'static [(&'static str, i32)], v: i32| match ip_tos_name(codes, v) {
        Some(name) => RawWord::atom(atoms.intern(name)),
        None => RawWord::small(i64::from(v)),
    };
    let dscp = name_or_int(IP_TOS_DSCP_CODES, (value & 0xfc) >> 2);
    let precedence = name_or_int(IP_TOS_PRECEDENCE_CODES, (value & 0xe0) >> 5);
    let tos = name_or_int(IP_TOS_LEGACY_CODES, (value & 0x1e) >> 1);
    let inner = alloc_map_from_raw_pairs(
        ctx,
        &[
            (RawWord::atom(atoms.intern("precedence")), precedence),
            (RawWord::atom(atoms.intern("tos")), tos),
        ],
    );
    alloc_map_from_raw_pairs(
        ctx,
        &[
            (RawWord::atom(atoms.intern("dscp")), dscp),
            (
                RawWord::atom(atoms.intern("native")),
                RawWord::small(i64::from(value)),
            ),
            (RawWord::atom(atoms.intern("tos")), inner),
        ],
    )
}

fn execute_setopt_target<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    id: ColdHandleId,
    res: &CoreSocketResource,
    target: ResolvedOptTarget,
    val_w: RawWord,
) -> BifRet<'call> {
    match target {
        #[cfg(target_os = "linux")]
        ResolvedOptTarget::SocketDomain | ResolvedOptTarget::SocketProtocol => {
            alloc_nif_invalid(env.ctx, env.meta.atoms, "socket_option")
        }
        ResolvedOptTarget::SocketType => {
            alloc_nif_invalid(env.ctx, env.meta.atoms, "socket_option")
        }
        ResolvedOptTarget::SocketLinger => {
            // OTP: `prim_socket_nif.c::esock_setopt_linger`. Only `abort` or a
            // map carrying both keys with a non-negative linger is accepted.
            let (onoff, sec) = if atom_eq(env.meta.atoms, val_w, "abort") {
                (true, 0)
            } else {
                let read = turn_read_for(&env.ctx.heap);
                let pairs = collect_map_pairs(&read, val_w);
                let k_on = RawWord::atom(env.meta.atoms.intern("onoff"));
                let k_linger = RawWord::atom(env.meta.atoms.intern("linger"));
                let onoff = pairs.iter().find(|(k, _)| k.0 == k_on.0).map(|&(_, v)| v);
                let linger = pairs
                    .iter()
                    .find(|(k, _)| k.0 == k_linger.0)
                    .map(|&(_, v)| v);
                let decoded = onoff.and_then(read_bool).zip(
                    linger
                        .and_then(|v| read_int_i64(&env.ctx.heap, v))
                        .and_then(|n| i32::try_from(n).ok())
                        .filter(|&n| n >= 0),
                );
                let Some(decoded) = decoded else {
                    return alloc_nif_invalid(env.ctx, env.meta.atoms, "value");
                };
                decoded
            };
            let guard = res
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(sock) = guard.as_ref() else {
                return alloc_error_atom(env.ctx, env.meta.atoms, "closed");
            };
            match sock.with_fd(|fd| write_linger_ordinal(fd, onoff, sec)) {
                Ok(()) => BifRet::ok(env.ctx.brand_raw(RawWord::atom(ATOM_OK))),
                Err(e) => alloc_io_error(env.ctx, env.meta.atoms, &e),
            }
        }
        ResolvedOptTarget::Plain(opt) => {
            if opt.access == OptAccess::ReadOnly {
                return alloc_nif_invalid(env.ctx, env.meta.atoms, "socket_option");
            }
            let payload: Vec<u8> = match opt.shape {
                OptShape::Bool => {
                    let Some(b) = read_bool(val_w) else {
                        return alloc_nif_invalid(env.ctx, env.meta.atoms, "value");
                    };
                    let v: i32 = if b { 1 } else { 0 };
                    v.to_ne_bytes().to_vec()
                }
                OptShape::Int => {
                    let Some(n) =
                        read_int_i64(&env.ctx.heap, val_w).and_then(|x| i32::try_from(x).ok())
                    else {
                        return alloc_nif_invalid(env.ctx, env.meta.atoms, "value");
                    };
                    n.to_ne_bytes().to_vec()
                }
                #[cfg(target_os = "linux")]
                OptShape::Uint => {
                    let Some(n) =
                        read_int_i64(&env.ctx.heap, val_w).and_then(|x| u32::try_from(x).ok())
                    else {
                        return alloc_nif_invalid(env.ctx, env.meta.atoms, "value");
                    };
                    n.to_ne_bytes().to_vec()
                }
                #[cfg(target_os = "linux")]
                OptShape::Str { write_max, .. } => {
                    let Some(value) = str_opt_value(env.ctx, val_w, write_max) else {
                        return alloc_nif_invalid(env.ctx, env.meta.atoms, "value");
                    };
                    value
                }
            };
            let guard = res
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(sock) = guard.as_ref() else {
                return alloc_error_atom(env.ctx, env.meta.atoms, "closed");
            };
            match sock.setsockopt(opt.sys_level, opt.sys_opt, &payload) {
                Ok(()) => BifRet::ok(env.ctx.brand_raw(RawWord::atom(ATOM_OK))),
                Err(e) => alloc_io_error(env.ctx, env.meta.atoms, &e),
            }
        }
        ResolvedOptTarget::Structured { kind, level, opt } => {
            let payload = match structured_set_payload(env, kind, val_w) {
                Ok(Some(payload)) => payload,
                Ok(None) => return alloc_nif_invalid(env.ctx, env.meta.atoms, "value"),
                Err(()) => {
                    return alloc_nif_invalid(env.ctx, env.meta.atoms, "socket_option");
                }
            };
            let guard = res
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(sock) = guard.as_ref() else {
                return alloc_error_atom(env.ctx, env.meta.atoms, "closed");
            };
            match sock.setsockopt(level, opt, &payload) {
                Ok(()) => BifRet::ok(env.ctx.brand_raw(RawWord::atom(ATOM_OK))),
                Err(e) => alloc_io_error(env.ctx, env.meta.atoms, &e),
            }
        }
        ResolvedOptTarget::Raw { level, opt } => {
            // OTP `esock_setopt_native` takes iodata first (`GET_BIN`).
            // A term that is not iodata falls through to the integer and
            // boolean forms below; one past the size cap is a resource limit.
            let bytes = match read_iodata(env.ctx, val_w, MAX_INET_IO_BYTES) {
                Ok(bytes) => Some(bytes),
                Err(BifErr::SystemLimit) => return BifRet::err(BifErr::SystemLimit),
                Err(_) => None,
            };
            let bytes = if let Some(b) = bytes {
                b
            } else if let Some(b) = read_bool(val_w) {
                let v: i32 = if b { 1 } else { 0 };
                v.to_ne_bytes().to_vec()
            } else if let Some(n) =
                read_int_i64(&env.ctx.heap, val_w).and_then(|x| i32::try_from(x).ok())
            {
                n.to_ne_bytes().to_vec()
            } else {
                // OTP `esock_setopt_native` answers `{error, {invalid, value}}`.
                return alloc_error_invalid(env, "value");
            };
            let guard = res
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(sock) = guard.as_ref() else {
                return alloc_error_atom(env.ctx, env.meta.atoms, "closed");
            };
            match sock.setsockopt(level, opt, &bytes) {
                Ok(()) => BifRet::ok(env.ctx.brand_raw(RawWord::atom(ATOM_OK))),
                Err(e) => alloc_io_error(env.ctx, env.meta.atoms, &e),
            }
        }
        ResolvedOptTarget::Otp(code) => {
            match code {
                1001 => {
                    let Some(b) = read_bool(val_w) else {
                        return alloc_nif_invalid(env.ctx, env.meta.atoms, "value");
                    };
                    res.control().otp_opts.debug = b;
                }
                1002 => {
                    let Some(b) = read_bool(val_w) else {
                        return alloc_nif_invalid(env.ctx, env.meta.atoms, "value");
                    };
                    res.control().otp_opts.iow = b;
                }
                1003 => {
                    // OTP `esock_setopt_otp_ctrl_proc` checks the caller first.
                    let owner = res.owner_pid();
                    if owner != RawWord::NIL && env.meta.self_pid != owner {
                        return alloc_error_invalid(env, "not_owner");
                    }
                    if val_w.as_pid().is_none() {
                        return alloc_nif_invalid(env.ctx, env.meta.atoms, "value");
                    }
                    let reg = socket_registry_from_env(env);
                    match reg.transfer_owner(id, env.meta.self_pid, val_w) {
                        Ok(()) => {}
                        Err("not_owner") => return alloc_error_invalid(env, "not_owner"),
                        Err(reason) => return alloc_error_atom(env.ctx, env.meta.atoms, reason),
                    }
                }
                1004 => {
                    let parsed = if atom_eq(env.meta.atoms, val_w, "default") {
                        Some(CoreSocketRcvBuf::Single(8192))
                    } else if let Some(n) = read_int_i64(&env.ctx.heap, val_w).filter(|&v| v > 0) {
                        Some(CoreSocketRcvBuf::Single(n))
                    } else if let Some([cnt_w, sz_w]) = read_tuple(&env.ctx.heap, val_w)
                        && let Some(count) = read_int_i64(&env.ctx.heap, *cnt_w).filter(|&v| v > 0)
                        && let Some(size) = (if atom_eq(env.meta.atoms, *sz_w, "default") {
                            Some(8192)
                        } else {
                            read_int_i64(&env.ctx.heap, *sz_w).filter(|&v| v > 0)
                        })
                    {
                        Some(CoreSocketRcvBuf::Multi { count, size })
                    } else {
                        None
                    };
                    let Some(cfg) = parsed else {
                        return alloc_nif_invalid(env.ctx, env.meta.atoms, "value");
                    };
                    res.control().otp_opts.rcvbuf = cfg;
                }
                1006 => {
                    let parsed = if atom_eq(env.meta.atoms, val_w, "default") {
                        Some(1024)
                    } else {
                        read_int_i64(&env.ctx.heap, val_w).filter(|&v| v > 0)
                    };
                    let Some(n) = parsed else {
                        return alloc_nif_invalid(env.ctx, env.meta.atoms, "value");
                    };
                    res.control().otp_opts.rcvctrlbuf = n;
                }
                1007 => {
                    let parsed = if atom_eq(env.meta.atoms, val_w, "default") {
                        Some(1024)
                    } else {
                        read_int_i64(&env.ctx.heap, val_w).filter(|&v| v > 0)
                    };
                    let Some(n) = parsed else {
                        return alloc_nif_invalid(env.ctx, env.meta.atoms, "value");
                    };
                    res.control().otp_opts.sndctrlbuf = n;
                }
                1010 => {
                    // OTP `esock_setopt_otp_use_registry`: registration can
                    // only be turned on.
                    if read_bool(val_w) != Some(true) {
                        return alloc_nif_invalid(env.ctx, env.meta.atoms, "value");
                    }
                    let notify_add = {
                        let mut ctrl = res.control();
                        !core::mem::replace(&mut ctrl.otp_opts.use_registry, true)
                    };
                    if notify_add {
                        socket_registry_from_env(env).emit_notifications(&[
                            CoreSocketNotification::Registry {
                                add: true,
                                sock: id,
                                from_pid: env.meta.self_pid,
                            },
                        ]);
                    }
                }
                1011 => {
                    let Some(b) = read_bool(val_w) else {
                        return alloc_nif_invalid(env.ctx, env.meta.atoms, "value");
                    };
                    res.control().otp_opts.select_read = b;
                }
                1009 => {
                    // OTP `esock_setopt_otp_meta`: only the controller sets meta.
                    let owner = res.owner_pid();
                    if owner != RawWord::NIL && env.meta.self_pid != owner {
                        return alloc_error_invalid(env, "not_owner");
                    }
                    let Ok(row) = dreamvm_core_heap::ets_full::DetachedRow::from_heap_mut(
                        &mut env.ctx.heap,
                        val_w,
                    ) else {
                        return alloc_nif_invalid(env.ctx, env.meta.atoms, "value");
                    };
                    res.control().otp_opts.meta = Some(row);
                }
                _ => {
                    let inv = RawWord::atom(env.meta.atoms.intern("invalid"));
                    let otp_so = RawWord::atom(env.meta.atoms.intern("otp_socket_option"));
                    let inner = alloc_tuple2_raw(env.ctx, otp_so, RawWord::small(i64::from(code)));
                    let reason = alloc_tuple2_raw(env.ctx, inv, inner);
                    // OTP esock_setopt_otp raises error:{invalid, {otp_socket_option, Opt}}.
                    return raise_cold_raw(ExcClass::Error, reason);
                }
            }
            BifRet::ok(env.ctx.brand_raw(RawWord::atom(ATOM_OK)))
        }
    }
}

/// The native-endian `int` at the start of a zero-filled getsockopt buffer,
/// read whatever length the kernel returned, as OTP's `esock_getopt_int`
/// reads its zero-initialized `int`.
fn leading_i32(buf: &[u8]) -> i32 {
    let mut int = [0u8; 4];
    let n = buf.len().min(4);
    int[..n].copy_from_slice(&buf[..n]);
    i32::from_ne_bytes(int)
}

fn read_socket_int_option<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    res: &CoreSocketResource,
    opt: i32,
    encode: fn(&AtomTable, i32) -> RawWord,
) -> BifRet<'call> {
    let mut buf = [0u8; 4];
    {
        let guard = res
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(sock) = guard.as_ref() else {
            return alloc_error_atom(env.ctx, env.meta.atoms, "closed");
        };
        if let Err(e) = sock.getsockopt_into(libc::SOL_SOCKET, opt, &mut buf) {
            return alloc_io_error(env.ctx, env.meta.atoms, &e);
        }
    }
    let value = encode(env.meta.atoms, leading_i32(&buf));
    alloc_ok_tuple(env.ctx, value)
}

fn execute_getopt_target<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    res: &CoreSocketResource,
    target: ResolvedOptTarget,
    native_spec_w: Option<RawWord>,
) -> BifRet<'call> {
    match target {
        // OTP `esock_getopt_sock_domain` and `_type` ask the kernel.
        ResolvedOptTarget::SocketType => read_socket_int_option(env, res, libc::SO_TYPE, type_term),
        #[cfg(target_os = "linux")]
        ResolvedOptTarget::SocketDomain => {
            read_socket_int_option(env, res, libc::SO_DOMAIN, domain_term)
        }
        #[cfg(target_os = "linux")]
        ResolvedOptTarget::SocketProtocol => {
            // OTP `esock_getopt_sock_protocol` answers the number, or
            // `default` for AF_LOCAL's zero; `prim_socket` names the number
            // from its protocols table.
            let protocol = if res.protocol == 0 && res.domain == libc::AF_UNIX {
                RawWord::atom(env.meta.atoms.intern("default"))
            } else {
                RawWord::small(i64::from(res.protocol))
            };
            alloc_ok_tuple(env.ctx, protocol)
        }
        ResolvedOptTarget::SocketLinger => {
            let mut buf = [0u8; 8];
            let got = {
                let guard = res
                    .inner
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let Some(sock) = guard.as_ref() else {
                    return alloc_error_atom(env.ctx, env.meta.atoms, "closed");
                };
                match sock.getsockopt_into(libc::SOL_SOCKET, libc::SO_LINGER, &mut buf) {
                    Ok(n) => n,
                    Err(e) => return alloc_io_error(env.ctx, env.meta.atoms, &e),
                }
            };
            if got < 8 {
                return alloc_error_atom(env.ctx, env.meta.atoms, "einval");
            }
            let onoff = i32::from_ne_bytes([buf[0], buf[1], buf[2], buf[3]]) != 0;
            let linger = i32::from_ne_bytes([buf[4], buf[5], buf[6], buf[7]]);
            let pairs = [
                (
                    RawWord::atom(env.meta.atoms.intern("linger")),
                    RawWord::small(i64::from(linger)),
                ),
                (
                    RawWord::atom(env.meta.atoms.intern("onoff")),
                    RawWord::atom(if onoff { ATOM_TRUE } else { ATOM_FALSE }),
                ),
            ];
            let map_w = alloc_map_from_raw_pairs(env.ctx, &pairs);
            alloc_ok_tuple(env.ctx, map_w)
        }
        ResolvedOptTarget::Structured {
            kind: ("ip", "pktoptions"),
            level,
            opt,
        } => {
            // `esock_getopt_pktoptions` reads into a `{otp, rcvctrlbuf}` buffer.
            let size = res.control().otp_opts.rcvctrlbuf;
            // Only the returned bytes are decoded, so the crate's I/O cap
            // bounds the buffer without changing the answer.
            let mut buf = vec![0u8; usize::try_from(size).unwrap_or(1024).min(MAX_INET_IO_BYTES)];
            let got = {
                let guard = res
                    .inner
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let Some(sock) = guard.as_ref() else {
                    return alloc_error_atom(env.ctx, env.meta.atoms, "closed");
                };
                match sock.getsockopt_into(level, opt, &mut buf) {
                    Ok(n) => n,
                    Err(e) => return alloc_io_error(env.ctx, env.meta.atoms, &e),
                }
            };
            let value = ancillary::alloc_pktoptions(env, &buf[..got.min(buf.len())]);
            alloc_ok_tuple(env.ctx, value)
        }
        ResolvedOptTarget::Structured { kind, level, opt } => {
            if !matches!(
                kind,
                ("ip" | "ipv6", "mtu_discover")
                    | ("ip", "tos" | "multicast_if")
                    | ("ipv6", "multicast_hops" | "unicast_hops")
            ) {
                return alloc_nif_invalid(env.ctx, env.meta.atoms, "socket_option");
            }
            let mut buf = [0u8; 4];
            {
                let guard = res
                    .inner
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let Some(sock) = guard.as_ref() else {
                    return alloc_error_atom(env.ctx, env.meta.atoms, "closed");
                };
                if let Err(e) = sock.getsockopt_into(level, opt, &mut buf) {
                    return alloc_io_error(env.ctx, env.meta.atoms, &e);
                }
            }
            let value = leading_i32(&buf);
            let val_w = match kind {
                ("ip", "multicast_if") => {
                    let [a, b, c, d] = buf.map(|byte| RawWord::small(i64::from(byte)));
                    alloc_tuple4_raw(env.ctx, a, b, c, d)
                }
                ("ip", "tos") => alloc_ip_tos_map(env.ctx, env.meta.atoms, value),
                ("ip", "mtu_discover") => ip_tos_name(IP_MTU_DISCOVER_MODES, value)
                    .map_or(RawWord::small(i64::from(value)), |name| {
                        RawWord::atom(env.meta.atoms.intern(name))
                    }),
                ("ipv6", "mtu_discover") => ip_tos_name(IPV6_MTU_DISCOVER_MODES, value)
                    .map_or(RawWord::small(i64::from(value)), |name| {
                        RawWord::atom(env.meta.atoms.intern(name))
                    }),
                _ => RawWord::small(i64::from(value)),
            };
            alloc_ok_tuple(env.ctx, val_w)
        }
        ResolvedOptTarget::Plain(opt) => {
            if opt.access == OptAccess::WriteOnly {
                return alloc_error_atom(env.ctx, env.meta.atoms, "einval");
            }
            let max_len = match opt.shape {
                OptShape::Bool | OptShape::Int => 4,
                #[cfg(target_os = "linux")]
                OptShape::Uint => 4,
                #[cfg(target_os = "linux")]
                OptShape::Str { read_max, .. } => read_max,
            };
            let mut buf = vec![0u8; max_len];
            let got_len = {
                let guard = res
                    .inner
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let Some(sock) = guard.as_ref() else {
                    return alloc_error_atom(env.ctx, env.meta.atoms, "closed");
                };
                match sock.getsockopt_into(opt.sys_level, opt.sys_opt, &mut buf) {
                    Ok(len) => len,
                    Err(e) => return alloc_io_error(env.ctx, env.meta.atoms, &e),
                }
            };
            buf.truncate(got_len);
            let val_w = match opt.shape {
                OptShape::Bool => RawWord::atom(if leading_i32(&buf) != 0 {
                    ATOM_TRUE
                } else {
                    ATOM_FALSE
                }),
                OptShape::Int => alloc_i64_word(&mut env.ctx.heap, i64::from(leading_i32(&buf))),
                #[cfg(target_os = "linux")]
                OptShape::Uint => {
                    let v = u32::from_ne_bytes(leading_i32(&buf).to_ne_bytes());
                    alloc_u64_word(&mut env.ctx.heap, u64::from(v))
                }
                #[cfg(target_os = "linux")]
                OptShape::Str { strip_nul, .. } => {
                    let mut slice = buf.as_slice();
                    if strip_nul && slice.last() == Some(&0) {
                        slice = slice.get(..slice.len() - 1).unwrap_or(&[]);
                    }
                    match alloc_charlist(env.ctx, slice) {
                        Ok(w) => w,
                        Err(e) => return BifRet::err(e),
                    }
                }
            };
            alloc_ok_tuple(env.ctx, val_w)
        }
        ResolvedOptTarget::Raw { level, opt } => {
            let spec_w = native_spec_w.unwrap_or(RawWord::atom(env.meta.atoms.intern("integer")));
            // OTP `esock_getopt_native`: a size, `integer`, `boolean`, or a
            // binary that is both the input value and the buffer size.
            // A size is a C `int` in OTP; the kernel rejects a negative one,
            // and zero probes the option with no buffer at all.
            let size = read_int_i64(&env.ctx.heap, spec_w);
            let mut buf = match size.map(i32::try_from) {
                Some(Ok(n)) if n < 0 => return alloc_error_atom(env.ctx, env.meta.atoms, "einval"),
                Some(Ok(n)) => vec![0u8; usize::try_from(n).unwrap_or(0).min(MAX_INET_IO_BYTES)],
                Some(Err(_)) => return alloc_nif_invalid(env.ctx, env.meta.atoms, "value"),
                None => match read_bin_bytes(&env.ctx.heap, spec_w) {
                    Some(bin) => bin,
                    None if atom_eq(env.meta.atoms, spec_w, "integer")
                        || atom_eq(env.meta.atoms, spec_w, "boolean") =>
                    {
                        vec![0u8; 4]
                    }
                    None => return alloc_nif_invalid(env.ctx, env.meta.atoms, "value"),
                },
            };
            let got_len = {
                let guard = res
                    .inner
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let Some(sock) = guard.as_ref() else {
                    return alloc_error_atom(env.ctx, env.meta.atoms, "closed");
                };
                if buf.is_empty() && size.is_some() {
                    return match sock.getsockopt_probe(level, opt) {
                        Ok(()) => BifRet::ok(env.ctx.brand_raw(RawWord::atom(ATOM_OK))),
                        Err(e) => alloc_io_error(env.ctx, env.meta.atoms, &e),
                    };
                }
                match sock.getsockopt_into(level, opt, &mut buf) {
                    Ok(len) => len,
                    Err(e) => return alloc_io_error(env.ctx, env.meta.atoms, &e),
                }
            };
            // OTP `esock_getopt_bool_opt` and `esock_getopt_int_opt`.
            if atom_eq(env.meta.atoms, spec_w, "boolean") {
                let b = leading_i32(&buf) != 0;
                return alloc_ok_tuple(
                    env.ctx,
                    RawWord::atom(if b { ATOM_TRUE } else { ATOM_FALSE }),
                );
            }
            if atom_eq(env.meta.atoms, spec_w, "integer") {
                let iw = alloc_i64_word(&mut env.ctx.heap, i64::from(leading_i32(&buf)));
                return alloc_ok_tuple(env.ctx, iw);
            }
            let slice = buf.get(..got_len).unwrap_or(&[]);
            let bin = alloc_binary_raw(&mut env.ctx.heap, slice);
            alloc_ok_tuple(env.ctx, bin)
        }
        ResolvedOptTarget::Otp(code) => {
            let ctrl = res.control();
            let opts = &ctrl.otp_opts;
            let val_w = match code {
                1001 => RawWord::atom(if opts.debug { ATOM_TRUE } else { ATOM_FALSE }),
                1002 => RawWord::atom(if opts.iow { ATOM_TRUE } else { ATOM_FALSE }),
                1003 => res.owner_pid(),
                1004 => match opts.rcvbuf {
                    CoreSocketRcvBuf::Single(n) => alloc_i64_word(&mut env.ctx.heap, n),
                    CoreSocketRcvBuf::Multi { count, size } => {
                        let cw = alloc_i64_word(&mut env.ctx.heap, count);
                        let sw = alloc_i64_word(&mut env.ctx.heap, size);
                        alloc_tuple2_raw(env.ctx, cw, sw)
                    }
                },
                1006 => alloc_i64_word(&mut env.ctx.heap, opts.rcvctrlbuf),
                1007 => alloc_i64_word(&mut env.ctx.heap, opts.sndctrlbuf),
                1008 => RawWord::small(i64::from(res.raw_fd)),
                1009 => match &opts.meta {
                    Some(row) => row.copy_to_heap(&mut env.ctx.heap, row.root),
                    None => RawWord::atom(env.meta.atoms.intern("undefined")),
                },
                1010 => RawWord::atom(if opts.use_registry {
                    ATOM_TRUE
                } else {
                    ATOM_FALSE
                }),
                1011 => RawWord::atom(if opts.select_read {
                    ATOM_TRUE
                } else {
                    ATOM_FALSE
                }),
                1999 => domain_term(env.meta.atoms, res.domain),
                _ => return alloc_error_atom(env.ctx, env.meta.atoms, "einval"),
            };
            drop(ctrl);
            alloc_ok_tuple(env.ctx, val_w)
        }
    }
}

/// `prim_socket:nif_setopt/5` (`(SRef, NumLevel, NumOpt, Value, NativeValue) -> ok | {error, Reason}`)
pub fn cbif_prim_socket_nif_setopt_5<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [sock_v, a1_v, a2_v, a3_v, a4_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let (id, res) = match resolve_socket_resource(env.ctx, env.meta.atoms, sock_v.raw(BIF_RAW)) {
        Ok(p) => p,
        Err(ret) => return ret,
    };
    let native_flag = read_int_i64(&env.ctx.heap, a4_v.raw(BIF_RAW)) == Some(1);
    let target = match decode_nif_level_opt(env, *a1_v, *a2_v) {
        Ok((NifOptLevel::Otp, _)) if native_flag => return BifRet::err(BifErr::BadArg),
        Ok((NifOptLevel::Otp, opt)) => ResolvedOptTarget::Otp(opt),
        Ok((NifOptLevel::Host(level), opt)) => match resolve_host_opt(level, opt, native_flag) {
            Some(target) => target,
            None => return alloc_nif_invalid(env.ctx, env.meta.atoms, "socket_option"),
        },
        Err(ret) => return ret,
    };
    execute_setopt_target(env, id, &res, target, a3_v.raw(BIF_RAW))
}

/// `prim_socket:nif_getopt/5` (`(SRef, NumLevel, NumOpt, Kind, ValueOrSpec)`)
pub fn cbif_prim_socket_nif_getopt_5<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [sock_v, a1_v, a2_v, a3_v, a4_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let (_id, res) = match resolve_socket_resource(env.ctx, env.meta.atoms, sock_v.raw(BIF_RAW)) {
        Ok(p) => p,
        Err(ret) => return ret,
    };
    let is_native = atom_eq(env.meta.atoms, a3_v.raw(BIF_RAW), "native");
    // OTP reads `otp` options only through `nif_getopt/3`.
    let target = match decode_nif_level_opt(env, *a1_v, *a2_v) {
        Ok((NifOptLevel::Otp, _)) => return BifRet::err(BifErr::BadArg),
        Ok((NifOptLevel::Host(level), opt)) => match resolve_host_opt(level, opt, is_native) {
            Some(target) => target,
            None => return alloc_nif_invalid(env.ctx, env.meta.atoms, "socket_option"),
        },
        Err(ret) => return ret,
    };
    // With kind `value`, OTP passes the value only to SCTP association
    // queries (`peer_addr_info`, `status`); those answer
    // `{invalid, socket_option}` here, so no getter reads it.
    let spec_opt = is_native.then_some(a4_v.raw(BIF_RAW));
    execute_getopt_target(env, &res, target, spec_opt)
}

/// `prim_socket:nif_getopt/3` (`(SRef, NumLevel, NumOpt)`)
pub fn cbif_prim_socket_nif_getopt_3<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [sock_v, a1_v, a2_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let target_opt = match decode_nif_level_opt(env, *a1_v, *a2_v) {
        Ok((NifOptLevel::Otp, opt)) => Some(ResolvedOptTarget::Otp(opt)),
        Ok((NifOptLevel::Host(level), opt)) => resolve_host_opt(level, opt, false),
        Err(ret) => return ret,
    };
    if matches!(target_opt, Some(ResolvedOptTarget::Otp(1010)))
        && let Ok(id) = extract_socket_handle(env.ctx, env.meta.atoms, sock_v.raw(BIF_RAW))
    {
        let reg = socket_registry_from_env(env);
        if reg.get_socket(id).is_none()
            && let Some(closed) = reg.get_closed_info(id)
        {
            let w = RawWord::atom(if closed.use_registry {
                ATOM_TRUE
            } else {
                ATOM_FALSE
            });
            return alloc_ok_tuple(env.ctx, w);
        }
    }
    let (_id, res) = match resolve_socket_resource(env.ctx, env.meta.atoms, sock_v.raw(BIF_RAW)) {
        Ok(p) => p,
        Err(ret) => return ret,
    };
    let Some(target) = target_opt else {
        return alloc_nif_invalid(env.ctx, env.meta.atoms, "socket_option");
    };
    execute_getopt_target(env, &res, target, None)
}

/// `prim_socket:nif_info/0`: global socket counters and backend information.
pub fn cbif_prim_socket_nif_info_0<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    if !args.is_empty() {
        return BifRet::err(BifErr::BadArity);
    }
    let reg = socket_registry_from_env(env);
    let live_ids: Vec<ColdHandleId> = {
        let guard = reg
            .registry_index
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.live_ids.values().map(|&(id, _)| id).collect()
    };
    let mut num_sockets = 0u64;
    let mut num_dinet = 0u64;
    let mut num_dinet6 = 0u64;
    let mut num_tstreams = 0u64;
    let mut num_tdgrams = 0u64;
    let mut num_tseqpkgs = 0u64;
    let mut num_ptcp = 0u64;
    let mut num_pudp = 0u64;
    let mut num_psctp = 0u64;
    let mut num_pip = 0u64;
    for id in live_ids {
        if let Some(res) = reg.get_socket(id)
            && !res.is_closed()
        {
            num_sockets += 1;
            match res.domain {
                libc::AF_INET => num_dinet += 1,
                // OTP's `esock_inc_socket` counts AF_LOCAL under numDomainInet6,
                // so `num_dlocal` stays zero (an OTP 29.1.2 `prim_socket_nif.c` bug).
                libc::AF_INET6 | libc::AF_UNIX => num_dinet6 += 1,
                _ => {}
            }
            match res.base_socktype() {
                libc::SOCK_STREAM => num_tstreams += 1,
                libc::SOCK_DGRAM => num_tdgrams += 1,
                libc::SOCK_SEQPACKET => num_tseqpkgs += 1,
                _ => {}
            }
            // OTP `esock_inc_socket` classifies by protocol alone, so a
            // local socket's zero counts as IP, and MPTCP as TCP.
            match res.protocol {
                libc::IPPROTO_IP => num_pip += 1,
                libc::IPPROTO_TCP => num_ptcp += 1,
                #[cfg(any(target_os = "linux", target_os = "android"))]
                libc::IPPROTO_MPTCP => num_ptcp += 1,
                libc::IPPROTO_UDP => num_pudp += 1,
                crate::net::sctp_sys::IPPROTO_SCTP => num_psctp += 1,
                _ => {}
            }
        }
    }
    let counter_pairs = [
        (
            RawWord::atom(env.meta.atoms.intern("num_cnt_bits")),
            RawWord::small(64),
        ),
        (
            RawWord::atom(env.meta.atoms.intern("num_dinet")),
            alloc_u64_word(&mut env.ctx.heap, num_dinet),
        ),
        (
            RawWord::atom(env.meta.atoms.intern("num_dinet6")),
            alloc_u64_word(&mut env.ctx.heap, num_dinet6),
        ),
        (
            RawWord::atom(env.meta.atoms.intern("num_dlocal")),
            RawWord::small(0),
        ),
        (
            RawWord::atom(env.meta.atoms.intern("num_pip")),
            alloc_u64_word(&mut env.ctx.heap, num_pip),
        ),
        (
            RawWord::atom(env.meta.atoms.intern("num_psctp")),
            alloc_u64_word(&mut env.ctx.heap, num_psctp),
        ),
        (
            RawWord::atom(env.meta.atoms.intern("num_ptcp")),
            alloc_u64_word(&mut env.ctx.heap, num_ptcp),
        ),
        (
            RawWord::atom(env.meta.atoms.intern("num_pudp")),
            alloc_u64_word(&mut env.ctx.heap, num_pudp),
        ),
        (
            RawWord::atom(env.meta.atoms.intern("num_sockets")),
            alloc_u64_word(&mut env.ctx.heap, num_sockets),
        ),
        (
            RawWord::atom(env.meta.atoms.intern("num_tdgrams")),
            alloc_u64_word(&mut env.ctx.heap, num_tdgrams),
        ),
        (
            RawWord::atom(env.meta.atoms.intern("num_tseqpkgs")),
            alloc_u64_word(&mut env.ctx.heap, num_tseqpkgs),
        ),
        (
            RawWord::atom(env.meta.atoms.intern("num_tstreams")),
            alloc_u64_word(&mut env.ctx.heap, num_tstreams),
        ),
    ];
    let counters_w = alloc_map_from_raw_pairs(env.ctx, &counter_pairs);
    let io_backend_pairs = [
        (
            RawWord::atom(env.meta.atoms.intern("name")),
            RawWord::atom(env.meta.atoms.intern("tokio")),
        ),
        (
            RawWord::atom(env.meta.atoms.intern("sctp")),
            RawWord::atom(env.meta.atoms.intern("undefined")),
        ),
    ];
    let io_backend_w = alloc_map_from_raw_pairs(env.ctx, &io_backend_pairs);
    let iov_max = i64::try_from(host_iov_max()).unwrap_or(i64::MAX);
    let false_w = RawWord::atom(env.meta.atoms.intern("false"));
    // The default `use_registry/1` set for sockets opened from now on.
    let use_registry = reg.default_use_registry.load(Ordering::Acquire);
    let use_registry_w =
        RawWord::atom(
            env.meta
                .atoms
                .intern(if use_registry { "true" } else { "false" }),
        );
    let pairs = [
        (RawWord::atom(env.meta.atoms.intern("counters")), counters_w),
        (
            RawWord::atom(env.meta.atoms.intern("debug")),
            RawWord::atom(flag_atom(reg.debug.load(Ordering::Acquire))),
        ),
        (RawWord::atom(env.meta.atoms.intern("eei")), false_w),
        (
            RawWord::atom(env.meta.atoms.intern("io_backend")),
            io_backend_w,
        ),
        (
            RawWord::atom(env.meta.atoms.intern("iov_max")),
            RawWord::small(iov_max),
        ),
        (RawWord::atom(env.meta.atoms.intern("iow")), false_w),
        (
            RawWord::atom(env.meta.atoms.intern("socket_debug")),
            RawWord::atom(flag_atom(reg.socket_debug.load(Ordering::Acquire))),
        ),
        (
            RawWord::atom(env.meta.atoms.intern("use_registry")),
            use_registry_w,
        ),
    ];
    let map_w = alloc_map_from_raw_pairs(env.ctx, &pairs);
    BifRet::ok(env.ctx.brand_raw(map_w))
}

/// `prim_socket:nif_info/1`: per-socket counters and metadata. `protocol` is
/// numeric; `prim_socket:info/1` names it from the protocols table.
pub fn cbif_prim_socket_nif_info_1<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [sock_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let Ok(id) = extract_socket_handle(env.ctx, env.meta.atoms, sock_v.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    let reg = socket_registry_from_env(env);
    let (domain, socktype, protocol, owner_p, snap, readers, writers, acceptors, states, from_fd) =
        if let Some(res) = reg.get_socket(id) {
            let snap = res.snapshot_counters();
            let (readers, writers, acceptors, closed, states) = {
                let ctrl = res.control();
                let (r, w, a) = ctrl.requests.counts();
                let closing = if ctrl.closed {
                    ESOCK_STATE_CLOSING | ESOCK_STATE_CLOSED
                } else {
                    0
                };
                (
                    r,
                    w,
                    a,
                    ctrl.closed,
                    (ctrl.read_state | closing, ctrl.write_state | closing),
                )
            };
            let owner = if closed {
                RawWord::NIL
            } else {
                res.owner_pid()
            };
            (
                res.domain,
                res.socktype,
                res.protocol,
                owner,
                snap,
                readers,
                writers,
                acceptors,
                states,
                res.from_fd,
            )
        } else if let Some(closed) = reg.get_closed_info(id) {
            (
                closed.domain,
                closed.socktype,
                closed.protocol,
                RawWord::NIL,
                closed.counters,
                0,
                0,
                0,
                closed.states,
                closed.from_fd,
            )
        } else {
            return BifRet::err(BifErr::BadArg);
        };
    let ctr_pairs: Vec<_> = snap
        .named()
        .into_iter()
        .chain(
            snap.sendfile
                .iter()
                .flat_map(SendfileCountersSnapshot::named),
        )
        .map(|(name, value)| {
            (
                RawWord::atom(env.meta.atoms.intern(name)),
                alloc_u64_word(&mut env.ctx.heap, value),
            )
        })
        .collect();
    let ctrs_w = alloc_map_from_raw_pairs(env.ctx, &ctr_pairs);
    let (domain_w, type_w) = (
        domain_term(env.meta.atoms, domain),
        type_term(env.meta.atoms, socktype),
    );
    // OTP 29 `prim_socket.erl:266`: `#{protocol := NumProtocol} = nif_info(SockRef)`
    let proto_w = RawWord::small(i64::from(protocol));
    let owner_w = if owner_p == RawWord::NIL {
        RawWord::atom(env.meta.atoms.intern("undefined"))
    } else {
        owner_p
    };
    // `esock_socket_info_ctype`: OTP checks `descP->origFD == INVALID_SOCKET` (`-1`),
    // so `socket:open(-1, #{dup => false, ...})` reports `ctype => normal`.
    let ctype_w = match from_fd {
        None | Some(CoreSocketFromFd { fd: -1, .. }) => {
            RawWord::atom(env.meta.atoms.intern("normal"))
        }
        Some(CoreSocketFromFd {
            fd,
            duplicated: true,
        }) => alloc_tuple2_raw(
            env.ctx,
            RawWord::atom(env.meta.atoms.intern("fromfd")),
            RawWord::small(i64::from(fd)),
        ),
        Some(_) => RawWord::atom(env.meta.atoms.intern("fromfd")),
    };
    let mut state_list = |bits: u16| -> RawWord {
        let names: Vec<RawWord> = ESOCK_STATE_NAMES
            .iter()
            .filter(|(bit, _)| bits & bit != 0)
            .map(|(_, name)| RawWord::atom(env.meta.atoms.intern(name)))
            .collect();
        alloc_list_words(env.ctx, &names)
    };
    let rstates_w = state_list(states.0);
    let wstates_w = state_list(states.1);
    let pairs = [
        (RawWord::atom(env.meta.atoms.intern("counters")), ctrs_w),
        (RawWord::atom(env.meta.atoms.intern("ctype")), ctype_w),
        (RawWord::atom(env.meta.atoms.intern("domain")), domain_w),
        (
            RawWord::atom(env.meta.atoms.intern("num_acceptors")),
            alloc_u64_word(&mut env.ctx.heap, acceptors),
        ),
        (
            RawWord::atom(env.meta.atoms.intern("num_readers")),
            alloc_u64_word(&mut env.ctx.heap, readers),
        ),
        (
            RawWord::atom(env.meta.atoms.intern("num_writers")),
            alloc_u64_word(&mut env.ctx.heap, writers),
        ),
        (RawWord::atom(env.meta.atoms.intern("owner")), owner_w),
        (RawWord::atom(env.meta.atoms.intern("protocol")), proto_w),
        (RawWord::atom(env.meta.atoms.intern("rstates")), rstates_w),
        (RawWord::atom(env.meta.atoms.intern("type")), type_w),
        (RawWord::atom(env.meta.atoms.intern("wstates")), wstates_w),
    ];
    let info_w = alloc_map_from_raw_pairs(env.ctx, &pairs);
    BifRet::ok(env.ctx.brand_raw(info_w))
}

/// `prim_socket:nif_cancel/3` (`(SRef, Op, SelectRef) -> ok | select_sent |
/// not_found | {error, Reason}`). OTP: `nif_cancel`, `esock_cancel`, and the
/// `essio_cancel_*` functions.
pub fn cbif_prim_socket_nif_cancel_3<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [sock_v, op_v, ref_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let Some(op) = atom_name_owned(env.meta.atoms, op_v.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    if !is_reference_word(&env.ctx.heap, ref_v.raw(BIF_RAW)) {
        return BifRet::err(BifErr::BadArg);
    }
    // Only a local reference can name an operation of this node; any other
    // reference finds nothing.
    let ref_id = parse_select_ref_id(&env.ctx.heap, ref_v.raw(BIF_RAW));
    let (id, res) = match resolve_socket_resource(env.ctx, env.meta.atoms, sock_v.raw(BIF_RAW)) {
        Ok(p) => p,
        Err(ret) => return ret,
    };
    let reg = socket_registry_from_env(env);
    let kind = match op.as_str() {
        "recv" | "recvfrom" | "recvmsg" | "recvmmsg" => CoreRequestKind::Reader,
        "send" | "sendto" | "sendmsg" | "sendmmsg" | "sendv" | "sendfile" => {
            CoreRequestKind::Writer
        }
        "accept" => CoreRequestKind::Acceptor,
        "connect" => {
            // Only the process whose connect is pending can cancel it, and
            // only then does the socket stop connecting. Verified against OTP
            // 29.1.2 `essio_cancel_connect`: unknown/unmatched connect cancel
            // returns `{error, not_found}`.
            let (matched, select_cancelled, claimed) = {
                let mut ctrl = res.control();
                match ctrl.connect_state {
                    ConnectState::Connecting {
                        pid, select_ref, ..
                    } if Some((pid, select_ref)) == ref_id.map(|r| (env.meta.self_pid, r)) => {
                        ctrl.connect_state = ConnectState::Idle;
                        ctrl.write_state &= !ESOCK_STATE_CONNECTING;
                        // `enif_select(CANCEL)` takes the descriptor, as in
                        // `cancel_scoped`.
                        let mut stolen = Vec::new();
                        if let Some(key) = res.fd_key {
                            stolen = res.claim_descriptor(&mut ctrl, &mut res.armed.lock(), key);
                        }
                        let before = ctrl.selects.len();
                        ctrl.selects.retain(|w| w.select_ref != select_ref);
                        let changed = ctrl.selects.len() != before;
                        res.sync_armed(&ctrl.selects);
                        for w in &stolen {
                            res.unlink_if_unreferenced(&ctrl, w.caller_pid);
                        }
                        res.unlink_if_unreferenced(&ctrl, pid);
                        (true, changed, res.fd_key.is_some())
                    }
                    _ => (false, false, false),
                }
            };
            if !matched {
                return alloc_error_atom(env.ctx, env.meta.atoms, "not_found");
            }
            if select_cancelled || claimed {
                reg.wake_reactor();
            }
            let answer = if select_cancelled {
                ATOM_OK
            } else {
                env.meta.atoms.intern("select_sent")
            };
            return BifRet::ok(env.ctx.brand_raw(RawWord::atom(answer)));
        }
        _ => return BifRet::err(BifErr::BadArg),
    };
    let outcome = ref_id.map_or(CoreCancel::NotFound, |ref_id| {
        reg.cancel_scoped(id, ref_id, Some((kind, env.meta.self_pid)))
    });
    let answer = match outcome {
        CoreCancel::Cancelled => ATOM_OK,
        CoreCancel::SelectSent => env.meta.atoms.intern("select_sent"),
        CoreCancel::NotFound => env.meta.atoms.intern("not_found"),
    };
    BifRet::ok(env.ctx.brand_raw(RawWord::atom(answer)))
}

/// `prim_socket:nif_supports/0` & `prim_socket:supports/0`
pub fn cbif_prim_socket_nif_supports_0<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    if !args.is_empty() {
        return BifRet::err(BifErr::BadArity);
    }
    let sctp = host_supports_sctp_for_core();
    let feats = [
        ("sctp", sctp),
        ("ipv6", true),
        ("local", true),
        ("netns", cfg!(target_os = "linux")),
        (
            "sendfile",
            cfg!(any(target_os = "linux", target_os = "android")),
        ),
    ];
    let mut pairs = Vec::with_capacity(feats.len());
    for (f, supported) in feats {
        pairs.push(alloc_tuple2_raw(
            env.ctx,
            RawWord::atom(env.meta.atoms.intern(f)),
            RawWord::atom(if supported { ATOM_TRUE } else { ATOM_FALSE }),
        ));
    }
    let list_w = alloc_list_words(env.ctx, &pairs);
    BifRet::ok(env.ctx.brand_raw(list_w))
}

/// `prim_socket:nif_supports/1` -> raw host numbers consumed by OTP 29 `prim_socket:init/0`
pub fn cbif_prim_socket_nif_supports_1<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [key_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    // `esock_supports_1` answers `[]` for any key it does not name.
    let Some(cat) = atom_name_owned(env.meta.atoms, key_v.raw(BIF_RAW)) else {
        return BifRet::ok(env.ctx.brand_raw(RawWord::NIL));
    };
    match cat.as_str() {
        "ioctl_requests" => {
            let mut out = Vec::with_capacity(crate::net::socket_ioctl::IOCTL_REQUESTS.len());
            for (name, code, _) in crate::net::socket_ioctl::IOCTL_REQUESTS {
                let code_w = alloc_i64_word(&mut env.ctx.heap, *code as i64);
                out.push(alloc_tuple2_raw(
                    env.ctx,
                    RawWord::atom(env.meta.atoms.intern(name)),
                    code_w,
                ));
            }
            let list_w = alloc_list_words(env.ctx, &out);
            BifRet::ok(env.ctx.brand_raw(list_w))
        }
        "ioctl_flags" => {
            let mut out = Vec::with_capacity(crate::net::socket_ioctl::IOCTL_FLAGS.len());
            for (name, bit) in crate::net::socket_ioctl::IOCTL_FLAGS {
                let bit_w = alloc_i64_word(&mut env.ctx.heap, i64::from(*bit));
                out.push(alloc_tuple2_raw(
                    env.ctx,
                    RawWord::atom(env.meta.atoms.intern(name)),
                    bit_w,
                ));
            }
            let list_w = alloc_list_words(env.ctx, &out);
            BifRet::ok(env.ctx.brand_raw(list_w))
        }
        "msg_flags" => {
            let mut out = Vec::with_capacity(MSG_FLAG_TABLE.len());
            for (name, bit) in MSG_FLAG_TABLE {
                let bit_w = alloc_i64_word(&mut env.ctx.heap, i64::from(*bit));
                out.push(alloc_tuple2_raw(
                    env.ctx,
                    RawWord::atom(env.meta.atoms.intern(name)),
                    bit_w,
                ));
            }
            let list_w = alloc_list_words(env.ctx, &out);
            BifRet::ok(env.ctx.brand_raw(list_w))
        }
        "protocols" => {
            let protos = host_protocols();
            let mut out = Vec::with_capacity(protos.len());
            for (names, num) in protos {
                let mut name_words = Vec::with_capacity(names.len());
                for n in names {
                    name_words.push(RawWord::atom(env.meta.atoms.intern(n)));
                }
                let names_list = alloc_list_words(env.ctx, &name_words);
                let num_w = alloc_i64_word(&mut env.ctx.heap, i64::from(*num));
                out.push(alloc_tuple2_raw(env.ctx, names_list, num_w));
            }
            let list_w = alloc_list_words(env.ctx, &out);
            BifRet::ok(env.ctx.brand_raw(list_w))
        }
        "options" => {
            let mut out = Vec::with_capacity(OPTION_LEVELS.len());
            for (level, plain) in OPTION_LEVELS {
                let mut entries: Vec<(&str, Option<i32>)> = plain
                    .iter()
                    .filter(|opt| opt.hosted)
                    .map(|opt| (opt.name, Some(opt.sys_opt)))
                    .collect();
                if let Some((_, structured)) =
                    STRUCTURED_OPTIONS.iter().find(|(cand, _)| cand == level)
                {
                    entries.extend(structured.iter().map(|opt| (opt.name, opt.sys_opt)));
                }
                if *level == "sctp" {
                    entries.extend(UNIMPLEMENTED_SCTP_OPTIONS.iter().map(|&name| (name, None)));
                }
                entries.sort_unstable_by_key(|&(name, _)| name);
                let mut opt_words = Vec::with_capacity(entries.len());
                for (name, num) in entries {
                    let name_w = RawWord::atom(env.meta.atoms.intern(name));
                    let entry_w = if let Some(num) = num {
                        let num_w = alloc_i64_word(&mut env.ctx.heap, i64::from(num));
                        alloc_tuple2_raw(env.ctx, name_w, num_w)
                    } else {
                        name_w
                    };
                    opt_words.push(entry_w);
                }
                let opts_list = alloc_list_words(env.ctx, &opt_words);
                let level_num = match *level {
                    "socket" => libc::SOL_SOCKET,
                    "ip" => libc::IPPROTO_IP,
                    "ipv6" => libc::IPPROTO_IPV6,
                    "tcp" => libc::IPPROTO_TCP,
                    "udp" => libc::IPPROTO_UDP,
                    "sctp" => crate::net::sctp_sys::IPPROTO_SCTP,
                    _ => 0,
                };
                let lvl_atom = RawWord::atom(env.meta.atoms.intern(level));
                let lvl_num_w = alloc_i64_word(&mut env.ctx.heap, i64::from(level_num));
                let tup = env
                    .ctx
                    .tuple(&[
                        env.ctx.brand_raw(lvl_atom),
                        env.ctx.brand_raw(lvl_num_w),
                        env.ctx.brand_raw(opts_list),
                    ])
                    .raw(BIF_RAW);
                out.push(tup);
            }
            let list_w = alloc_list_words(env.ctx, &out);
            BifRet::ok(env.ctx.brand_raw(list_w))
        }
        _ => BifRet::ok(env.ctx.brand_raw(RawWord::NIL)),
    }
}

/// `prim_socket:nif_sendfile/5` (`(SRef, SendRef, Offset, Count, FileRef)`):
/// start a transfer from a raw file. OTP: `essio_sendfile_start`.
pub fn cbif_prim_socket_nif_sendfile_5<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [sock_v, ref_v, offset_v, count_v, file_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let plan = match SendfilePlan::decode(env, *sock_v, *ref_v, *offset_v, *count_v) {
        Ok(plan) => plan,
        Err(ret) => return ret,
    };
    if !is_reference_word(&env.ctx.heap, file_v.raw(BIF_RAW))
        && read_cold_handle_in_heap(&env.ctx.heap, file_v.raw(BIF_RAW)).is_none()
    {
        return BifRet::err(BifErr::BadArg);
    }
    queued_request_parking(env, CoreRequestKind::Writer, *sock_v, *ref_v, |env| {
        cbif_prim_socket_nif_sendfile_5_now(env, args, plan)
    })
}

/// [`cbif_prim_socket_nif_sendfile_5`] once the caller holds the writer turn.
fn cbif_prim_socket_nif_sendfile_5_now<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
    plan: SendfilePlan,
) -> RequestBody<'call> {
    let [sock_v, _, _, _, file_v] = args else {
        return RequestBody::Finished(BifRet::err(BifErr::BadArity));
    };
    let (id, res) = match resolve_socket_resource(env.ctx, env.meta.atoms, sock_v.raw(BIF_RAW)) {
        Ok(p) => p,
        Err(ret) => return RequestBody::Finished(ret),
    };
    let (closed, busy) = {
        let ctrl = res.control();
        (
            ctrl.closed,
            ctrl.write_state & ESOCK_STATE_CONNECTING != 0 || ctrl.sendfile_source.is_some(),
        )
    };
    if closed {
        return RequestBody::Finished(alloc_error_atom(env.ctx, env.meta.atoms, "closed"));
    }
    if busy {
        return RequestBody::Finished(alloc_error_invalid(env, "state"));
    }
    let Some(file_id) = read_cold_handle_in_heap(&env.ctx.heap, file_v.raw(BIF_RAW)) else {
        res.counters.sendfile_failed();
        return RequestBody::Finished(alloc_error_invalid(env, "efile"));
    };
    let Some(source) = socket_registry_from_env(env).duplicate_sendfile_source(file_id) else {
        res.counters.sendfile_failed();
        return RequestBody::Finished(alloc_error_atom(env.ctx, env.meta.atoms, "einval"));
    };
    {
        let mut ctrl = res.control();
        if ctrl.closed {
            drop(ctrl);
            drop(source);
            return RequestBody::Finished(alloc_error_atom(env.ctx, env.meta.atoms, "closed"));
        }
        if ctrl.write_state & ESOCK_STATE_CONNECTING != 0 || ctrl.sendfile_source.is_some() {
            drop(ctrl);
            drop(source);
            return RequestBody::Finished(alloc_error_invalid(env, "state"));
        }
        ctrl.sendfile_source = Some(source);
    }
    res.counters.sendfile().started();
    send_file_now(env, args, id, &res, plan)
}

/// `prim_socket:nif_sendfile/4` (`(SRef, SendRef, Offset, Count)`): continue
/// after a select. OTP: `essio_sendfile_cont`.
pub fn cbif_prim_socket_nif_sendfile_4<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [sock_v, ref_v, offset_v, count_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let plan = match SendfilePlan::decode(env, *sock_v, *ref_v, *offset_v, *count_v) {
        Ok(plan) => plan,
        Err(ret) => return ret,
    };
    queued_request_parking(env, CoreRequestKind::Writer, *sock_v, *ref_v, |env| {
        cbif_prim_socket_nif_sendfile_4_now(env, args, plan)
    })
}

/// [`cbif_prim_socket_nif_sendfile_4`] once the caller holds the writer turn.
fn cbif_prim_socket_nif_sendfile_4_now<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
    plan: SendfilePlan,
) -> RequestBody<'call> {
    let [sock_v, ..] = args else {
        return RequestBody::Finished(BifRet::err(BifErr::BadArity));
    };
    let (id, res) = match resolve_socket_resource(env.ctx, env.meta.atoms, sock_v.raw(BIF_RAW)) {
        Ok(p) => p,
        Err(ret) => return RequestBody::Finished(ret),
    };
    let (closed, active) = {
        let ctrl = res.control();
        (ctrl.closed, ctrl.sendfile_source.is_some())
    };
    if closed {
        return RequestBody::Finished(alloc_error_atom(env.ctx, env.meta.atoms, "closed"));
    }
    if !active {
        let inv = RawWord::atom(env.meta.atoms.intern("invalid"));
        let state = RawWord::atom(env.meta.atoms.intern("state"));
        return RequestBody::Finished(raise_cold_raw(
            ExcClass::Error,
            alloc_tuple2_raw(env.ctx, inv, state),
        ));
    }
    send_file_now(env, args, id, &res, plan)
}

/// `prim_socket:nif_sendfile/1`: close the duplicated file after an
/// abandoned transfer. OTP: `essio_sendfile_deferred_close`.
pub fn cbif_prim_socket_nif_sendfile_1<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [sock_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let (_id, res) = match resolve_socket_resource(env.ctx, env.meta.atoms, sock_v.raw(BIF_RAW)) {
        Ok(p) => p,
        Err(ret) => return ret,
    };
    let source = res.control().sendfile_source.take();
    match source {
        Some(source) => {
            drop(source);
            BifRet::ok(env.ctx.brand_raw(RawWord::atom(ATOM_OK)))
        }
        None => alloc_error_invalid(env, "state"),
    }
}

/// The arguments of a `nif_sendfile/4,5` call.
#[derive(Clone, Copy)]
struct SendfilePlan {
    select_ref: u64,
    offset: i64,
    /// 0 sends to the end of the file.
    count: usize,
}

impl SendfilePlan {
    /// Decodes the arguments as `nif_sendfile` does, before the call sees the
    /// state of the socket or of its writers. `Err` is the call's result.
    fn decode<'call>(
        env: &mut CoreBifEnv<'_, 'call, '_>,
        sock_v: BifVal<'call>,
        ref_v: BifVal<'call>,
        offset_v: BifVal<'call>,
        count_v: BifVal<'call>,
    ) -> Result<Self, BifRet<'call>> {
        let badarg = || BifRet::err(BifErr::BadArg);
        let id = extract_socket_handle(env.ctx, env.meta.atoms, sock_v.raw(BIF_RAW))
            .map_err(BifRet::err)?;
        let registry = socket_registry_from_env(env);
        if registry.get_socket(id).is_none() && registry.get_closed_info(id).is_none() {
            return Err(badarg());
        }
        let heap = &env.ctx.heap;
        // Without a handle the call could not wait for the socket.
        let select_ref = parse_select_ref_id(heap, ref_v.raw(BIF_RAW)).ok_or_else(badarg)?;
        let offset = read_int_i64(heap, offset_v.raw(BIF_RAW));
        let count =
            to_u64_in_heap(heap, count_v.raw(BIF_RAW)).and_then(|n| usize::try_from(n).ok());
        match (offset, count) {
            (Some(offset), Some(count)) => Ok(Self {
                select_ref,
                offset,
                count,
            }),
            _ if [offset_v, count_v]
                .iter()
                .any(|v| !is_integer_word(heap, v.raw(BIF_RAW))) =>
            {
                Err(badarg())
            }
            (None, _) => Err(integer_range_error(env, offset_v)),
            (_, None) => Err(integer_range_error(env, count_v)),
        }
    }
}

/// `{error, {invalid, What}}`.
fn alloc_error_invalid<'call>(env: &mut CoreBifEnv<'_, 'call, '_>, what: &str) -> BifRet<'call> {
    let inv = RawWord::atom(env.meta.atoms.intern("invalid"));
    let what = RawWord::atom(env.meta.atoms.intern(what));
    let detail = alloc_tuple2_raw(env.ctx, inv, what);
    let err = RawWord::atom(env.meta.atoms.intern("error"));
    let tup = alloc_tuple2_raw(env.ctx, err, detail);
    BifRet::ok(env.ctx.brand_raw(tup))
}

/// The transfer calls of one `nif_sendfile` call and how it ended:
/// `Ok` when the transfer completed, `WouldBlock` when the socket filled, or
/// the failing call's error.
struct SendfileRun {
    /// The bytes each transfer call moved, in order.
    calls: Vec<usize>,
    end: io::Result<()>,
}

impl SendfileRun {
    fn sent(&self) -> usize {
        self.calls.iter().sum()
    }
}

/// Transfers until `remaining` bytes (or end of file when `remaining` is 0)
/// in `sendfile(2)` calls of at most 0.5 GB, stopping when the socket would
/// block or a call fails.
fn sendfile_loop(
    mut offset: u64,
    mut remaining: usize,
    mut chunk: impl FnMut(&mut u64, usize) -> io::Result<usize>,
) -> SendfileRun {
    const CHUNK: usize = 0x2000_0000;
    let whole_file = remaining == 0;
    let mut calls = Vec::new();
    let end = loop {
        let want = if whole_file {
            CHUNK
        } else {
            remaining.min(CHUNK)
        };
        let result = chunk(&mut offset, want);
        calls.push(*result.as_ref().unwrap_or(&0));
        match result {
            Ok(0) => break Ok(()),
            Ok(n) => {
                if !whole_file {
                    remaining -= n;
                    if remaining == 0 {
                        break Ok(());
                    }
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => break Err(e),
        }
    };
    SendfileRun { calls, end }
}

/// How an immutable transfer stopped.
enum ImmutableSendEnd {
    Done,
    /// The socket is full.
    Blocked,
    Failed(io::Error),
    Closed,
}

/// A sendfile from immutable archive bytes, sent in quanta with the caller's
/// turns between them. It keeps the writer turn and the selected source
/// throughout, and its [`SendfileHold`] lets go of both if the caller exits.
struct ImmutableSendfileYield {
    hold: SendfileHold,
    /// A duplicate of a caller's descriptor (`dup => false`), whose number the
    /// caller may close and reuse between quanta. A socket with a descriptor
    /// of its own sends on that, so that a close takes effect at once.
    pinned: Option<std::os::fd::OwnedFd>,
    select_ref: u64,
    bytes: Arc<[u8]>,
    /// What is left to send.
    range: std::ops::Range<usize>,
    sent: usize,
}

impl ImmutableSendfileYield {
    const QUANTUM: usize = 64 * 1024;
    const ATTEMPTS: usize = 4;
    const QUANTUM_REDUCTIONS: u32 = 1_000;

    /// Sends `remaining` bytes from `offset`, or all from there if it is 0.
    fn new(
        hold: SendfileHold,
        pinned: Option<std::os::fd::OwnedFd>,
        select_ref: u64,
        bytes: Arc<[u8]>,
        offset: u64,
        remaining: usize,
    ) -> Self {
        let start = usize::try_from(offset).map_or(bytes.len(), |at| at.min(bytes.len()));
        let end = match remaining {
            0 => bytes.len(),
            n => start.saturating_add(n).min(bytes.len()),
        };
        Self {
            hold,
            pinned,
            select_ref,
            bytes,
            range: start..end,
            sent: 0,
        }
    }

    /// Sends up to a quantum without blocking. `None` means that there is more
    /// to send and the socket may take it.
    fn send_quantum(&mut self) -> Option<ImmutableSendEnd> {
        // The finish reports a closed socket as that.
        let gone = || ImmutableSendEnd::Failed(io::Error::from_raw_os_error(libc::EBADF));
        if !self.hold.socket.descriptor_is_current() {
            return Some(gone());
        }
        // Held while sending, so that nothing is sent once a close is done.
        let guard = self
            .hold
            .socket
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(sock) = guard.as_ref() else {
            return Some(ImmutableSendEnd::Closed);
        };
        let output = match (sock, &self.pinned) {
            (CoreSocketBacking::Owned(sock), _) => socket2::SockRef::from(sock),
            (CoreSocketBacking::Unowned(..), Some(pinned)) => socket2::SockRef::from(pinned),
            (CoreSocketBacking::Unowned(..), None) => return Some(gone()),
        };
        let counters = self.hold.socket.counters.sendfile();
        let quantum_end = self.range.end.min(self.range.start + Self::QUANTUM);
        for _ in 0..Self::ATTEMPTS {
            if self.range.is_empty() {
                return Some(ImmutableSendEnd::Done);
            }
            if self.range.start == quantum_end {
                return None;
            }
            // A close marks the socket before it waits for `inner`.
            if self.hold.socket.is_closed() {
                return Some(ImmutableSendEnd::Closed);
            }
            let chunk = &self.bytes[self.range.start..quantum_end];
            let flags = libc::MSG_NOSIGNAL | libc::MSG_DONTWAIT;
            let result = output.send_with_flags(chunk, flags);
            let n = *result.as_ref().unwrap_or(&0);
            self.range.start += n;
            self.sent += n;
            counters.called(n, self.sent);
            match result {
                Ok(0) => return Some(ImmutableSendEnd::Done),
                Ok(_) => {}
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    return Some(ImmutableSendEnd::Blocked);
                }
                Err(e) => return Some(ImmutableSendEnd::Failed(e)),
            }
        }
        self.range.is_empty().then_some(ImmutableSendEnd::Done)
    }

    /// Ends the call: `{ok, Sent}`, `{select, Sent}` or `{error, Reason}`.
    fn finish(
        &mut self,
        ctx: &mut BifCtx<'_>,
        atoms: &AtomTable,
        end: ImmutableSendEnd,
    ) -> RawWord {
        let socket = Arc::clone(&self.hold.socket);
        let tag = match socket.finish_immutable_sendfile_step(&mut self.hold, self.select_ref, end)
        {
            Ok(tag) => RawWord::atom(atoms.intern(tag)),
            Err(reason) => return alloc_error_word(ctx, atoms, reason),
        };
        let sent = alloc_u64_word(&mut ctx.heap, self.sent as u64);
        alloc_tuple2_raw(ctx, tag, sent)
    }
}

impl CoreYieldingBif for ImmutableSendfileYield {
    fn step(
        &mut self,
        ctx: &mut BifCtx<'_>,
        atoms: &AtomTable,
        _resources: &mut ColdResourceTable,
        _roots: &mut ProcWordVec,
        _reductions_budget: u32,
    ) -> CoreYieldStep {
        let reductions = Self::QUANTUM_REDUCTIONS;
        match self.send_quantum() {
            None => CoreYieldStep::Yielded { reductions },
            Some(end) => CoreYieldStep::Complete {
                result: self.finish(ctx, atoms, end),
                reductions,
            },
        }
    }
}

/// The writer turn and selected source of a sendfile that runs on the dirty
/// I/O pool or across its caller's turns. Its finisher lets go of it; dropped
/// without one (the caller exited, or the pool refused the job) it clears the
/// source and passes the turn on once the transfer has stopped.
struct SendfileHold {
    registry: Arc<CoreSocketRegistry>,
    socket: Arc<CoreSocketResource>,
    id: ColdHandleId,
    pid: RawWord,
    /// Cleared once the finisher has the transfer's result.
    abandoned: bool,
}

impl SendfileHold {
    fn new(
        registry: Arc<CoreSocketRegistry>,
        socket: &Arc<CoreSocketResource>,
        id: ColdHandleId,
        pid: RawWord,
    ) -> Self {
        socket.control().requests.hold(CoreRequestKind::Writer, pid);
        Self {
            registry,
            socket: Arc::clone(socket),
            id,
            pid,
            abandoned: true,
        }
    }

    /// Hands the source and turn back to the finisher.
    fn finished(mut self) {
        self.abandoned = false;
    }

    /// Tells the reactor, or the next writer itself, that the turn passed on
    /// ([`CoreSocketResource::update_requests`]).
    fn announce_next_writer(&self, activated: bool, invalid_waiter: Option<CorePendingSelect>) {
        if activated {
            self.registry.wake_reactor();
        }
        if let Some(w) = invalid_waiter {
            self.registry
                .emit_notifications(&[CoreSocketNotification::Select {
                    target_pid: w.caller_pid,
                    sock: self.id,
                    select_ref: w.select_ref,
                }]);
        }
    }
}

impl Drop for SendfileHold {
    fn drop(&mut self) {
        if !self.abandoned {
            return;
        }
        let mut ctrl = self.socket.control();
        let source = ctrl.sendfile_source.take();
        let ((), activated, invalid_waiter) = self.socket.update_requests_locked(
            &mut ctrl,
            |requests| requests.release_held(CoreRequestKind::Writer, self.pid),
            |()| vec![self.pid],
        );
        drop(ctrl);
        drop(source);
        self.announce_next_writer(activated, invalid_waiter);
    }
}

impl CoreSocketResource {
    /// Ends the sendfile `select_ref` of `hold`: a full socket arms its select
    /// and keeps the source and the writer turn, anything else gives both up.
    /// All of it happens under the socket's lock, so a close or cancel comes
    /// either before or after it. Returns the tag of the caller's reply, `ok`
    /// or `select`, or the reason it failed.
    fn finish_immutable_sendfile_step(
        &self,
        hold: &mut SendfileHold,
        select_ref: u64,
        end: ImmutableSendEnd,
    ) -> Result<&'static str, &'static str> {
        hold.abandoned = false;
        let mut ctrl = self.control();
        let failure = match end {
            _ if ctrl.closed => Some("closed"),
            ImmutableSendEnd::Closed => Some("closed"),
            ImmutableSendEnd::Done => None,
            ImmutableSendEnd::Failed(e) => Some(io_reason(&e)),
            ImmutableSendEnd::Blocked => {
                let waiter = CorePendingSelect {
                    caller_pid: hold.pid,
                    interest: CoreIoInterest::Write,
                    select_ref,
                };
                if self.push_select_locked(&mut ctrl, waiter, Some(CoreIoOp::SendFile)) {
                    ctrl.requests.mark_armed(select_ref);
                    drop(ctrl);
                    self.counters.waited(CoreIoOp::SendFile);
                    hold.registry.wake_reactor();
                    return Ok("select");
                }
                Some("ebadf")
            }
        };
        let source = ctrl.sendfile_source.take();
        // As for any writer, an `einval` leaves the waiting ones queued.
        let abort = failure.filter(|&reason| reason != "einval");
        let (aborted, activated, invalid_waiter) = self.update_requests_locked(
            &mut ctrl,
            |requests| {
                let kind = CoreRequestKind::Writer;
                requests.finish(kind, hold.pid, Some(select_ref), abort.is_some())
            },
            |aborted| {
                let aborted = aborted.iter().map(|w| w.caller_pid);
                std::iter::once(hold.pid).chain(aborted).collect()
            },
        );
        drop(ctrl);
        drop(source);
        hold.announce_next_writer(activated, invalid_waiter);
        if let Some(reason) = abort {
            let notes: Vec<CoreSocketNotification> = aborted
                .into_iter()
                .map(|w| CoreSocketNotification::Abort {
                    target_pid: w.caller_pid,
                    sock: hold.id,
                    select_ref: w.select_ref,
                    reason,
                })
                .collect();
            hold.registry.emit_notifications(&notes);
        }
        match failure {
            None => {
                // As in OTP's `essio_sendfile_ok` ([`sendfile_reply`]).
                self.counters.write_pkg_partial.store(0, Ordering::Relaxed);
                Ok("ok")
            }
            Some(reason) => {
                if reason != "closed" {
                    self.counters.sendfile_failed();
                }
                Err(reason)
            }
        }
    }
}

/// [`CoreSocketResource::duplicate_output`] for a sendfile. `Err` is the reply
/// of one that ends here.
fn sendfile_output<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    res: &CoreSocketResource,
) -> Result<std::os::fd::OwnedFd, BifRet<'call>> {
    let Some(out) = res.duplicate_output() else {
        return Err(alloc_error_atom(env.ctx, env.meta.atoms, "closed"));
    };
    out.map_err(|e| {
        let source = res.control().sendfile_source.take();
        drop(source);
        res.counters.sendfile_failed();
        alloc_io_error(env.ctx, env.meta.atoms, &e)
    })
}

/// Transfers from the selected source. A transfer from an OS descriptor can
/// wait on the file's filesystem, so it runs on the dirty I/O pool over
/// duplicates of the socket and file descriptors, holding the caller's
/// writer turn until it stops. If duplicating either descriptor fails (e.g.
/// `EMFILE`), the I/O error is returned immediately rather than running
/// blocking `sendfile(2)` synchronously on a scheduler thread. Immutable bytes
/// are sent on the scheduler, yielding between quanta.
fn send_file_now<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
    id: ColdHandleId,
    res: &Arc<CoreSocketResource>,
    plan: SendfilePlan,
) -> RequestBody<'call> {
    let SendfilePlan {
        select_ref,
        offset,
        count: remaining,
    } = plan;
    let Ok(offset) = u64::try_from(offset) else {
        // `sendfile(2)` rejects a negative offset.
        let run = SendfileRun {
            calls: vec![0],
            end: Err(io::Error::from_raw_os_error(libc::EINVAL)),
        };
        return RequestBody::Finished(sendfile_reply(env, res, args[1], run));
    };
    enum PreparedSource {
        OsFd(std::os::fd::OwnedFd),
        ImmutableBytes(Arc<[u8]>),
    }
    let prepared = {
        let ctrl = res.control();
        if ctrl.closed {
            return RequestBody::Finished(alloc_error_atom(env.ctx, env.meta.atoms, "closed"));
        }
        let Some(input) = ctrl.sendfile_source.as_ref() else {
            return RequestBody::Finished(alloc_error_atom(env.ctx, env.meta.atoms, "closed"));
        };
        match input {
            dreamvm_resources::SendfileSource::OsFd(fd) => match fd.try_clone() {
                Ok(cloned) => Ok(PreparedSource::OsFd(cloned)),
                Err(e) => Err(e),
            },
            dreamvm_resources::SendfileSource::ImmutableBytes(bytes) => {
                Ok(PreparedSource::ImmutableBytes(Arc::clone(bytes)))
            }
        }
    };
    let prepared = match prepared {
        Ok(p) => p,
        Err(e) => {
            let taken = res.control().sendfile_source.take();
            drop(taken);
            res.counters.sendfile_failed();
            return RequestBody::Finished(alloc_io_error(env.ctx, env.meta.atoms, &e));
        }
    };
    match prepared {
        PreparedSource::OsFd(input) => {
            let out = match sendfile_output(env, res) {
                Ok(out) => out,
                Err(ret) => return RequestBody::Finished(ret),
            };
            let hold = SendfileHold::new(socket_registry_from_env(env), res, id, env.meta.self_pid);
            RequestBody::Parked(run_dirty_job(
                env,
                args,
                TypedDirtySchedule::Io,
                move || {
                    let run = sendfile_loop(offset, remaining, |offset, count| {
                        sendfile_chunk(out.as_fd(), input.as_fd(), offset, count)
                    });
                    (run, hold)
                },
                finish_sendfile_job,
            ))
        }
        PreparedSource::ImmutableBytes(bytes) => {
            let pinned = match res.from_fd {
                Some(from) if !from.duplicated => match sendfile_output(env, res) {
                    Ok(out) => Some(out),
                    Err(ret) => return RequestBody::Finished(ret),
                },
                _ => None,
            };
            let hold = SendfileHold::new(socket_registry_from_env(env), res, id, env.meta.self_pid);
            let mut send =
                ImmutableSendfileYield::new(hold, pinned, select_ref, bytes, offset, remaining);
            // The transfer ends the writer turn itself, now or in a later slice.
            RequestBody::Parked(match send.send_quantum() {
                Some(end) => {
                    let reply = send.finish(env.ctx, env.meta.atoms, end);
                    BifRet::ok(env.ctx.brand_raw(reply))
                }
                None => yield_core_bif(Box::new(send), ProcWordVec::new_in(OriginAlloc::new())),
            })
        }
    }
}

/// Finishes a dirty sendfile on the caller's scheduler: replies as an inline
/// transfer would and ends the caller's writer turn.
fn finish_sendfile_job<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
    (run, hold): (SendfileRun, SendfileHold),
) -> BifRet<'call> {
    hold.finished();
    let (sock_v, ref_v) = (args[0], args[1]);
    let res = extract_socket_handle(env.ctx, env.meta.atoms, sock_v.raw(BIF_RAW))
        .ok()
        .and_then(|id| socket_registry_from_env(env).get_socket(id));
    let ret = match res {
        Some(res) => sendfile_reply(env, &res, ref_v, run),
        None => alloc_error_atom(env.ctx, env.meta.atoms, "closed"),
    };
    finish_parked_request(env, CoreRequestKind::Writer, sock_v, ref_v, ret)
}

/// Counts a transfer's calls in the sendfile counters, as each `sendfile(2)`
/// counts in OTP's `essio_sendfile`, and replies: `{select, Sent}` when the
/// socket would block, or, closing the selected source, `{ok, Sent}` or the
/// error.
fn sendfile_reply<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    res: &CoreSocketResource,
    ref_v: BifVal<'call>,
    run: SendfileRun,
) -> BifRet<'call> {
    let counters = res.counters.sendfile();
    let mut so_far = 0usize;
    for &n in &run.calls {
        so_far += n;
        counters.called(n, so_far);
    }
    let sent = run.sent();
    match run.end {
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
            let select_ref = parse_select_ref_id(&env.ctx.heap, ref_v.raw(BIF_RAW));
            let ret = handle_socket_would_block(
                env,
                res,
                CoreIoOp::SendFile,
                CoreIoInterest::Write,
                select_ref,
            );
            if !ret
                .into_result()
                .is_ok_and(|v| atom_eq(env.meta.atoms, v.raw(BIF_RAW), "select"))
            {
                return ret;
            }
            let sel = RawWord::atom(env.meta.atoms.intern("select"));
            let sent_w = alloc_u64_word(&mut env.ctx.heap, sent as u64);
            let tup = alloc_tuple2_raw(env.ctx, sel, sent_w);
            BifRet::ok(env.ctx.brand_raw(tup))
        }
        result => {
            let taken = res.control().sendfile_source.take();
            drop(taken);
            match result {
                Ok(()) => {
                    // A finished sendfile drops what a cancelled send left of
                    // its packet, as OTP's `essio_sendfile_ok` does.
                    res.counters.write_pkg_partial.store(0, Ordering::Relaxed);
                    let sent_w = alloc_u64_word(&mut env.ctx.heap, sent as u64);
                    alloc_ok_tuple(env.ctx, sent_w)
                }
                Err(e) => {
                    res.counters.sendfile_failed();
                    alloc_io_error(env.ctx, env.meta.atoms, &e)
                }
            }
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn sendfile_chunk(
    output: std::os::fd::BorrowedFd<'_>,
    input: std::os::fd::BorrowedFd<'_>,
    offset: &mut u64,
    count: usize,
) -> io::Result<usize> {
    rustix::fs::sendfile(output, input, Some(offset), count).map_err(io::Error::from)
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
fn sendfile_chunk(
    _output: std::os::fd::BorrowedFd<'_>,
    _input: std::os::fd::BorrowedFd<'_>,
    _offset: &mut u64,
    _count: usize,
) -> io::Result<usize> {
    Err(io::Error::from(io::ErrorKind::Unsupported))
}

/// `prim_socket:nif_peeloff/2`: branching an association off into its own
/// socket is not hosted, so after validating arity and handle it answers
/// `{error, enotsup}`.
pub fn cbif_prim_socket_nif_peeloff_2<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [sock_v, assoc_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    if let Err(ret) = resolve_socket_resource(env.ctx, env.meta.atoms, sock_v.raw(BIF_RAW)) {
        return ret;
    }
    if read_int_i64(&env.ctx.heap, assoc_v.raw(BIF_RAW)).is_none() {
        return BifRet::err(BifErr::BadArg);
    }
    alloc_error_atom(env.ctx, env.meta.atoms, "enotsup")
}

/// The Windows-only `prim_net` NIFs (`nif_get_adapters_addresses/1`,
/// `nif_get_if_entry/1`, `nif_get_interface_info/1`, and
/// `nif_get_ip_address_table/1`) raise `notsup`, as in OTP built for any
/// other system.
pub fn cbif_prim_net_windows_only<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    _args: &[BifVal<'call>],
) -> BifRet<'call> {
    raise_cold_raw(
        ExcClass::Error,
        RawWord::atom(env.meta.atoms.intern("notsup")),
    )
}

// ---------------------------------------------------------------------------
// prim_net BIFs
// ---------------------------------------------------------------------------

/// `prim_net:nif_info/0`
pub fn cbif_prim_net_nif_info_0<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    if !args.is_empty() {
        return BifRet::err(BifErr::BadArity);
    }
    let debug = socket_registry_from_env(env)
        .net_debug
        .load(Ordering::Acquire);
    let pairs = [
        (
            RawWord::atom(env.meta.atoms.intern("debug")),
            RawWord::atom(flag_atom(debug)),
        ),
        (
            RawWord::atom(env.meta.atoms.intern("netns")),
            RawWord::atom(flag_atom(cfg!(target_os = "linux"))),
        ),
    ];
    let map_w = alloc_map_from_raw_pairs(env.ctx, &pairs);
    BifRet::ok(env.ctx.brand_raw(map_w))
}

/// `prim_net:nif_gethostname/0`
pub fn cbif_prim_net_gethostname_0<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    if !args.is_empty() {
        return BifRet::err(BifErr::BadArity);
    }
    match hostname_bytes() {
        Ok((buf, len)) => {
            let s = buf.get(..len).unwrap_or(&[]);
            match alloc_charlist(env.ctx, s) {
                Ok(cl) => alloc_ok_tuple(env.ctx, cl),
                Err(e) => BifRet::err(e),
            }
        }
        Err(reason) => alloc_error_atom(env.ctx, env.meta.atoms, reason),
    }
}

/// `prim_net:nif_getservbyname/2`: OTP's `enet_getservbyname`, where a name or
/// protocol that is not a string of under 256 characters is `einval`.
/// Runs off the scheduler on the dirty I/O pool because NSS lookups may hit
/// files or network services.
///
/// OTP 29.1.2 stores the port in a signed `short`, so it reports ports above
/// 32767 as negative numbers. DREAM reports the port the service has.
pub fn cbif_prim_net_getservbyname_2<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [name_v, proto_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let (Some(name_b), Some(proto_b)) = (
        latin1_c_string(env.ctx, name_v.raw(BIF_RAW), 256),
        latin1_c_string(env.ctx, proto_v.raw(BIF_RAW), 256),
    ) else {
        return alloc_error_atom(env.ctx, env.meta.atoms, "einval");
    };
    run_dirty_job(
        env,
        args,
        TypedDirtySchedule::Io,
        move || inet_drv_getservbyname(&name_b, &proto_b),
        reply_getservbyname,
    )
}

fn reply_getservbyname<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    _args: &[BifVal<'call>],
    found: Option<u16>,
) -> BifRet<'call> {
    match found {
        Some(port) => alloc_ok_tuple(env.ctx, RawWord::small(i64::from(port))),
        None => alloc_error_atom(env.ctx, env.meta.atoms, "einval"),
    }
}

/// `prim_net:nif_getservbyport/2`: OTP's `enet_getservbyport`.
/// Runs off the scheduler on the dirty I/O pool because NSS lookups may block.
pub fn cbif_prim_net_getservbyport_2<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [port_v, proto_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    // A port that is not an unsigned int, or a protocol that is not a string
    // of under 256 characters, is `einval`; `htons` keeps the port's low 16
    // bits.
    let Some(port) =
        read_int_i64(&env.ctx.heap, port_v.raw(BIF_RAW)).and_then(|v| u32::try_from(v).ok())
    else {
        return alloc_error_atom(env.ctx, env.meta.atoms, "einval");
    };
    let Some(proto_b) = latin1_c_string(env.ctx, proto_v.raw(BIF_RAW), 256) else {
        return alloc_error_atom(env.ctx, env.meta.atoms, "einval");
    };
    let port16 = port as u16;
    run_dirty_job(
        env,
        args,
        TypedDirtySchedule::Io,
        move || inet_drv_getservbyport(port16, &proto_b),
        reply_getservbyport,
    )
}

fn reply_getservbyport<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    _args: &[BifVal<'call>],
    found: Option<Vec<u8>>,
) -> BifRet<'call> {
    match found {
        Some(bytes) => match alloc_charlist(env.ctx, &bytes) {
            Ok(w) => alloc_ok_tuple(env.ctx, w),
            Err(e) => BifRet::err(e),
        },
        None => alloc_error_atom(env.ctx, env.meta.atoms, "einval"),
    }
}

/// `prim_net:if_name2index/1` & `nif_if_name2index/1`
pub fn cbif_prim_net_if_name2index_1<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [name_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    // OTP `nif_if_name2index`: a string that fits `char ifn[IF_NAMESIZE+1]`.
    let Some(bytes) = latin1_c_string(env.ctx, name_v.raw(BIF_RAW), libc::IF_NAMESIZE + 1) else {
        return alloc_error_atom(env.ctx, env.meta.atoms, "einval");
    };
    let Ok(cs) = CString::new(bytes) else {
        return alloc_error_atom(env.ctx, env.meta.atoms, "einval");
    };
    match host_if_name2index(&cs) {
        Ok(idx) => alloc_ok_tuple(env.ctx, RawWord::small(i64::from(idx))),
        Err(reason) => alloc_error_atom(env.ctx, env.meta.atoms, reason),
    }
}

/// `prim_net:if_index2name/1` & `nif_if_index2name/1`
pub fn cbif_prim_net_if_index2name_1<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [idx_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let Some(idx) =
        read_int_i64(&env.ctx.heap, idx_v.raw(BIF_RAW)).and_then(|v| u32::try_from(v).ok())
    else {
        return BifRet::err(BifErr::BadArg);
    };
    match host_if_index2name(idx) {
        Ok((buf, len)) => match alloc_charlist(env.ctx, buf.get(..len).unwrap_or(&[])) {
            Ok(w) => alloc_ok_tuple(env.ctx, w),
            Err(e) => BifRet::err(e),
        },
        Err(reason) => alloc_error_atom(env.ctx, env.meta.atoms, reason),
    }
}

/// `prim_net:if_names/0` & `nif_if_names/0`
pub fn cbif_prim_net_if_names_0<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    if !args.is_empty() {
        return BifRet::err(BifErr::BadArity);
    }
    if_names_reply(env, selected_if_names_host())
}

/// The `{ok, [{Index, Name}]}` or `{error, Reason}` answer for one
/// `if_nameindex(3)` result. A table the provider could not read is a
/// resource limit; one whose entries are malformed is a data error and
/// answers `{error, eio}` instead.
fn if_names_reply<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    host: SelectedIfNamesHost,
) -> BifRet<'call> {
    match host {
        SelectedIfNamesHost::Names(entries) => {
            let mut items = Vec::with_capacity(entries.len());
            for (idx, name) in entries {
                let iw = RawWord::small(i64::from(idx));
                let nw = match alloc_charlist(env.ctx, &name) {
                    Ok(w) => w,
                    Err(e) => return BifRet::err(e),
                };
                items.push(alloc_tuple2_raw(env.ctx, iw, nw));
            }
            let list_w = alloc_list_words(env.ctx, &items);
            alloc_ok_tuple(env.ctx, list_w)
        }
        SelectedIfNamesHost::Error(reason) => alloc_error_atom(env.ctx, env.meta.atoms, reason),
        SelectedIfNamesHost::SystemLimit => BifRet::err(BifErr::SystemLimit),
        SelectedIfNamesHost::Corrupt => alloc_error_atom(env.ctx, env.meta.atoms, "eio"),
    }
}

fn encode_ifaddr_flags(ctx: &mut BifCtx<'_>, atoms: &AtomTable, bits: libc::c_uint) -> RawWord {
    let flags = [
        (libc::IFF_UP, "up"),
        (libc::IFF_BROADCAST, "broadcast"),
        (libc::IFF_DEBUG, "debug"),
        (libc::IFF_LOOPBACK, "loopback"),
        (libc::IFF_POINTOPOINT, "pointopoint"),
        (libc::IFF_NOTRAILERS, "notrailers"),
        (libc::IFF_RUNNING, "running"),
        (libc::IFF_NOARP, "noarp"),
        (libc::IFF_PROMISC, "promisc"),
        #[cfg(target_os = "linux")]
        (libc::IFF_MASTER, "master"),
        #[cfg(target_os = "linux")]
        (libc::IFF_SLAVE, "slave"),
        (libc::IFF_MULTICAST, "multicast"),
        #[cfg(target_os = "linux")]
        (libc::IFF_PORTSEL, "portsel"),
        #[cfg(target_os = "linux")]
        (libc::IFF_AUTOMEDIA, "automedia"),
        #[cfg(target_os = "linux")]
        (libc::IFF_DYNAMIC, "dynamic"),
    ];
    let mut words = Vec::new();
    for (mask, name) in flags {
        if (bits as i32 & mask) != 0 {
            words.push(RawWord::atom(atoms.intern(name)));
        }
    }
    alloc_list_words(ctx, &words)
}

fn encode_selected_ifaddr(
    ctx: &mut BifCtx<'_>,
    atoms: &AtomTable,
    addr: SelectedIfaddr,
) -> RawWord {
    match addr {
        SelectedIfaddr::Inet(sa) => encode_sockaddr_owned(ctx, atoms, &sa),
        #[cfg(target_vendor = "apple")]
        SelectedIfaddr::Link {
            index,
            kind,
            nlen,
            alen,
            slen,
            data,
        } => {
            let atom = |name| RawWord::atom(atoms.intern(name));
            let kind = crate::net::net_nif::selected_link_type_name(kind)
                .map_or_else(|| RawWord::small(i64::from(kind)), atom);
            let data = alloc_binary_raw(&mut ctx.heap, &data);
            let pairs = [
                ("family", atom("link")),
                ("index", RawWord::small(i64::from(index))),
                ("type", kind),
                ("nlen", RawWord::small(i64::from(nlen))),
                ("alen", RawWord::small(i64::from(alen))),
                ("slen", RawWord::small(i64::from(slen))),
                ("data", data),
            ];
            alloc_map_from_raw_pairs(ctx, &pairs.map(|(key, value)| (atom(key), value)))
        }
        SelectedIfaddr::Packet {
            protocol,
            ifindex,
            hatype,
            pkttype,
            addr: bytes,
        } => {
            let addr_w = alloc_binary_raw(&mut ctx.heap, &bytes);
            let hatype_w = match selected_hatype_name(hatype) {
                Some(n) => RawWord::atom(atoms.intern(n)),
                None => RawWord::small(i64::from(hatype)),
            };
            let pkttype_w = match selected_pkttype_name(pkttype) {
                Some(n) => RawWord::atom(atoms.intern(n)),
                None => RawWord::small(i64::from(pkttype)),
            };
            let pairs = [
                (RawWord::atom(atoms.intern("addr")), addr_w),
                (
                    RawWord::atom(atoms.intern("family")),
                    RawWord::atom(atoms.intern("packet")),
                ),
                (RawWord::atom(atoms.intern("hatype")), hatype_w),
                (
                    RawWord::atom(atoms.intern("ifindex")),
                    RawWord::small(i64::from(ifindex)),
                ),
                (RawWord::atom(atoms.intern("pkttype")), pkttype_w),
                (
                    RawWord::atom(atoms.intern("protocol")),
                    RawWord::small(i64::from(protocol)),
                ),
            ];
            alloc_map_from_raw_pairs(ctx, &pairs)
        }
    }
}

/// A flat Latin-1 charlist, as `enif_get_string` reads one; `None` for any
/// other term or a list exceeding `MAX_INET_LIST_ELEMS`.
#[cfg(target_os = "linux")]
fn read_latin1_charlist(ctx: &BifCtx<'_>, mut w: RawWord) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    while w.0 != NIL_RAW {
        if out.len() >= MAX_INET_LIST_ELEMS {
            return None;
        }
        let (head, tail) = ctx.as_cons(ctx.brand_raw(w))?;
        out.push(u8::try_from(head.raw(BIF_RAW).as_small()?).ok()?);
        w = tail.raw(BIF_RAW);
    }
    Some(out)
}

/// `prim_net:getifaddrs/1` & `nif_getifaddrs/1`
///
/// The options map's `netns` key, when present, names a network namespace
/// file as a string. On Linux, the interfaces are listed inside that namespace.
/// Always runs on the dirty I/O pool (matching OTP's `ERL_NIF_DIRTY_JOB_IO_BOUND`)
/// because netlink `getifaddrs(3)` and namespace opening can block.
pub fn cbif_prim_net_getifaddrs_1<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [opts_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    if !is_map_word(env, opts_v.raw(BIF_RAW)) {
        return BifRet::err(BifErr::BadArg);
    }
    let netns = map_lookup(&env.ctx.heap, env.meta.atoms, opts_v.raw(BIF_RAW), "netns");
    #[cfg(target_os = "linux")]
    let netns = match netns {
        Some(w) => match read_latin1_charlist(env.ctx, w) {
            Some(path) => Some(path),
            None => return BifRet::err(BifErr::BadArg),
        },
        None => None,
    };
    if netns.is_some() && !socket_registry_from_env(env).is_net_unrestricted() {
        return alloc_error_atom(env.ctx, env.meta.atoms, "eacces");
    }
    #[cfg(target_os = "linux")]
    let getifaddrs = move || match netns {
        None => selected_getifaddrs_host(),
        Some(path) => crate::net::in_network_namespace(&path, || Ok(selected_getifaddrs_host()))
            .unwrap_or_else(SelectedIfaddrsHost::Error),
    };
    #[cfg(not(target_os = "linux"))]
    let getifaddrs = selected_getifaddrs_host;
    run_dirty_job(
        env,
        args,
        TypedDirtySchedule::Io,
        getifaddrs,
        reply_getifaddrs,
    )
}

/// `{ok, [Interface]}` or `{error, Reason}` for `getifaddrs`.
fn reply_getifaddrs<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    _args: &[BifVal<'call>],
    host: SelectedIfaddrsHost,
) -> BifRet<'call> {
    match host {
        SelectedIfaddrsHost::Entries(entries) => {
            let mut items = Vec::with_capacity(entries.len());
            for entry in entries {
                let name_w = match alloc_charlist(env.ctx, &entry.name) {
                    Ok(w) => w,
                    Err(e) => return BifRet::err(e),
                };
                let flags_w = encode_ifaddr_flags(env.ctx, env.meta.atoms, entry.flags);
                let mut pairs = Vec::with_capacity(5);
                pairs.push((RawWord::atom(env.meta.atoms.intern("flags")), flags_w));
                pairs.push((RawWord::atom(env.meta.atoms.intern("name")), name_w));
                if let Some(a) = entry.addr {
                    let aw = encode_selected_ifaddr(env.ctx, env.meta.atoms, a);
                    pairs.push((RawWord::atom(env.meta.atoms.intern("addr")), aw));
                }
                if let Some(nm) = entry.netmask {
                    let nw = encode_selected_ifaddr(env.ctx, env.meta.atoms, nm);
                    pairs.push((RawWord::atom(env.meta.atoms.intern("netmask")), nw));
                }
                if let Some((tag, pa)) = entry.peer {
                    let pw = encode_selected_ifaddr(env.ctx, env.meta.atoms, pa);
                    pairs.push((RawWord::atom(env.meta.atoms.intern(tag)), pw));
                }
                items.push(alloc_map_from_raw_pairs(env.ctx, &pairs));
            }
            let list_w = alloc_list_words(env.ctx, &items);
            alloc_ok_tuple(env.ctx, list_w)
        }
        SelectedIfaddrsHost::Error(error) => alloc_io_error(env.ctx, env.meta.atoms, &error),
        SelectedIfaddrsHost::SystemLimit => BifRet::err(BifErr::SystemLimit),
    }
}

// ---------------------------------------------------------------------------
// Static CoreBifEntry table, CoreInetBifRegistry & CoreBifRegistration
// ---------------------------------------------------------------------------

/// Retains this module's `CoreBifRegistration` inventory slice across static linking.
#[doc(hidden)]
#[must_use]
pub const fn core_bif_link_anchor() -> usize {
    CORE_INET_BIF_TABLE.len()
}

macro_rules! declare_core_inet_bifs {
    (
        inventory: [$(($mod:expr, $name:expr, $arity:expr, $cost:expr, $pub:expr, $func:ident)),* $(,)?] $(,)?
    ) => {
        /// Static zero-`dyn` table of the `prim_socket` and `prim_net` NIF entrypoints.
        pub static CORE_INET_BIF_TABLE: &[CoreBifEntry] = &[
            $(
                CoreBifEntry {
                    module: $mod,
                    name: $name,
                    arity: $arity,
                    func: $func,
                },
            )*
        ];

        $(
            inventory::submit! {
                CoreBifRegistration {
                    module: $mod,
                    function: $name,
                    arity: $arity,
                    base_cost: $cost,
                    capability: None,
                    is_public: $pub,
                    wants_process: true,
                    func: $func,
                    reentrant: None,
                    native_impl: env!("CARGO_PKG_NAME"),
                    origin: module_path!(),
                }
            }
        )*
    };
}

// These can start a dirty I/O job (a transfer from an OS file, or a
// namespace open), so they run only through synchronized dispatch.
inventory::submit! {
    dreamvm_core_bif::CoreBifParksCaller { module: "prim_socket", function: "nif_open", arity: 4 }
}
inventory::submit! {
    dreamvm_core_bif::CoreBifParksCaller { module: "prim_socket", function: "nif_sendfile", arity: 4 }
}
inventory::submit! {
    dreamvm_core_bif::CoreBifParksCaller { module: "prim_socket", function: "nif_sendfile", arity: 5 }
}
inventory::submit! {
    dreamvm_core_bif::CoreBifParksCaller { module: "prim_net", function: "nif_getifaddrs", arity: 1 }
}

declare_core_inet_bifs!(
    inventory: [
    (
        "prim_socket",
        "nif_command",
        1,
        1,
        false,
        cbif_prim_socket_nif_command_1
    ),
    (
        "prim_socket",
        "nif_open",
        2,
        5,
        false,
        cbif_prim_socket_nif_open_2
    ),
    (
        "prim_socket",
        "nif_open",
        4,
        5,
        false,
        cbif_prim_socket_nif_open_4
    ),
    (
        "prim_socket",
        "nif_bind",
        2,
        4,
        false,
        cbif_prim_socket_nif_bind_2
    ),
    (
        "prim_socket",
        "nif_bind",
        3,
        4,
        false,
        cbif_prim_socket_nif_bind_3
    ),
    (
        "prim_socket",
        "nif_listen",
        2,
        3,
        false,
        cbif_prim_socket_nif_listen_2
    ),
    (
        "prim_socket",
        "nif_accept",
        2,
        4,
        false,
        cbif_prim_socket_nif_accept_2
    ),
    (
        "prim_socket",
        "nif_connect",
        1,
        3,
        false,
        cbif_prim_socket_nif_connect_1
    ),
    (
        "prim_socket",
        "nif_connect",
        3,
        5,
        false,
        cbif_prim_socket_nif_connect_3
    ),
    (
        "prim_socket",
        "nif_send",
        4,
        4,
        false,
        cbif_prim_socket_nif_send_4
    ),
    (
        "prim_socket",
        "nif_sendv",
        3,
        4,
        false,
        cbif_prim_socket_nif_sendv_3
    ),
    (
        "prim_socket",
        "nif_sendto",
        5,
        4,
        false,
        cbif_prim_socket_nif_sendto_5
    ),
    (
        "prim_socket",
        "nif_sendmsg",
        5,
        4,
        false,
        cbif_prim_socket_nif_sendmsg_5
    ),
    (
        "prim_socket",
        "nif_sendmmsg",
        4,
        4,
        false,
        cbif_prim_socket_nif_sendmmsg_4
    ),
    (
        "prim_socket",
        "nif_sendfile",
        1,
        4,
        false,
        cbif_prim_socket_nif_sendfile_1
    ),
    (
        "prim_socket",
        "nif_sendfile",
        4,
        4,
        false,
        cbif_prim_socket_nif_sendfile_4
    ),
    (
        "prim_socket",
        "nif_sendfile",
        5,
        4,
        false,
        cbif_prim_socket_nif_sendfile_5
    ),
    (
        "prim_socket",
        "nif_recv",
        4,
        4,
        false,
        cbif_prim_socket_nif_recv_4
    ),
    (
        "prim_socket",
        "nif_recvfrom",
        4,
        4,
        false,
        cbif_prim_socket_nif_recvfrom_safe_4
    ),
    (
        "prim_socket",
        "nif_recvmsg",
        5,
        4,
        false,
        cbif_prim_socket_nif_recvmsg_5
    ),
    (
        "prim_socket",
        "nif_recvmmsg",
        6,
        4,
        false,
        cbif_prim_socket_nif_recvmmsg_6
    ),
    (
        "prim_socket",
        "nif_close",
        1,
        2,
        false,
        cbif_prim_socket_nif_close_1
    ),
    (
        "prim_socket",
        "nif_finalize_close",
        1,
        2,
        false,
        cbif_prim_socket_nif_finalize_close_1
    ),
    (
        "prim_socket",
        "nif_shutdown",
        2,
        2,
        false,
        cbif_prim_socket_nif_shutdown_2
    ),
    (
        "prim_socket",
        "nif_setopt",
        5,
        2,
        false,
        cbif_prim_socket_nif_setopt_5
    ),
    (
        "prim_socket",
        "nif_getopt",
        3,
        2,
        false,
        cbif_prim_socket_nif_getopt_3
    ),
    (
        "prim_socket",
        "nif_getopt",
        5,
        2,
        false,
        cbif_prim_socket_nif_getopt_5
    ),
    (
        "prim_socket",
        "nif_sockname",
        1,
        2,
        false,
        cbif_prim_socket_nif_sockname_1
    ),
    (
        "prim_socket",
        "nif_socknames",
        2,
        2,
        false,
        cbif_prim_socket_nif_socknames_2
    ),
    (
        "prim_socket",
        "nif_peername",
        1,
        2,
        false,
        cbif_prim_socket_nif_peername_1
    ),
    (
        "prim_socket",
        "nif_peernames",
        2,
        2,
        false,
        cbif_prim_socket_nif_peernames_2
    ),
    (
        "prim_socket",
        "nif_info",
        0,
        2,
        false,
        cbif_prim_socket_nif_info_0
    ),
    (
        "prim_socket",
        "nif_info",
        1,
        2,
        false,
        cbif_prim_socket_nif_info_1
    ),
    (
        "prim_socket",
        "nif_cancel",
        3,
        2,
        false,
        cbif_prim_socket_nif_cancel_3
    ),
    (
        "prim_socket",
        "nif_supports",
        0,
        1,
        false,
        cbif_prim_socket_nif_supports_0
    ),
    (
        "prim_socket",
        "nif_supports",
        1,
        1,
        false,
        cbif_prim_socket_nif_supports_1
    ),
    (
        "prim_socket",
        "nif_peeloff",
        2,
        2,
        false,
        cbif_prim_socket_nif_peeloff_2
    ),
    (
        "prim_socket",
        "nif_ioctl",
        2,
        2,
        false,
        cbif_prim_socket_nif_ioctl_2
    ),
    (
        "prim_socket",
        "nif_ioctl",
        3,
        2,
        false,
        cbif_prim_socket_nif_ioctl_3
    ),
    (
        "prim_socket",
        "nif_ioctl",
        4,
        2,
        false,
        cbif_prim_socket_nif_ioctl_4
    ),
    (
        "prim_net",
        "nif_command",
        1,
        1,
        false,
        cbif_prim_net_nif_command_1
    ),
    (
        "prim_net",
        "nif_info",
        0,
        1,
        false,
        cbif_prim_net_nif_info_0
    ),
    (
        "prim_net",
        "nif_gethostname",
        0,
        2,
        false,
        cbif_prim_net_gethostname_0
    ),
    (
        "prim_net",
        "nif_getaddrinfo",
        3,
        10,
        false,
        cbif_prim_net_nif_getaddrinfo_3
    ),
    (
        "prim_net",
        "nif_getnameinfo",
        2,
        5,
        false,
        cbif_prim_net_getnameinfo_2
    ),
    (
        "prim_net",
        "nif_getservbyname",
        2,
        3,
        false,
        cbif_prim_net_getservbyname_2
    ),
    (
        "prim_net",
        "nif_getservbyport",
        2,
        3,
        false,
        cbif_prim_net_getservbyport_2
    ),
    (
        "prim_net",
        "nif_if_name2index",
        1,
        2,
        false,
        cbif_prim_net_if_name2index_1
    ),
    (
        "prim_net",
        "nif_if_index2name",
        1,
        2,
        false,
        cbif_prim_net_if_index2name_1
    ),
    (
        "prim_net",
        "nif_if_names",
        0,
        3,
        false,
        cbif_prim_net_if_names_0
    ),
    (
        "prim_net",
        "nif_getifaddrs",
        1,
        4,
        false,
        cbif_prim_net_getifaddrs_1
    ),
    (
        "prim_net",
        "nif_get_adapters_addresses",
        1,
        2,
        false,
        cbif_prim_net_windows_only
    ),
    (
        "prim_net",
        "nif_get_if_entry",
        1,
        2,
        false,
        cbif_prim_net_windows_only
    ),
    (
        "prim_net",
        "nif_get_interface_info",
        1,
        2,
        false,
        cbif_prim_net_windows_only
    ),
    (
        "prim_net",
        "nif_get_ip_address_table",
        1,
        2,
        false,
        cbif_prim_net_windows_only
    ),
    ],
);

/// Static zero-`dyn` lookup & dispatch facade over [`CORE_INET_BIF_TABLE`].
pub struct CoreInetBifRegistry;

impl CoreInetBifRegistry {
    /// Resolves `(module, name, arity)` into a slot index inside [`CORE_INET_BIF_TABLE`].
    #[must_use]
    pub fn resolve_by_names(module: &str, name: &str, arity: u8) -> Option<usize> {
        CORE_INET_BIF_TABLE
            .iter()
            .position(|e| e.arity == arity && e.module == module && e.name == name)
    }

    /// Resolves atom indices into a slot index inside [`CORE_INET_BIF_TABLE`].
    #[must_use]
    pub fn resolve_atoms(
        atoms: &AtomTable,
        mod_atom: u32,
        fun_atom: u32,
        arity: u8,
    ) -> Option<usize> {
        atoms.with_read_slice(|slice| {
            let m = slice.get(mod_atom as usize)?.as_str();
            let f = slice.get(fun_atom as usize)?.as_str();
            Self::resolve_by_names(m, f, arity)
        })
    }

    /// Dispatches a previously resolved [`CORE_INET_BIF_TABLE`] slot returning [`BifRet<'call>`] in `%rax`.
    #[inline(always)]
    pub fn call<'ctx, 'call, 'vm>(
        slot: usize,
        env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
        args: &[BifVal<'call>],
    ) -> BifRet<'call> {
        let Some(entry) = CORE_INET_BIF_TABLE.get(slot) else {
            return BifRet::err(BifErr::BadArg);
        };
        (entry.func)(env, args)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_core_bif::RegionOwnerBifExt;

    #[test]
    fn a_configured_receive_plan_is_bounded_like_an_explicit_request() {
        let huge = 1_i64 << 40;
        let multi = |count, size| CoreSocketRcvBuf::Multi { count, size }.plan();
        assert_eq!(
            CoreSocketRcvBuf::Single(huge).plan(),
            (1, MAX_INET_IO_BYTES)
        );
        assert_eq!(multi(huge, huge), (1, MAX_INET_IO_BYTES));
        // All the buffers of one zero-length stream receive together stay
        // within the explicit-request bound.
        assert_eq!(multi(huge, 64 * 1024), (1024, 64 * 1024));
        assert_eq!(multi(1024, 1024 * 1024), (64, 1024 * 1024));
        assert_eq!(multi(2, 8192), (2, 8192));
        assert_eq!(CoreSocketRcvBuf::default().plan(), (1, 8192));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_native_sctp_option_reaches_the_kernel_by_number() {
        // Native numeric `getopt_native(S, {132, 0}, Spec)` routes directly to the kernel.
        let level = crate::net::sctp_sys::IPPROTO_SCTP;
        let number = crate::net::sctp_sys::SCTP_RTOINFO;
        assert!(matches!(
            resolve_host_opt(level, number, true),
            Some(ResolvedOptTarget::Raw { level: l, opt: o }) if l == level && o == number
        ));
    }
    use dreamvm_core_heap::ets::EtsRegistry;
    use dreamvm_core_heap::region::RegionOwner;
    use dreamvm_core_word::{HDR_HEAP_BIN, HDR_REFC_BIN};
    use std::time::Duration;

    #[test]
    fn core_inet_loopback_tcp_bind_listen_accept_send_recv_and_setopt() {
        let reg = Arc::new(CoreSocketRegistry::new());
        let atoms = AtomTable::with_bootstrap();
        let ets = EtsRegistry::new();
        let mut owner = RegionOwner::with_capacity(2048, 256);

        with_core_socket_registry(Arc::clone(&reg), || {
            let call_sock = |owner: &mut RegionOwner,
                             module: &str,
                             name: &str,
                             arity: u8,
                             make_args: &dyn Fn(&mut BifCtx<'_>) -> Vec<RawWord>|
             -> (bool, RawWord) {
                let slot = CoreInetBifRegistry::resolve_by_names(module, name, arity).unwrap();
                let (res, _) = owner
                    .with_bif_ctx(|ctx| {
                        let raws = make_args(ctx);
                        let branded: Vec<BifVal<'_>> =
                            raws.into_iter().map(|r| ctx.brand_raw(r)).collect();
                        let mut cenv = CoreBifEnv::with_defaults(ctx, RawWord::NIL, &atoms, &ets);
                        let ret = CoreInetBifRegistry::call(slot, &mut cenv, &branded);
                        if ret.is_cold_outcome() {
                            (true, RawWord::NIL)
                        } else {
                            (false, ret.into_result().unwrap().raw(BIF_RAW))
                        }
                    })
                    .unwrap();
                res
            };

            let make_loopback_map = |ctx: &mut BifCtx<'_>, port: u16| {
                let pairs = [
                    (
                        RawWord::atom(atoms.intern("addr")),
                        RawWord::atom(atoms.intern("loopback")),
                    ),
                    (
                        RawWord::atom(atoms.intern("family")),
                        RawWord::atom(atoms.intern("inet")),
                    ),
                    (
                        RawWord::atom(atoms.intern("port")),
                        RawWord::small(i64::from(port)),
                    ),
                ];
                alloc_map_from_raw_pairs(ctx, &pairs)
            };

            // 1. Open listener socket
            let (cold, l_open) = call_sock(&mut owner, "prim_socket", "nif_open", 4, &|ctx| {
                vec![
                    RawWord::atom(atoms.intern("inet")),
                    RawWord::atom(atoms.intern("stream")),
                    RawWord::small(i64::from(libc::IPPROTO_TCP)),
                    alloc_map_from_raw_pairs(ctx, &[]),
                ]
            });
            assert!(!cold);
            let l_sock = owner.young[l_open.ptr_index() + 2];

            // setopt nodelay -> true & getopt
            let (cold, so_res) = call_sock(&mut owner, "prim_socket", "nif_setopt", 5, &|_| {
                vec![
                    l_sock,
                    RawWord::small(i64::from(libc::IPPROTO_TCP)),
                    RawWord::small(i64::from(libc::TCP_NODELAY)),
                    RawWord::atom(ATOM_TRUE),
                    RawWord::small(0),
                ]
            });
            assert!(!cold);
            assert_eq!(so_res, RawWord::atom(ATOM_OK));

            let (cold, go_res) = call_sock(&mut owner, "prim_socket", "nif_getopt", 5, &|_| {
                vec![
                    l_sock,
                    RawWord::small(i64::from(libc::IPPROTO_TCP)),
                    RawWord::small(i64::from(libc::TCP_NODELAY)),
                    RawWord::atom(atoms.intern("value")),
                    RawWord::atom(atoms.intern("undefined")),
                ]
            });
            assert!(!cold);
            assert_eq!(
                owner.young[go_res.ptr_index() + 2],
                RawWord::atom(ATOM_TRUE)
            );

            // 2. Bind ephemeral port & listen
            let (cold, b_res) = call_sock(&mut owner, "prim_socket", "nif_bind", 2, &|ctx| {
                vec![l_sock, make_loopback_map(ctx, 0)]
            });
            assert!(!cold);
            assert_eq!(b_res, RawWord::atom(ATOM_OK));

            let (cold, sn_res) = call_sock(&mut owner, "prim_socket", "nif_sockname", 1, &|_| {
                vec![l_sock]
            });
            assert!(!cold);
            let port_num = owner
                .with_bif_ctx(|ctx| {
                    let map_w = ctx.heap.young[sn_res.ptr_index() + 2];
                    let sa = decode_sockaddr(ctx, &atoms, map_w).unwrap();
                    match sa.as_socket() {
                        Some(SocketAddr::V4(v4)) => v4.port(),
                        _ => panic!("expected ipv4 addr"),
                    }
                })
                .unwrap()
                .0;
            assert_ne!(port_num, 0);

            let (cold, l_res) = call_sock(&mut owner, "prim_socket", "nif_listen", 2, &|_| {
                vec![l_sock, RawWord::small(16)]
            });
            assert!(!cold);
            assert_eq!(l_res, RawWord::atom(ATOM_OK));

            let select = RawWord::atom(atoms.intern("select"));
            // 3. Accept before client connects waits: `select`.
            let (cold, acc) = call_sock(&mut owner, "prim_socket", "nif_accept", 2, &|ctx| {
                vec![l_sock, ctx.heap.alloc_local_ref(1)]
            });
            assert!(!cold);
            assert_eq!(acc, select);

            // 4. Open client & connect to loopback port
            let (cold, c_open) = call_sock(&mut owner, "prim_socket", "nif_open", 4, &|ctx| {
                vec![
                    RawWord::atom(atoms.intern("inet")),
                    RawWord::atom(atoms.intern("stream")),
                    RawWord::small(i64::from(libc::IPPROTO_TCP)),
                    alloc_map_from_raw_pairs(ctx, &[]),
                ]
            });
            assert!(!cold);
            let c_sock = owner.young[c_open.ptr_index() + 2];

            let (cold, c_res) = call_sock(&mut owner, "prim_socket", "nif_connect", 3, &|ctx| {
                let r = ctx.heap.alloc_local_ref(2);
                vec![c_sock, r, make_loopback_map(ctx, port_num)]
            });
            assert!(!cold);
            assert!(c_res == RawWord::atom(ATOM_OK) || c_res == select);

            // 5. Retry the accept, still holding its turn, until the connection is there.
            let mut acc_sock = RawWord::NIL;
            for _ in 0..50 {
                let (_, r) = call_sock(&mut owner, "prim_socket", "nif_accept", 2, &|ctx| {
                    vec![l_sock, ctx.heap.alloc_local_ref(1)]
                });
                if r == select {
                    std::thread::sleep(Duration::from_millis(2));
                    continue;
                }
                acc_sock = owner.young[r.ptr_index() + 2];
                break;
            }
            assert_ne!(acc_sock, RawWord::NIL);

            // 6. Recv on the empty accepted socket waits: `select`.
            let (cold, r) = call_sock(&mut owner, "prim_socket", "nif_recv", 4, &|ctx| {
                let r = ctx.heap.alloc_local_ref(3);
                vec![acc_sock, RawWord::small(0), RawWord::small(0), r]
            });
            assert!(!cold);
            assert_eq!(r, select);

            // 7. Send <= 64B (HeapBin) and > 64B (RefcBin)
            let recv = |owner: &mut RegionOwner, len: i64| {
                for _ in 0..50 {
                    let (_, r) = call_sock(owner, "prim_socket", "nif_recv", 4, &|ctx| {
                        let r = ctx.heap.alloc_local_ref(3);
                        vec![acc_sock, RawWord::small(len), RawWord::small(0), r]
                    });
                    if r == select {
                        std::thread::sleep(Duration::from_millis(2));
                        continue;
                    }
                    return owner.young[r.ptr_index() + 2];
                }
                panic!("no data arrived");
            };
            let small_msg = b"hello-heap";
            let (cold, sr1) = call_sock(&mut owner, "prim_socket", "nif_send", 4, &|ctx| {
                let d = alloc_binary_raw(&mut ctx.heap, small_msg);
                let r = ctx.heap.alloc_local_ref(4);
                vec![c_sock, d, RawWord::small(0), r]
            });
            assert!(!cold);
            assert_eq!(sr1, RawWord::atom(ATOM_OK));
            let got_small = recv(&mut owner, 10);
            assert_eq!(
                owner.young[got_small.ptr_index()].0 & HDR_SUBTAG_MASK,
                HDR_HEAP_BIN
            );

            let big_msg = vec![0x5A_u8; 160];
            let (cold, sr2) = call_sock(&mut owner, "prim_socket", "nif_send", 4, &|ctx| {
                let d = alloc_binary_raw(&mut ctx.heap, &big_msg);
                let r = ctx.heap.alloc_local_ref(5);
                vec![c_sock, d, RawWord::small(0), r]
            });
            assert!(!cold);
            assert_eq!(sr2, RawWord::atom(ATOM_OK));
            let got_big = recv(&mut owner, 160);
            assert_eq!(
                owner.young[got_big.ptr_index()].0 & HDR_SUBTAG_MASK,
                HDR_REFC_BIN
            );
            let recv_bytes = owner
                .with_bif_ctx(|ctx| read_bin_bytes(&ctx.heap, got_big).unwrap())
                .unwrap()
                .0;
            assert_eq!(recv_bytes, big_msg);

            // 8. Close all handles -> open_socket_count == 0
            let _ = call_sock(&mut owner, "prim_socket", "nif_close", 1, &|_| vec![c_sock]);
            let _ = call_sock(&mut owner, "prim_socket", "nif_close", 1, &|_| {
                vec![acc_sock]
            });
            let _ = call_sock(&mut owner, "prim_socket", "nif_close", 1, &|_| vec![l_sock]);
            assert_eq!(reg.open_socket_count(), 0);
        });
    }

    #[test]
    fn concurrent_register_select_notify_and_close_never_leave_orphaned_armed_entry() {
        let reg = Arc::new(CoreSocketRegistry::new());
        let sock = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP)).unwrap();
        let cold = reg.insert_socket(sock, libc::AF_INET, libc::SOCK_STREAM, 0, RawWord::NIL);
        let id = cold.id();
        let res = reg.get_socket(id).unwrap();

        // Interleave register_select and notify_select_ready across threads; armed and
        // selects/interest_bits must stay strictly coherent.
        let reg_r = Arc::clone(&reg);
        let res_w = Arc::clone(&res);
        let t_reg = std::thread::spawn(move || {
            for i in 1..=200u64 {
                let _ = res_w.register_select(CorePendingSelect {
                    caller_pid: RawWord::small(1),
                    interest: if i % 2 == 0 {
                        CoreIoInterest::Write
                    } else {
                        CoreIoInterest::Read
                    },
                    select_ref: i,
                });
            }
        });
        let t_notify = std::thread::spawn(move || {
            for _ in 0..200 {
                let _ = reg_r.notify_select_ready(id, CoreIoInterest::ReadWrite);
            }
        });
        t_reg.join().unwrap();
        t_notify.join().unwrap();

        // Drain any remaining selects and verify armed set & interest_bits agree.
        let _ = reg.notify_select_ready(id, CoreIoInterest::ReadWrite);
        assert_eq!(res.interest_bits.load(Ordering::Acquire), 0);
        assert!(!reg.armed.ids().contains(&id));

        // Closing refuses subsequent register_select so no dead handle re-enters `armed`.
        let _ = res.close_and_take_waiters();
        assert!(!res.register_select(CorePendingSelect {
            caller_pid: RawWord::small(2),
            interest: CoreIoInterest::Write,
            select_ref: 999,
        }));
        assert_eq!(res.interest_bits.load(Ordering::Acquire), 0);
        assert!(!reg.armed.ids().contains(&id));
    }

    #[test]
    fn socket_subsystem_on_bif_ctx_isolates_per_vm_registries_on_same_thread() {
        let atoms = AtomTable::with_bootstrap();
        let ets = EtsRegistry::new();
        let reg_a = Arc::new(CoreSocketRegistry::new());
        let reg_b = Arc::new(CoreSocketRegistry::new());
        reg_b.set_net_policy(CoreNetPolicy::DenyAll { audit: None });

        let sub_a: Arc<dyn core::any::Any + Send + Sync> = reg_a.clone();
        let sub_b: Arc<dyn core::any::Any + Send + Sync> = reg_b.clone();

        let mut owner = RegionOwner::with_capacity(1024, 128);
        let (ok_a, _) = owner
            .with_bif_ctx(|ctx| {
                ctx.set_subsystems(None, Some(Arc::clone(&sub_a)));
                let mut env = CoreBifEnv::with_defaults(ctx, RawWord::NIL, &atoms, &ets);
                let dom = env.ctx.brand_raw(RawWord::atom(atoms.intern("inet")));
                let typ = env.ctx.brand_raw(RawWord::atom(atoms.intern("dgram")));
                let proto = env
                    .ctx
                    .brand_raw(RawWord::small(i64::from(libc::IPPROTO_UDP)));
                let opts = alloc_map_from_raw_pairs(env.ctx, &[]);
                let opts_v = env.ctx.brand_raw(opts);
                let res =
                    cbif_prim_socket_nif_open_4(&mut env, &[dom, typ, proto, opts_v]).into_result();
                res.is_ok() && reg_a.open_socket_count() == 1 && reg_b.open_socket_count() == 0
            })
            .unwrap();
        assert!(ok_a);

        let (denied_b, _) = owner
            .with_bif_ctx(|ctx| {
                ctx.set_subsystems(None, Some(Arc::clone(&sub_b)));
                let mut env = CoreBifEnv::with_defaults(ctx, RawWord::NIL, &atoms, &ets);
                let dom = env.ctx.brand_raw(RawWord::atom(atoms.intern("inet")));
                let typ = env.ctx.brand_raw(RawWord::atom(atoms.intern("dgram")));
                let proto = env
                    .ctx
                    .brand_raw(RawWord::small(i64::from(libc::IPPROTO_UDP)));
                let opts = alloc_map_from_raw_pairs(env.ctx, &[]);
                let opts_v = env.ctx.brand_raw(opts);
                let val = cbif_prim_socket_nif_open_4(&mut env, &[dom, typ, proto, opts_v])
                    .into_result()
                    .unwrap()
                    .raw(BIF_RAW);
                let tup = read_tuple(&env.ctx.heap, val).unwrap();
                tup[0] == RawWord::atom(atoms.intern("error"))
                    && tup[1] == RawWord::atom(atoms.intern("eacces"))
            })
            .unwrap();
        assert!(denied_b);
    }

    #[test]
    fn getifaddrs_takes_exactly_one_map() {
        let atoms = AtomTable::with_bootstrap();
        let ets = EtsRegistry::new();
        let mut owner = RegionOwner::with_capacity(1024, 128);
        let (checked, _) = owner
            .with_bif_ctx(|ctx| {
                let mut env = CoreBifEnv::with_defaults(ctx, RawWord::NIL, &atoms, &ets);
                let not_a_map = env.ctx.brand_raw(RawWord::atom(atoms.intern("opts")));
                let no_args = cbif_prim_net_getifaddrs_1(&mut env, &[]).into_result();
                let atom_arg = cbif_prim_net_getifaddrs_1(&mut env, &[not_a_map]).into_result();
                matches!(no_args, Err(BifErr::BadArity)) && matches!(atom_arg, Err(BifErr::BadArg))
            })
            .unwrap();
        assert!(checked);
    }

    #[test]
    fn netns_is_refused_under_a_restricted_network_policy() {
        let atoms = AtomTable::with_bootstrap();
        let ets = EtsRegistry::new();
        let reg = Arc::new(CoreSocketRegistry::new());
        reg.set_net_policy(CoreNetPolicy::DenyAll { audit: None });
        let sub: Arc<dyn core::any::Any + Send + Sync> = reg.clone();
        let mut owner = RegionOwner::with_capacity(1024, 128);
        let (refused, _) = owner
            .with_bif_ctx(|ctx| {
                ctx.set_subsystems(None, Some(Arc::clone(&sub)));
                let mut env = CoreBifEnv::with_defaults(ctx, RawWord::NIL, &atoms, &ets);
                let path = env.ctx.heap.alloc_byte_list(b"/proc/self/ns/net");
                let key = RawWord::atom(atoms.intern("netns"));
                let opts = alloc_map_from_raw_pairs(env.ctx, &[(key, path)]);
                let opts_v = env.ctx.brand_raw(opts);
                let val = cbif_prim_net_getifaddrs_1(&mut env, &[opts_v])
                    .into_result()
                    .unwrap()
                    .raw(BIF_RAW);
                let tup = read_tuple(&env.ctx.heap, val).unwrap();
                tup[0] == RawWord::atom(atoms.intern("error"))
                    && tup[1] == RawWord::atom(atoms.intern("eacces"))
            })
            .unwrap();
        assert!(refused);
    }

    #[test]
    fn open_4_and_open_2_project_debug_option_and_open_2_is_io_safe() {
        let atoms = AtomTable::with_bootstrap();
        let ets = EtsRegistry::new();
        let reg = Arc::new(CoreSocketRegistry::new());
        let sub: Arc<dyn core::any::Any + Send + Sync> = reg.clone();
        let mut owner = RegionOwner::with_capacity(4096, 128);

        let (checked, _) = owner
            .with_bif_ctx(|ctx| {
                ctx.set_subsystems(None, Some(Arc::clone(&sub)));
                let mut env = CoreBifEnv::with_defaults(ctx, RawWord::NIL, &atoms, &ets);
                let dom = env.ctx.brand_raw(RawWord::atom(atoms.intern("inet")));
                let typ = env.ctx.brand_raw(RawWord::atom(atoms.intern("stream")));
                let proto = env
                    .ctx
                    .brand_raw(RawWord::small(i64::from(libc::IPPROTO_TCP)));
                let opts = alloc_map_from_raw_pairs(
                    env.ctx,
                    &[(
                        RawWord::atom(atoms.intern("debug")),
                        RawWord::atom(ATOM_TRUE),
                    )],
                );
                let opts_v = env.ctx.brand_raw(opts);
                let opened = cbif_prim_socket_nif_open_4(&mut env, &[dom, typ, proto, opts_v])
                    .into_result()
                    .expect("open_4");
                let tup = read_tuple(&env.ctx.heap, opened.raw(BIF_RAW)).unwrap();
                assert_eq!(tup[0], RawWord::atom(ATOM_OK));
                let id = extract_socket_handle(env.ctx, &atoms, tup[1]).expect("handle");
                let res = reg.get_socket(id).expect("socket");
                assert!(
                    res.control().otp_opts.debug,
                    "open_4 must store debug => true"
                );

                // open_2 with integer outside i32 returns {invalid, {integer_range, Val}}.
                let big = RawWord::small(1i64 << 40);
                let big_v = env.ctx.brand_raw(big);
                let empty_map = alloc_map_from_raw_pairs(env.ctx, &[]);
                let empty_opts = env.ctx.brand_raw(empty_map);
                let range_ret = cbif_prim_socket_nif_open_2(&mut env, &[big_v, empty_opts])
                    .into_result()
                    .expect("integer_range tuple");
                let outer = read_tuple(&env.ctx.heap, range_ret.raw(BIF_RAW)).unwrap();
                assert_eq!(outer[0], RawWord::atom(atoms.intern("invalid")));
                let inner = read_tuple(&env.ctx.heap, outer[1]).unwrap();
                assert_eq!(inner[0], RawWord::atom(atoms.intern("integer_range")));
                assert_eq!(inner[1], big);

                // open_2 with non-integer raises badarg.
                let atom_v = env.ctx.brand_raw(RawWord::atom(atoms.intern("foo")));
                assert_eq!(
                    cbif_prim_socket_nif_open_2(&mut env, &[atom_v, empty_opts]).into_result(),
                    Err(BifErr::BadArg)
                );

                // open_2(-1, #{}) validates missing `domain` before reporting `ebadf`,
                // matching OTP 29.1.2 `socket:open(-1, #{}) -> {error,{invalid,{options,domain,#{}}}}`.
                let neg_v = env.ctx.brand_raw(RawWord::small(-1));
                let missing_dom = cbif_prim_socket_nif_open_2(&mut env, &[neg_v, empty_opts])
                    .into_result()
                    .expect("invalid domain tuple");
                let missing_dom_tup = read_tuple(&env.ctx.heap, missing_dom.raw(BIF_RAW)).unwrap();
                assert_eq!(missing_dom_tup[0], RawWord::atom(atoms.intern("invalid")));
                assert_eq!(missing_dom_tup[1], RawWord::atom(atoms.intern("domain")));

                let dom_only_map = alloc_map_from_raw_pairs(
                    env.ctx,
                    &[(
                        RawWord::atom(atoms.intern("domain")),
                        RawWord::atom(atoms.intern("inet")),
                    )],
                );
                let dom_only_v = env.ctx.brand_raw(dom_only_map);
                let missing_type = cbif_prim_socket_nif_open_2(&mut env, &[neg_v, dom_only_v])
                    .into_result()
                    .expect("invalid type tuple");
                let missing_type_tup =
                    read_tuple(&env.ctx.heap, missing_type.raw(BIF_RAW)).unwrap();
                assert_eq!(missing_type_tup[0], RawWord::atom(atoms.intern("invalid")));
                assert_eq!(missing_type_tup[1], RawWord::atom(atoms.intern("type")));

                // open_2(-1, #{domain => inet, type => stream, dup => false, debug => true})
                // admits -1 as an unowned descriptor (matching OTP 29.1.2 `essio_open_with_fd`),
                // keeps `poll_fd` empty so `-1` is never passed to `poll(2)`, fails socket
                // syscalls and async waits immediately with `{error, ebadf}`, and closes cleanly.
                let neg_opts = alloc_map_from_raw_pairs(
                    env.ctx,
                    &[
                        (
                            RawWord::atom(atoms.intern("domain")),
                            RawWord::atom(atoms.intern("inet")),
                        ),
                        (
                            RawWord::atom(atoms.intern("type")),
                            RawWord::atom(atoms.intern("stream")),
                        ),
                        (
                            RawWord::atom(atoms.intern("dup")),
                            RawWord::atom(ATOM_FALSE),
                        ),
                        (
                            RawWord::atom(atoms.intern("debug")),
                            RawWord::atom(ATOM_TRUE),
                        ),
                    ],
                );
                let neg_opts_v = env.ctx.brand_raw(neg_opts);
                let neg_ret = cbif_prim_socket_nif_open_2(&mut env, &[neg_v, neg_opts_v])
                    .into_result()
                    .expect("admitted negative nodup tuple");
                let neg_tup = read_tuple(&env.ctx.heap, neg_ret.raw(BIF_RAW)).unwrap();
                assert_eq!(neg_tup[0], RawWord::atom(ATOM_OK));
                let neg_id =
                    extract_socket_handle(env.ctx, &atoms, neg_tup[1]).expect("neg handle");
                let neg_res = reg.get_socket(neg_id).expect("neg res");
                assert_eq!(neg_res.raw_fd(), -1);
                assert_eq!(
                    neg_res.from_fd.map(|f| (f.fd, f.duplicated)),
                    Some((-1, false))
                );
                #[cfg(unix)]
                assert!(
                    neg_res.poll_fd.lock().unwrap().is_none(),
                    "negative unowned fd must never populate poll_fd"
                );
                let neg_sock_v = env.ctx.brand_raw(neg_tup[1]);
                let neg_sname = cbif_prim_socket_nif_sockname_1(&mut env, &[neg_sock_v])
                    .into_result()
                    .expect("neg sockname");
                let neg_sname_tup = read_tuple(&env.ctx.heap, neg_sname.raw(BIF_RAW)).unwrap();
                assert_eq!(neg_sname_tup[0], RawWord::atom(atoms.intern("error")));
                assert_eq!(neg_sname_tup[1], RawWord::atom(atoms.intern("ebadf")));
                let neg_zero_v = env.ctx.brand_raw(RawWord::small(0));
                let neg_ref_w = env.ctx.heap.alloc_local_ref(88);
                let neg_ref_v = env.ctx.brand_raw(neg_ref_w);
                let neg_recv = cbif_prim_socket_nif_recv_4(
                    &mut env,
                    &[neg_sock_v, neg_zero_v, neg_zero_v, neg_ref_v],
                )
                .into_result()
                .expect("neg recv");
                let neg_recv_tup = read_tuple(&env.ctx.heap, neg_recv.raw(BIF_RAW)).unwrap();
                assert_eq!(neg_recv_tup[0], RawWord::atom(atoms.intern("error")));
                assert_eq!(neg_recv_tup[1], RawWord::atom(atoms.intern("ebadf")));
                assert!(!reg.armed.ids().contains(&neg_id));
                let neg_wb = handle_socket_would_block(
                    &mut env,
                    &neg_res,
                    CoreIoOp::Recv,
                    CoreIoInterest::Read,
                    Some(89),
                )
                .into_result()
                .expect("neg would_block guard");
                let neg_wb_tup = read_tuple(&env.ctx.heap, neg_wb.raw(BIF_RAW)).unwrap();
                assert_eq!(neg_wb_tup[0], RawWord::atom(atoms.intern("error")));
                assert_eq!(neg_wb_tup[1], RawWord::atom(atoms.intern("ebadf")));
                assert!(!reg.armed.ids().contains(&neg_id));
                assert!(neg_res.close_socket());

                // Default `dup => true` on -1 with valid `domain` and `type` still fails
                // with `{error, ebadf}` because `fcntl(F_DUPFD_CLOEXEC)` rejects `-1`.
                let neg_dup_opts = alloc_map_from_raw_pairs(
                    env.ctx,
                    &[
                        (
                            RawWord::atom(atoms.intern("domain")),
                            RawWord::atom(atoms.intern("inet")),
                        ),
                        (
                            RawWord::atom(atoms.intern("type")),
                            RawWord::atom(atoms.intern("stream")),
                        ),
                    ],
                );
                let neg_dup_v = env.ctx.brand_raw(neg_dup_opts);
                let neg_dup_ret = cbif_prim_socket_nif_open_2(&mut env, &[neg_v, neg_dup_v])
                    .into_result()
                    .expect("ebadf tuple");
                let neg_dup_tup = read_tuple(&env.ctx.heap, neg_dup_ret.raw(BIF_RAW)).unwrap();
                assert_eq!(neg_dup_tup[0], RawWord::atom(atoms.intern("error")));
                assert_eq!(neg_dup_tup[1], RawWord::atom(atoms.intern("ebadf")));

                // Non-EBADF duplication errors (such as EMFILE or ENFILE) must be
                // returned immediately rather than masked behind missing domain/type.
                for (errno, expected_atom) in [(libc::EMFILE, "emfile"), (libc::ENFILE, "enfile")] {
                    let dup_err = nif_open_2_with_dup(&mut env, &[neg_v, empty_opts], |_| {
                        Err(std::io::Error::from_raw_os_error(errno))
                    })
                    .into_result()
                    .expect("non-ebadf duplication error tuple");
                    let dup_tup = read_tuple(&env.ctx.heap, dup_err.raw(BIF_RAW)).unwrap();
                    assert_eq!(dup_tup[0], RawWord::atom(atoms.intern("error")));
                    assert_eq!(dup_tup[1], RawWord::atom(atoms.intern(expected_atom)));
                }

                let domain = RawWord::atom(atoms.intern("domain"));
                let dup = RawWord::atom(atoms.intern("dup"));
                let orig_fd = res.raw_fd();
                let fd_v = env.ctx.brand_raw(RawWord::small(i64::from(orig_fd)));
                let nodup_opts = alloc_map_from_raw_pairs(
                    env.ctx,
                    &[
                        (domain, dom.raw(BIF_RAW)),
                        (dup, RawWord::atom(ATOM_FALSE)),
                        (
                            RawWord::atom(atoms.intern("debug")),
                            RawWord::atom(ATOM_TRUE),
                        ),
                    ],
                );
                let nodup_v = env.ctx.brand_raw(nodup_opts);
                let adopted = cbif_prim_socket_nif_open_2(&mut env, &[fd_v, nodup_v])
                    .into_result()
                    .expect("borrowed open result");
                let adopted_tup = read_tuple(&env.ctx.heap, adopted.raw(BIF_RAW)).unwrap();
                #[cfg(unix)]
                if crate::net::raw_sockopt::fd_inode_identity(orig_fd).is_err() {
                    assert_eq!(
                        adopted_tup,
                        [
                            RawWord::atom(atoms.intern("error")),
                            RawWord::atom(atoms.intern("enotsup")),
                        ]
                    );
                } else {
                    assert_eq!(adopted_tup[0], RawWord::atom(ATOM_OK));
                    let adopted_id = extract_socket_handle(env.ctx, &atoms, adopted_tup[1])
                        .expect("adopted handle");
                    let adopted_res = reg.get_socket(adopted_id).expect("adopted res");
                    assert_eq!(adopted_res.raw_fd(), orig_fd);
                    assert!(adopted_res.control().otp_opts.debug);
                    assert!(adopted_res.close_socket());
                }

                // An owned duplicate must succeed even if fd custody cannot
                // identify the underlying socket.
                reg.armed.lock().ambiguous_identity = true;
                let refused = cbif_prim_socket_nif_open_2(&mut env, &[fd_v, nodup_v])
                    .into_result()
                    .expect("ambiguous borrowed open result");
                assert_eq!(
                    read_tuple(&env.ctx.heap, refused.raw(BIF_RAW)).unwrap(),
                    [
                        RawWord::atom(atoms.intern("error")),
                        RawWord::atom(atoms.intern("enotsup")),
                    ]
                );
                let dup_opts = alloc_map_from_raw_pairs(
                    env.ctx,
                    &[(domain, dom.raw(BIF_RAW)), (dup, RawWord::atom(ATOM_TRUE))],
                );
                let dup_v = env.ctx.brand_raw(dup_opts);
                let dup_opened = cbif_prim_socket_nif_open_2(&mut env, &[fd_v, dup_v])
                    .into_result()
                    .expect("dup open fd");
                let dup_tup = read_tuple(&env.ctx.heap, dup_opened.raw(BIF_RAW)).unwrap();
                assert_eq!(dup_tup[0], RawWord::atom(ATOM_OK));
                let dup_id =
                    extract_socket_handle(env.ctx, &atoms, dup_tup[1]).expect("dup handle");
                let dup_res = reg.get_socket(dup_id).expect("dup res");
                assert_ne!(dup_res.raw_fd(), orig_fd);
                assert!(dup_res.close_socket());
                // Original socket fd must remain valid after closing both handles.
                assert!(
                    res.inner
                        .lock()
                        .unwrap()
                        .as_ref()
                        .unwrap()
                        .local_addr()
                        .is_ok()
                );
                true
            })
            .unwrap();
        assert!(checked);
    }

    #[test]
    fn policy_and_liveness_callbacks_run_without_the_registry_locks() {
        let reg = Arc::new(CoreSocketRegistry::new());
        let called = Arc::new(AtomicU64::new(0));
        let (weak, count) = (Arc::downgrade(&reg), Arc::clone(&called));
        reg.set_net_policy(CoreNetPolicy::DenyAll {
            audit: Some(Arc::new(move |_op, _target| {
                assert!(weak.upgrade().unwrap().net_policy.try_write().is_ok());
                count.fetch_add(1, Ordering::SeqCst);
            })),
        });
        assert!(!reg.check_net_open(true, false));
        assert!(!reg.check_net_bind(None));
        assert!(!reg.check_net_egress("connect", None));
        let (weak, count) = (Arc::downgrade(&reg), Arc::clone(&called));
        reg.set_process_liveness(Some(Arc::new(move |_pid| {
            assert!(weak.upgrade().unwrap().liveness.try_write().is_ok());
            count.fetch_add(1, Ordering::SeqCst);
            true
        })));
        assert!(reg.is_process_alive(RawWord::NIL));
        assert_eq!(called.load(Ordering::SeqCst), 4);
    }

    #[test]
    fn bind_3_raises_notsup_and_listen_2_validates_range_zero_and_lock_free_audit() {
        use dreamvm_core_bif::yielding::{BifColdOutcome, take_pending_cold_outcome};

        let atoms = AtomTable::with_bootstrap();
        let ets = EtsRegistry::new();
        let reg = Arc::new(CoreSocketRegistry::new());
        let sub: Arc<dyn core::any::Any + Send + Sync> = reg.clone();
        let mut owner = RegionOwner::with_capacity(4096, 128);

        let (sock_id, _) = owner
            .with_bif_ctx(|ctx| {
                ctx.set_subsystems(None, Some(Arc::clone(&sub)));
                let mut env = CoreBifEnv::with_defaults(ctx, RawWord::NIL, &atoms, &ets);
                let dom = env.ctx.brand_raw(RawWord::atom(atoms.intern("inet")));
                let typ = env.ctx.brand_raw(RawWord::atom(atoms.intern("stream")));
                let proto = env
                    .ctx
                    .brand_raw(RawWord::small(i64::from(libc::IPPROTO_TCP)));
                let empty_map = alloc_map_from_raw_pairs(env.ctx, &[]);
                let empty_opts = env.ctx.brand_raw(empty_map);
                let opened = cbif_prim_socket_nif_open_4(&mut env, &[dom, typ, proto, empty_opts])
                    .into_result()
                    .expect("open");
                let sock_w = read_tuple(&env.ctx.heap, opened.raw(BIF_RAW)).unwrap()[1];
                let sock_v = env.ctx.brand_raw(sock_w);
                let id = extract_socket_handle(env.ctx, &atoms, sock_w).expect("id");

                // bind/3 on a known socket raises `error:notsup` (matching OTP 29.1.2 `!HAVE_SCTP_H`)
                // without silently binding the socket.
                let addr_map = alloc_map_from_raw_pairs(
                    env.ctx,
                    &[
                        (
                            RawWord::atom(atoms.intern("family")),
                            RawWord::atom(atoms.intern("inet")),
                        ),
                        (
                            RawWord::atom(atoms.intern("addr")),
                            RawWord::atom(atoms.intern("loopback")),
                        ),
                        (RawWord::atom(atoms.intern("port")), RawWord::small(0)),
                    ],
                );
                let addrs_list = alloc_list_words(env.ctx, &[addr_map]);
                let addrs_v = env.ctx.brand_raw(addrs_list);
                let remove_v = env.ctx.brand_raw(RawWord::atom(atoms.intern("remove")));
                let notsup_atom = RawWord::atom(atoms.intern("notsup"));
                let _ = take_pending_cold_outcome();
                let bind3 = cbif_prim_socket_nif_bind_3(&mut env, &[sock_v, addrs_v, remove_v]);
                assert!(bind3.is_cold_outcome());
                match take_pending_cold_outcome().as_deref() {
                    Some(BifColdOutcome::Exception {
                        class: ExcClass::Error,
                        reason_raw,
                        ..
                    }) => assert_eq!(*reason_raw, notsup_atom),
                    other => panic!("expected error:notsup cold exception, got {other:?}"),
                }
                assert_eq!(
                    reg.get_socket(id).unwrap().control().read_state & ESOCK_STATE_BOUND,
                    0,
                    "bind/3 must not bind the socket"
                );

                // bind/3 with a non-socket handle raises badarg.
                let not_a_sock = env.ctx.brand_raw(RawWord::atom(atoms.intern("bogus")));
                assert_eq!(
                    cbif_prim_socket_nif_bind_3(&mut env, &[not_a_sock, addrs_v, remove_v])
                        .into_result(),
                    Err(BifErr::BadArg)
                );

                // bind/3 on a known closed socket still raises `error:notsup` even with bogus action.
                let closed_opened =
                    cbif_prim_socket_nif_open_4(&mut env, &[dom, typ, proto, empty_opts])
                        .into_result()
                        .expect("open second socket");
                let closed_w = read_tuple(&env.ctx.heap, closed_opened.raw(BIF_RAW)).unwrap()[1];
                let closed_v = env.ctx.brand_raw(closed_w);
                let closed_id = extract_socket_handle(env.ctx, &atoms, closed_w).expect("id");
                let _ = reg.retire_socket(closed_id);
                let bogus_action = env.ctx.brand_raw(RawWord::atom(atoms.intern("bogus")));
                let closed_bind3 =
                    cbif_prim_socket_nif_bind_3(&mut env, &[closed_v, addrs_v, bogus_action]);
                assert!(closed_bind3.is_cold_outcome());
                match take_pending_cold_outcome().as_deref() {
                    Some(BifColdOutcome::Exception {
                        class: ExcClass::Error,
                        reason_raw,
                        ..
                    }) => assert_eq!(*reason_raw, notsup_atom),
                    other => panic!("expected closed error:notsup cold exception, got {other:?}"),
                }

                // Bind normally, then test listen/2 range rejection and backlog 0.
                let addr_v = env.ctx.brand_raw(addr_map);
                let b2 = cbif_prim_socket_nif_bind_2(&mut env, &[sock_v, addr_v])
                    .into_result()
                    .expect("bind2");
                assert_eq!(b2.raw(BIF_RAW), RawWord::atom(ATOM_OK));

                let big = RawWord::small(1i64 << 40);
                let big_v = env.ctx.brand_raw(big);
                let l_big = cbif_prim_socket_nif_listen_2(&mut env, &[sock_v, big_v])
                    .into_result()
                    .expect("integer_range");
                let l_outer = read_tuple(&env.ctx.heap, l_big.raw(BIF_RAW)).unwrap();
                assert_eq!(l_outer[0], RawWord::atom(atoms.intern("invalid")));
                let l_inner = read_tuple(&env.ctx.heap, l_outer[1]).unwrap();
                assert_eq!(l_inner[0], RawWord::atom(atoms.intern("integer_range")));
                assert_eq!(l_inner[1], big);

                // Restricted audit callback must run with neither `res.inner` nor `net_policy` held.
                let res_for_cb = reg.get_socket(id).unwrap();
                let reg_for_cb = Arc::clone(&reg);
                reg.set_net_policy(CoreNetPolicy::DenyAll {
                    audit: Some(Arc::new(move |op, _target| {
                        assert_eq!(op, "listen");
                        assert!(
                            res_for_cb.inner.try_lock().is_ok(),
                            "socket backing lock must not be held during listen audit callback"
                        );
                        assert!(
                            reg_for_cb.net_policy.try_write().is_ok(),
                            "net_policy read guard must not be held during listen audit callback"
                        );
                    })),
                });
                let zero_v = env.ctx.brand_raw(RawWord::small(0));
                let l_denied = cbif_prim_socket_nif_listen_2(&mut env, &[sock_v, zero_v])
                    .into_result()
                    .expect("eacces");
                let ld_tup = read_tuple(&env.ctx.heap, l_denied.raw(BIF_RAW)).unwrap();
                assert_eq!(ld_tup[0], RawWord::atom(atoms.intern("error")));
                assert_eq!(ld_tup[1], RawWord::atom(atoms.intern("eacces")));

                // Under HostUnrestricted, backlog 0 succeeds cleanly.
                reg.set_net_policy(CoreNetPolicy::HostUnrestricted);
                let l_zero = cbif_prim_socket_nif_listen_2(&mut env, &[sock_v, zero_v])
                    .into_result()
                    .expect("listen(0)");
                assert_eq!(l_zero.raw(BIF_RAW), RawWord::atom(ATOM_OK));

                // Closed sockets still validate the socket handle and backlog
                // integer range before projecting `{error, closed}` (matching OTP).
                let l_closed_big = cbif_prim_socket_nif_listen_2(&mut env, &[closed_v, big_v])
                    .into_result()
                    .expect("closed socket integer_range");
                let lc_outer = read_tuple(&env.ctx.heap, l_closed_big.raw(BIF_RAW)).unwrap();
                assert_eq!(lc_outer[0], RawWord::atom(atoms.intern("invalid")));
                let lc_inner = read_tuple(&env.ctx.heap, lc_outer[1]).unwrap();
                assert_eq!(lc_inner[0], RawWord::atom(atoms.intern("integer_range")));
                assert_eq!(lc_inner[1], big);

                let l_closed_ok = cbif_prim_socket_nif_listen_2(&mut env, &[closed_v, zero_v])
                    .into_result()
                    .expect("closed socket valid backlog");
                let lco_tup = read_tuple(&env.ctx.heap, l_closed_ok.raw(BIF_RAW)).unwrap();
                assert_eq!(lco_tup[0], RawWord::atom(atoms.intern("error")));
                assert_eq!(lco_tup[1], RawWord::atom(atoms.intern("closed")));

                let bad_handle = env.ctx.brand_raw(RawWord::atom(ATOM_OK));
                assert!(
                    cbif_prim_socket_nif_listen_2(&mut env, &[bad_handle, big_v])
                        .into_result()
                        .is_err()
                );
                id
            })
            .unwrap();
        let _ = reg.get_socket(sock_id).unwrap().close_socket();
    }

    #[test]
    fn a_wait_without_a_select_handle_is_badarg() {
        with_socket_env(|env, reg| {
            let sock = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP)).unwrap();
            let cold =
                reg.insert_socket(sock, libc::AF_INET, libc::SOCK_STREAM, 0, env.meta.self_pid);
            let res = reg.get_socket(cold.id()).unwrap();
            let waited = handle_socket_would_block(
                env,
                &res,
                CoreIoOp::Recv,
                CoreIoInterest::Read,
                Some(42),
            );
            assert_eq!(
                waited.into_result().map(|v| v.raw(BIF_RAW)),
                Ok(atom(env, "select"))
            );
            let no_handle =
                handle_socket_would_block(env, &res, CoreIoOp::Recv, CoreIoInterest::Read, None);
            assert_eq!(
                no_handle.into_result().map(|v| v.raw(BIF_RAW)),
                Err(BifErr::BadArg)
            );
            res.close_socket();
            let closed = handle_socket_would_block(
                env,
                &res,
                CoreIoOp::Recv,
                CoreIoInterest::Read,
                Some(99),
            )
            .into_result()
            .unwrap()
            .raw(BIF_RAW);
            assert_eq!(elems(env, closed)[1], atom(env, "closed"));
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn nodup_open_allocates_zero_extra_fds_admits_closed_fd_with_hints_and_disarms_on_donor_close()
    {
        fn count_proc_self_fds() -> usize {
            std::fs::read_dir("/proc/self/fd")
                .expect("/proc/self/fd")
                .count()
        }

        let atoms = AtomTable::with_bootstrap();
        let ets = EtsRegistry::new();
        let reg = Arc::new(CoreSocketRegistry::new());
        let notes: Arc<Mutex<Vec<CoreSocketNotification>>> = Arc::new(Mutex::new(Vec::new()));
        let notes_sink = Arc::clone(&notes);
        reg.set_notification_sink(Some(Arc::new(move |note| {
            notes_sink.lock().unwrap().push(note);
        })));
        reg.ensure_reactor().unwrap();
        let sub: Arc<dyn core::any::Any + Send + Sync> = reg.clone();
        let mut owner = RegionOwner::with_capacity(8192, 256);

        owner
            .with_bif_ctx(|ctx| {
                ctx.set_subsystems(None, Some(Arc::clone(&sub)));
                let mut env = CoreBifEnv::with_defaults(ctx, RawWord::small(1), &atoms, &ets);

                let (donor, peer) = rustix::net::socketpair(
                    rustix::net::AddressFamily::UNIX,
                    rustix::net::SocketType::STREAM,
                    rustix::net::SocketFlags::CLOEXEC,
                    None,
                )
                .expect("stream socketpair");
                let donor_fd = donor.as_raw_fd();
                let fds_before = count_proc_self_fds();

                let nodup_opts = alloc_map_from_raw_pairs(
                    env.ctx,
                    &[(
                        RawWord::atom(atoms.intern("dup")),
                        RawWord::atom(ATOM_FALSE),
                    )],
                );
                let fd_v = env.ctx.brand_raw(RawWord::small(i64::from(donor_fd)));
                let nodup_v = env.ctx.brand_raw(nodup_opts);
                let opened = cbif_prim_socket_nif_open_2(&mut env, &[fd_v, nodup_v])
                    .into_result()
                    .expect("nodup open");
                let sock_w = read_tuple(&env.ctx.heap, opened.raw(BIF_RAW)).unwrap()[1];
                let sock_id = extract_socket_handle(env.ctx, &atoms, sock_w).expect("handle");
                let sock_res = reg.get_socket(sock_id).expect("resource");

                // Pre-publication metadata must report unowned `from_fd` and allocate 0 extra fds.
                assert_eq!(
                    sock_res.from_fd.map(|f| (f.fd, f.duplicated)),
                    Some((donor_fd, false))
                );
                assert_eq!(
                    count_proc_self_fds(),
                    fds_before,
                    "dup => false must allocate 0 extra descriptors in /proc/self/fd"
                );

                // Arming a nonblocking select on the unowned handle must also allocate 0 extra fds.
                let sock_v = env.ctx.brand_raw(sock_w);
                let zero_v = env.ctx.brand_raw(RawWord::small(0));
                let ref_w = env.ctx.heap.alloc_local_ref(77);
                let ref_v = env.ctx.brand_raw(ref_w);
                let recv_sel =
                    cbif_prim_socket_nif_recv_4(&mut env, &[sock_v, zero_v, zero_v, ref_v])
                        .into_result()
                        .expect("select");
                assert_eq!(recv_sel.raw(BIF_RAW), RawWord::atom(atoms.intern("select")));
                assert_eq!(
                    count_proc_self_fds(),
                    fds_before,
                    "arming select on dup => false must allocate 0 extra descriptors"
                );

                // Let the reactor register `donor_fd` in `epoll` and settle inside `epoll_wait`.
                std::thread::sleep(std::time::Duration::from_millis(25));
                rustix::io::ioctl_fionbio(&peer, true).expect("peer nonblock");
                let mut eof_buf = [0u8; 16];
                assert_eq!(
                    rustix::io::read(&peer, &mut eof_buf),
                    Err(rustix::io::Errno::AGAIN)
                );

                // 1. Closing the caller's donor descriptor WITHOUT calling `reg.wake_reactor()`
                //    must immediately close the kernel socket so `peer` sees `EOF` (`Ok(0)`)
                //    within 200ms while the reactor sleeps inside `epoll_wait`.
                notes.lock().unwrap().clear();
                drop(donor);
                let eof_deadline =
                    std::time::Instant::now() + std::time::Duration::from_millis(200);
                let saw_eof = loop {
                    match rustix::io::read(&peer, &mut eof_buf) {
                        Ok(0) => break true,
                        Err(rustix::io::Errno::AGAIN)
                            if std::time::Instant::now() < eof_deadline =>
                        {
                            std::thread::sleep(std::time::Duration::from_millis(2));
                        }
                        other => {
                            panic!("expected immediate EOF on peer without wake(), got {other:?}")
                        }
                    }
                };
                assert!(saw_eof);
                drop(peer);

                // 2. Immediately allocate pipes until the readable end reuses `donor_fd`,
                //    queue bytes so `donor_fd` is `POLLIN`-ready, trigger an unrelated reactor
                //    wakeup, and assert zero bogus `Select` notifications are emitted.
                let mut pipes = Vec::new();
                let mut recycled = None;
                for _ in 0..64 {
                    let (rx, tx) = rustix::pipe::pipe_with(
                        rustix::pipe::PipeFlags::CLOEXEC | rustix::pipe::PipeFlags::NONBLOCK,
                    )
                    .expect("pipe");
                    if rx.as_raw_fd() == donor_fd {
                        recycled = Some((rx, tx));
                        break;
                    }
                    if tx.as_raw_fd() == donor_fd {
                        let tx_dup = rustix::io::fcntl_dupfd_cloexec(&tx, 0).expect("dup tx");
                        let mut target = tx;
                        rustix::io::dup2(&rx, &mut target).expect("dup2 rx onto donor_fd");
                        drop(rx);
                        recycled = Some((target, tx_dup));
                        break;
                    }
                    pipes.push((rx, tx));
                }
                drop(pipes);
                let (recycled_rx, recycled_tx) =
                    recycled.expect("pipe allocation must reuse closed donor_fd ordinal");
                assert_eq!(recycled_rx.as_raw_fd(), donor_fd);
                assert_eq!(rustix::io::write(&recycled_tx, b"recycled-pipe"), Ok(13));

                reg.wake_reactor();
                std::thread::sleep(std::time::Duration::from_millis(30));
                assert!(
                    !notes
                        .lock()
                        .unwrap()
                        .iter()
                        .any(|n| matches!(n, CoreSocketNotification::Select { .. })),
                    "recycled pipe fd must never emit bogus Select wakeup"
                );

                // 3. New selects on an already-recycled unowned fd are rejected immediately via
                //    `has_valid_poll_target()`, while an in-flight `EPOLL_CTL_MOD` on the
                //    registered watch detects `ENOENT`, disarms without attaching the pipe,
                //    and wakes pending waiter `77` so the caller fails cleanly instead of hanging.
                assert!(
                    !sock_res.register_select(CorePendingSelect {
                        caller_pid: RawWord::small(1),
                        interest: CoreIoInterest::Write,
                        select_ref: 78,
                    }),
                    "push_select must reject an unowned fd whose (st_dev, st_ino) changed"
                );
                sock_res
                    .interest_bits
                    .store(INTEREST_READ | INTEREST_WRITE, Ordering::Release);
                #[cfg(target_os = "linux")]
                reg.armed.lock().mark_nif_dirty(sock_res.fd_key.unwrap());
                reg.wake_reactor();
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
                while reg.armed.ids().contains(&sock_id) && std::time::Instant::now() < deadline {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                assert!(
                    !reg.armed.ids().contains(&sock_id),
                    "EPOLL_CTL_MOD ENOENT on recycled fd must disarm without attaching pipe"
                );
                assert!(
                    notes.lock().unwrap().iter().any(|n| matches!(
                        n,
                        CoreSocketNotification::Select {
                            sock,
                            select_ref: 77,
                            ..
                        } if *sock == sock_id
                    )),
                    "EPOLL_CTL_MOD failure must settle pending waiter 77 so callers do not hang"
                );
                drop((recycled_rx, recycled_tx));

                // Subsequent socket syscalls on the unowned handle report `{error, ebadf}`,
                // and closing the handle succeeds without closing any unrelated descriptor.
                let sname = cbif_prim_socket_nif_sockname_1(&mut env, &[sock_v])
                    .into_result()
                    .expect("sockname ebadf");
                let sname_tup = read_tuple(&env.ctx.heap, sname.raw(BIF_RAW)).unwrap();
                assert_eq!(sname_tup[0], RawWord::atom(atoms.intern("error")));
                assert_eq!(sname_tup[1], RawWord::atom(atoms.intern("ebadf")));
                let _ = cbif_prim_socket_nif_close_1(&mut env, &[sock_v]);

                // Closed `fd >= 0` with explicit valid `domain` and `type` hints must be
                // admitted as in OTP `essio_open_with_fd`, reporting `{ok, ClosedFd}` from
                // `{otp, fd}` (`1008`) and `{error, ebadf}` on actual socket syscalls.
                let closed_fd_num = {
                    let tmp = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP)).unwrap();
                    tmp.as_raw_fd()
                };
                let closed_fd_v = env.ctx.brand_raw(RawWord::small(i64::from(closed_fd_num)));
                let closed_opts = alloc_map_from_raw_pairs(
                    env.ctx,
                    &[
                        (
                            RawWord::atom(atoms.intern("dup")),
                            RawWord::atom(ATOM_FALSE),
                        ),
                        (
                            RawWord::atom(atoms.intern("domain")),
                            RawWord::atom(atoms.intern("inet")),
                        ),
                        (
                            RawWord::atom(atoms.intern("type")),
                            RawWord::atom(atoms.intern("dgram")),
                        ),
                    ],
                );
                let closed_opts_v = env.ctx.brand_raw(closed_opts);
                let fds_before_closed = count_proc_self_fds();
                let opened_closed =
                    cbif_prim_socket_nif_open_2(&mut env, &[closed_fd_v, closed_opts_v])
                        .into_result()
                        .expect("open closed fd with hints");
                let oc_tup = read_tuple(&env.ctx.heap, opened_closed.raw(BIF_RAW)).unwrap();
                assert_eq!(oc_tup[0], RawWord::atom(ATOM_OK));
                assert_eq!(count_proc_self_fds(), fds_before_closed);

                let oc_sock_v = env.ctx.brand_raw(oc_tup[1]);
                let oc_res = reg
                    .get_socket(extract_socket_handle(env.ctx, &atoms, oc_tup[1]).unwrap())
                    .unwrap();
                assert_eq!(oc_res.raw_fd(), closed_fd_num);
                assert_eq!(
                    oc_res.from_fd.map(|f| (f.fd, f.duplicated)),
                    Some((closed_fd_num, false))
                );
                let oc_sname = cbif_prim_socket_nif_sockname_1(&mut env, &[oc_sock_v])
                    .into_result()
                    .expect("closed fd sockname");
                let oc_sname_tup = read_tuple(&env.ctx.heap, oc_sname.raw(BIF_RAW)).unwrap();
                assert_eq!(oc_sname_tup[0], RawWord::atom(atoms.intern("error")));
                assert_eq!(oc_sname_tup[1], RawWord::atom(atoms.intern("ebadf")));
                let _ = cbif_prim_socket_nif_close_1(&mut env, &[oc_sock_v]);
            })
            .unwrap();
    }

    #[cfg(target_os = "linux")]
    fn occupy_fd_with_pipe(target_fd: i32) -> (std::os::fd::OwnedFd, std::os::fd::OwnedFd) {
        let mut pipes = Vec::new();
        let mut recycled = None;
        for _ in 0..64 {
            let (rx, tx) = rustix::pipe::pipe_with(
                rustix::pipe::PipeFlags::CLOEXEC | rustix::pipe::PipeFlags::NONBLOCK,
            )
            .expect("pipe");
            if rx.as_raw_fd() == target_fd {
                recycled = Some((rx, tx));
                break;
            }
            if tx.as_raw_fd() == target_fd {
                let tx_dup = rustix::io::fcntl_dupfd_cloexec(&tx, 0).expect("dup tx");
                let mut target = tx;
                rustix::io::dup2(&rx, &mut target).expect("dup2 rx onto target_fd");
                drop(rx);
                recycled = Some((target, tx_dup));
                break;
            }
            pipes.push((rx, tx));
        }
        drop(pipes);
        let pair = recycled.expect("pipe allocation must reuse closed target_fd ordinal");
        assert_eq!(pair.0.as_raw_fd(), target_fd);
        pair
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn nodup_epoll_del_enoent_with_kept_dup_rebuilds_epfd_without_spinning() {
        let atoms = AtomTable::with_bootstrap();
        let ets = EtsRegistry::new();
        let reg = Arc::new(CoreSocketRegistry::new());
        reg.ensure_reactor().unwrap();
        let sub: Arc<dyn core::any::Any + Send + Sync> = reg.clone();
        let mut owner = RegionOwner::with_capacity(8192, 256);

        owner
            .with_bif_ctx(|ctx| {
                ctx.set_subsystems(None, Some(Arc::clone(&sub)));
                let mut env = CoreBifEnv::with_defaults(ctx, RawWord::small(1), &atoms, &ets);

                let (donor, peer) = rustix::net::socketpair(
                    rustix::net::AddressFamily::UNIX,
                    rustix::net::SocketType::STREAM,
                    rustix::net::SocketFlags::CLOEXEC,
                    None,
                )
                .expect("stream socketpair");
                let kept_dup =
                    rustix::io::fcntl_dupfd_cloexec(&donor, 0).expect("dup donor keeping file_A");
                let donor_fd = donor.as_raw_fd();

                let nodup_opts = alloc_map_from_raw_pairs(
                    env.ctx,
                    &[(
                        RawWord::atom(atoms.intern("dup")),
                        RawWord::atom(ATOM_FALSE),
                    )],
                );
                let fd_v = env.ctx.brand_raw(RawWord::small(i64::from(donor_fd)));
                let nodup_v = env.ctx.brand_raw(nodup_opts);
                let opened = cbif_prim_socket_nif_open_2(&mut env, &[fd_v, nodup_v])
                    .into_result()
                    .expect("nodup open");
                let sock_w = read_tuple(&env.ctx.heap, opened.raw(BIF_RAW)).unwrap()[1];
                let sock_id = extract_socket_handle(env.ctx, &atoms, sock_w).expect("handle");
                let sock_v = env.ctx.brand_raw(sock_w);
                let zero_v = env.ctx.brand_raw(RawWord::small(0));
                let ref_501 = env.ctx.heap.alloc_local_ref(501);
                let ref_v = env.ctx.brand_raw(ref_501);

                let sel = cbif_prim_socket_nif_recv_4(&mut env, &[sock_v, zero_v, zero_v, ref_v])
                    .into_result()
                    .expect("arm select");
                assert_eq!(sel.raw(BIF_RAW), RawWord::atom(atoms.intern("select")));
                std::thread::sleep(std::time::Duration::from_millis(25));

                // Close `donor` while `kept_dup` keeps `file_A` alive, reuse `donor_fd` for a
                // `pipe()` (`file_B`), then cancel the watch so `EPOLL_CTL_DEL` hits `ENOENT`.
                drop(donor);
                let (pipe_rx, pipe_tx) = occupy_fd_with_pipe(donor_fd);
                assert!(reg.cancel_select(sock_id, 501));
                std::thread::sleep(std::time::Duration::from_millis(25));

                // Make `file_A` (`kept_dup`) readable; without `epfd` rebuild, `epoll_wait`
                // would spin at 100% CPU on the orphaned level-triggered `epitem`.
                assert_eq!(rustix::io::write(&peer, b"trigger-file-a"), Ok(14));
                std::thread::sleep(std::time::Duration::from_millis(20));
                let wakeups_before = reg.reactor_poll_wakeups.load(Ordering::Acquire);
                std::thread::sleep(std::time::Duration::from_millis(100));
                let wakeups_after = reg.reactor_poll_wakeups.load(Ordering::Acquire);
                assert_eq!(
                    wakeups_after, wakeups_before,
                    "rebuilt epfd must stay completely idle (0 spurious wakeups over 100ms)"
                );

                let _ = cbif_prim_socket_nif_close_1(&mut env, &[sock_v]);
                drop((pipe_rx, pipe_tx, kept_dup, peer));
            })
            .unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn nodup_dual_handles_transfer_ownership_by_selection_order_and_allow_reselect() {
        let atoms = AtomTable::with_bootstrap();
        let ets = EtsRegistry::new();
        let reg = Arc::new(CoreSocketRegistry::new());
        let notes: Arc<Mutex<Vec<CoreSocketNotification>>> = Arc::new(Mutex::new(Vec::new()));
        let notes_sink = Arc::clone(&notes);
        reg.set_notification_sink(Some(Arc::new(move |note| {
            notes_sink.lock().unwrap().push(note);
        })));
        reg.ensure_reactor().unwrap();
        let sub: Arc<dyn core::any::Any + Send + Sync> = reg.clone();
        let mut owner = RegionOwner::with_capacity(8192, 256);

        owner
            .with_bif_ctx(|ctx| {
                ctx.set_subsystems(None, Some(Arc::clone(&sub)));
                let mut env = CoreBifEnv::with_defaults(ctx, RawWord::small(1), &atoms, &ets);

                let (donor, peer) = rustix::net::socketpair(
                    rustix::net::AddressFamily::UNIX,
                    rustix::net::SocketType::DGRAM,
                    rustix::net::SocketFlags::CLOEXEC | rustix::net::SocketFlags::NONBLOCK,
                    None,
                )
                .expect("dgram socketpair");
                let donor_fd = donor.as_raw_fd();

                let nodup_opts = alloc_map_from_raw_pairs(
                    env.ctx,
                    &[(
                        RawWord::atom(atoms.intern("dup")),
                        RawWord::atom(ATOM_FALSE),
                    )],
                );
                let fd_v = env.ctx.brand_raw(RawWord::small(i64::from(donor_fd)));
                let nodup_v = env.ctx.brand_raw(nodup_opts);

                // Open `sock_old` FIRST and `sock_new` SECOND on the same `donor_fd`.
                let opened_old = cbif_prim_socket_nif_open_2(&mut env, &[fd_v, nodup_v])
                    .into_result()
                    .expect("open old");
                let sock_old_w = read_tuple(&env.ctx.heap, opened_old.raw(BIF_RAW)).unwrap()[1];
                let sock_old_id =
                    extract_socket_handle(env.ctx, &atoms, sock_old_w).expect("old id");
                let sock_old_v = env.ctx.brand_raw(sock_old_w);

                let opened_new = cbif_prim_socket_nif_open_2(&mut env, &[fd_v, nodup_v])
                    .into_result()
                    .expect("open new");
                let sock_new_w = read_tuple(&env.ctx.heap, opened_new.raw(BIF_RAW)).unwrap()[1];
                let sock_new_id =
                    extract_socket_handle(env.ctx, &atoms, sock_new_w).expect("new id");
                let sock_new_v = env.ctx.brand_raw(sock_new_w);

                // `sock_new` selects FIRST (`101`), then `sock_old` selects SECOND (`201`).
                // Matching OTP `erl_check_io.c:1312`, `sock_old` (latest selector!) must win.
                let zero_v = env.ctx.brand_raw(RawWord::small(0));
                let raw_new_1 = env.ctx.heap.alloc_local_ref(101);
                let raw_old_1 = env.ctx.heap.alloc_local_ref(201);
                let ref_new_1 = env.ctx.brand_raw(raw_new_1);
                let ref_old_1 = env.ctx.brand_raw(raw_old_1);
                assert_eq!(
                    cbif_prim_socket_nif_recv_4(&mut env, &[sock_new_v, zero_v, zero_v, ref_new_1])
                        .into_result()
                        .unwrap()
                        .raw(BIF_RAW),
                    RawWord::atom(atoms.intern("select"))
                );
                assert_eq!(
                    cbif_prim_socket_nif_recv_4(&mut env, &[sock_old_v, zero_v, zero_v, ref_old_1])
                        .into_result()
                        .unwrap()
                        .raw(BIF_RAW),
                    RawWord::atom(atoms.intern("select"))
                );

                notes.lock().unwrap().clear();
                assert_eq!(rustix::io::write(&peer, b"pkt-1"), Ok(5));
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
                while notes.lock().unwrap().is_empty() && std::time::Instant::now() < deadline {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                {
                    let got = notes.lock().unwrap();
                    assert!(
                        got.iter().any(|n| matches!(
                            n,
                            CoreSocketNotification::Select {
                                sock,
                                select_ref: 201,
                                ..
                            } if *sock == sock_old_id
                        )),
                        "older handle selecting last must win ownership, got {got:?}"
                    );
                    assert!(
                        !got.iter().any(|n| matches!(
                            n,
                            CoreSocketNotification::Select {
                                sock,
                                ..
                            } if *sock == sock_new_id
                        )),
                        "superseded handle must not receive duplicate readiness, got {got:?}"
                    );
                }

                // Drain `pkt-1` on `sock_old`, then cancel `101` on `sock_new` and select again
                // (`102`): `sock_new`'s `poll_fd` must remain intact so it reclaims ownership.
                let drained =
                    cbif_prim_socket_nif_recv_4(&mut env, &[sock_old_v, zero_v, zero_v, ref_old_1])
                        .into_result()
                        .expect("drain pkt-1");
                assert_eq!(
                    read_tuple(&env.ctx.heap, drained.raw(BIF_RAW)).unwrap()[0],
                    RawWord::atom(ATOM_OK)
                );

                let _ = reg.cancel_select(sock_new_id, 101);
                notes.lock().unwrap().clear();
                let raw_new_2 = env.ctx.heap.alloc_local_ref(102);
                let ref_new_2 = env.ctx.brand_raw(raw_new_2);
                assert_eq!(
                    cbif_prim_socket_nif_recv_4(&mut env, &[sock_new_v, zero_v, zero_v, ref_new_2])
                        .into_result()
                        .unwrap()
                        .raw(BIF_RAW),
                    RawWord::atom(atoms.intern("select"))
                );
                assert_eq!(rustix::io::write(&peer, b"pkt-2"), Ok(5));
                let deadline2 = std::time::Instant::now() + std::time::Duration::from_secs(2);
                while notes.lock().unwrap().is_empty() && std::time::Instant::now() < deadline2 {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                assert!(
                    notes.lock().unwrap().iter().any(|n| matches!(
                        n,
                        CoreSocketNotification::Select {
                            sock,
                            select_ref: 102,
                            ..
                        } if *sock == sock_new_id
                    )),
                    "superseded handle must keep poll_fd so a later select reclaims readiness"
                );

                let _ = cbif_prim_socket_nif_close_1(&mut env, &[sock_old_v]);
                let _ = cbif_prim_socket_nif_close_1(&mut env, &[sock_new_v]);
                drop((donor, peer));
            })
            .unwrap();
    }

    /// Waits for `cond`, failing the test if it does not hold within two seconds.
    #[cfg(target_os = "linux")]
    fn wait_until(what: &str, cond: impl Fn() -> bool) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while !cond() {
            assert!(
                std::time::Instant::now() < deadline,
                "timed out waiting for {what}"
            );
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    /// Returns once the reactor has run a complete pass that began after this
    /// call: every select change made before it is applied, and every sample
    /// the previous wait returned is dispatched.
    #[cfg(target_os = "linux")]
    fn sync_reactor(reg: &CoreSocketRegistry) {
        let hooks = &reg.test_hooks;
        let started = hooks.passes_started.load(Ordering::SeqCst);
        reg.wake_reactor();
        wait_until("a reactor pass", || {
            hooks.last_completed_pass.load(Ordering::SeqCst) > started
        });
    }

    /// Holds `point` closed, waits for the reactor's next arrival there, and
    /// returns the guard that keeps it parked.
    #[cfg(target_os = "linux")]
    fn park_reactor_at<'a>(
        point: &'a PausePoint,
        trigger: impl FnOnce(),
    ) -> std::sync::MutexGuard<'a, ()> {
        let before = point.arrivals.load(Ordering::SeqCst);
        let gate = point.gate.lock().unwrap();
        trigger();
        wait_until("the reactor to park", || {
            point.arrivals.load(Ordering::SeqCst) > before
        });
        gate
    }

    #[cfg(target_os = "linux")]
    type NoteLog = Arc<Mutex<Vec<CoreSocketNotification>>>;

    /// A registry with a running reactor that records every notification and
    /// then runs `react` on it, on the thread that emitted it.
    #[cfg(target_os = "linux")]
    fn recording_registry(
        mut react: impl FnMut(&CoreSocketNotification) + Send + Sync + 'static,
    ) -> (Arc<CoreSocketRegistry>, NoteLog) {
        let reg = Arc::new(CoreSocketRegistry::new());
        let notes: NoteLog = Arc::new(Mutex::new(Vec::new()));
        let sink_notes = Arc::clone(&notes);
        let react = Mutex::new(move |note: &CoreSocketNotification| react(note));
        reg.set_notification_sink(Some(Arc::new(move |note| {
            sink_notes.lock().unwrap().push(note);
            (react.lock().unwrap())(&note);
        })));
        reg.ensure_reactor().unwrap();
        (reg, notes)
    }

    /// Publishes a `socket:open(Fd, #{dup => false})` handle on `fd`.
    #[cfg(target_os = "linux")]
    fn publish_nodup(reg: &Arc<CoreSocketRegistry>, fd: i32) -> ColdRef {
        try_publish_nodup(reg, fd).expect("publish dup => false handle")
    }

    #[cfg(target_os = "linux")]
    fn try_publish_nodup(reg: &Arc<CoreSocketRegistry>, fd: i32) -> io::Result<ColdRef> {
        reg.insert_socket_with_init(
            CoreSocketBacking::Unowned(fd, None),
            CoreSocketInit {
                domain: libc::AF_UNIX,
                socktype: libc::SOCK_DGRAM,
                protocol: 0,
                owner_pid: RawWord::NIL,
                from_fd: Some(CoreSocketFromFd {
                    fd,
                    duplicated: false,
                }),
                otp_opts: CoreSocketOtpOpts::default(),
                connected: false,
            },
        )
    }

    #[cfg(target_os = "linux")]
    fn read_select(select_ref: u64) -> CorePendingSelect {
        CorePendingSelect {
            caller_pid: RawWord::small(1),
            interest: CoreIoInterest::Read,
            select_ref,
        }
    }

    #[cfg(target_os = "linux")]
    fn fired_selects(notes: &NoteLog) -> Vec<(ColdHandleId, u64)> {
        notes
            .lock()
            .unwrap()
            .iter()
            .filter_map(|n| match n {
                CoreSocketNotification::Select {
                    sock, select_ref, ..
                } => Some((*sock, *select_ref)),
                _ => None,
            })
            .collect()
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn nodup_cancelled_newer_select_leaves_watched_handle_without_readiness() {
        let (reg, notes) = recording_registry(|_| {});
        let (donor, peer) = std::os::unix::net::UnixDatagram::pair().unwrap();
        let a_ref = publish_nodup(&reg, donor.as_raw_fd());
        let b_ref = publish_nodup(&reg, donor.as_raw_fd());
        let a = reg.get_socket(a_ref.id()).unwrap();
        let b = reg.get_socket(b_ref.id()).unwrap();

        assert!(a.register_select(read_select(1)));
        sync_reactor(&reg);
        // With `A` watched, `B` selects and cancels before the reactor's next
        // pass. `B`'s select stole `A`'s (OTP `nif_select_steal`), and the
        // cancel does not give it back, so the datagram reaches no one.
        {
            let _pass = reg.test_hooks.pass.gate.lock().unwrap();
            assert!(b.register_select(read_select(2)));
            assert!(reg.cancel_select(b_ref.id(), 2));
            assert_eq!(peer.send(b"pkt").unwrap(), 3);
        }
        sync_reactor(&reg);
        sync_reactor(&reg);
        assert_eq!(fired_selects(&notes), []);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn nodup_readiness_sampled_before_handoff_reaches_new_owner() {
        let (reg, notes) = recording_registry(|_| {});
        let (donor, peer) = std::os::unix::net::UnixDatagram::pair().unwrap();
        let a_ref = publish_nodup(&reg, donor.as_raw_fd());
        let b_ref = publish_nodup(&reg, donor.as_raw_fd());
        let a = reg.get_socket(a_ref.id()).unwrap();
        let b = reg.get_socket(b_ref.id()).unwrap();

        assert!(a.register_select(read_select(1)));
        sync_reactor(&reg);
        // The reactor samples the datagram under `A`'s watch. Before it is
        // dispatched, `B` takes the socket and the datagram is drained, so the
        // socket never becomes readable again: the sample is `B`'s only wakeup.
        {
            let _dispatch = park_reactor_at(&reg.test_hooks.dispatch, || {
                assert_eq!(peer.send(b"pkt").unwrap(), 3);
            });
            assert!(b.register_select(read_select(2)));
            assert_eq!(donor.recv(&mut [0u8; 8]).unwrap(), 3);
        }
        sync_reactor(&reg);
        sync_reactor(&reg);
        assert_eq!(fired_selects(&notes), [(b_ref.id(), 2)]);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn readiness_delivery_retries_when_ownership_moves_before_waiters_are_taken() {
        let (reg, notes) = recording_registry(|_| {});
        let (donor, peer) = std::os::unix::net::UnixDatagram::pair().unwrap();
        let a_ref = publish_nodup(&reg, donor.as_raw_fd());
        let b_ref = publish_nodup(&reg, donor.as_raw_fd());
        let a = reg.get_socket(a_ref.id()).unwrap();
        let b = reg.get_socket(b_ref.id()).unwrap();

        assert!(a.register_select(read_select(1)));
        sync_reactor(&reg);
        // Delivery has found `A` as the owner when `B` selects: the readiness
        // must go to `B`, never to `A`'s stolen waiter.
        {
            let _lookup = park_reactor_at(&reg.test_hooks.lookup, || {
                assert_eq!(peer.send(b"pkt").unwrap(), 3);
            });
            assert!(b.register_select(read_select(2)));
        }
        sync_reactor(&reg);
        sync_reactor(&reg);
        assert_eq!(fired_selects(&notes), [(b_ref.id(), 2)]);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn readiness_delivery_retries_when_the_owner_it_found_has_retired() {
        let (reg, notes) = recording_registry(|_| {});
        let (donor, peer) = std::os::unix::net::UnixDatagram::pair().unwrap();
        let a_ref = publish_nodup(&reg, donor.as_raw_fd());
        let b_ref = publish_nodup(&reg, donor.as_raw_fd());
        let a = reg.get_socket(a_ref.id()).unwrap();
        let b = reg.get_socket(b_ref.id()).unwrap();

        assert!(a.register_select(read_select(1)));
        sync_reactor(&reg);
        // Delivery has found `A` as the owner when `A` retires and `B` selects.
        // The datagram is drained, so this sample is `B`'s only wakeup.
        {
            let _lookup = park_reactor_at(&reg.test_hooks.lookup, || {
                assert_eq!(peer.send(b"pkt").unwrap(), 3);
            });
            drop(a);
            assert!(reg.retire_socket(a_ref.id()));
            assert!(b.register_select(read_select(2)));
            assert_eq!(donor.recv(&mut [0u8; 8]).unwrap(), 3);
        }
        sync_reactor(&reg);
        sync_reactor(&reg);
        assert_eq!(fired_selects(&notes), [(b_ref.id(), 2)]);
    }

    /// A classic port selecting the descriptor ends the handle's select. The
    /// sample polled before that stays dead when the handle selects again.
    #[cfg(all(target_os = "linux", feature = "ports"))]
    #[test]
    fn readiness_sampled_before_a_classic_port_selected_reaches_nobody() {
        let (reg, notes) = recording_registry(|_| {});
        let (donor, peer) = std::os::unix::net::UnixDatagram::pair().unwrap();
        let sock_ref = publish_nodup(&reg, donor.as_raw_fd());
        let sock = reg.get_socket(sock_ref.id()).unwrap();
        assert!(sock.register_select(read_select(1)));
        sync_reactor(&reg);
        {
            let _dispatch = park_reactor_at(&reg.test_hooks.dispatch, || {
                assert_eq!(peer.send(b"pkt").unwrap(), 3);
            });
            let mut custody = reg.armed.lock();
            let [(key, _, _)] = custody.nif_owners()[..] else {
                panic!("one armed descriptor");
            };
            custody.claim_classic(key, 1, 1, true, false);
            assert!(custody.nif_owner(key).is_none());
            drop(custody);
            assert!(sock.register_select(read_select(2)));
            assert_eq!(donor.recv(&mut [0u8; 8]).unwrap(), 3);
        }
        sync_reactor(&reg);
        sync_reactor(&reg);
        assert_eq!(fired_selects(&notes), []);
        assert_eq!(peer.send(b"new").unwrap(), 3);
        wait_until("the new select", || !fired_selects(&notes).is_empty());
        assert_eq!(fired_selects(&notes), [(sock_ref.id(), 2)]);
    }

    /// A failure of the watch a handle had before a classic port took the
    /// descriptor says nothing about the select it made since.
    #[cfg(all(target_os = "linux", feature = "ports"))]
    #[test]
    fn a_stale_watch_failure_leaves_the_handles_new_select() {
        let (reg, notes) = recording_registry(|_| {});
        let (donor, peer) = std::os::unix::net::UnixDatagram::pair().unwrap();
        let sock_ref = publish_nodup(&reg, donor.as_raw_fd());
        let sock = reg.get_socket(sock_ref.id()).unwrap();
        assert!(sock.register_select(read_select(1)));
        let [(key, id, watch)] = reg.armed.lock().nif_owners()[..] else {
            panic!("one armed descriptor");
        };
        reg.armed.lock().claim_classic(key, 1, 1, true, false);
        assert!(sock.register_select(read_select(2)));
        reg.dispatch_sample(key, (id, watch), || false, CoreIoInterest::Read);
        assert_eq!(fired_selects(&notes), []);
        assert_eq!(peer.send(b"new").unwrap(), 3);
        wait_until("the new select", || !fired_selects(&notes).is_empty());
        assert_eq!(fired_selects(&notes), [(sock_ref.id(), 2)]);
    }

    /// Readiness sampled for a number's earlier socket is not delivered as
    /// such: it ends exactly the watch it was sampled for.
    #[cfg(target_os = "linux")]
    #[test]
    fn readiness_of_a_replaced_descriptor_ends_only_its_own_watch() {
        let (reg, notes) = recording_registry(|_| {});
        let (donor, _peer) = std::os::unix::net::UnixDatagram::pair().unwrap();
        let (other, peer) = std::os::unix::net::UnixDatagram::pair().unwrap();
        let mut number = std::os::fd::OwnedFd::from(donor);
        let (old_ref, new_ref, sample);
        {
            // No reactor pass may see the replaced number before the sample does.
            let _parked = park_reactor_at(&reg.test_hooks.pass, || reg.wake_reactor());
            old_ref = publish_nodup(&reg, number.as_raw_fd());
            let old = reg.get_socket(old_ref.id()).unwrap();
            assert!(old.register_select(read_select(1)));
            let [(key, id, watch)] = reg.armed.lock().nif_owners()[..] else {
                panic!("one armed descriptor");
            };
            sample = (key, (id, watch));
            rustix::io::dup2(&other, &mut number).unwrap();
            new_ref = publish_nodup(&reg, number.as_raw_fd());
            let new = reg.get_socket(new_ref.id()).unwrap();
            assert!(new.register_select(read_select(2)));
            assert!(!reg.armed.lock().is_current(key));
            reg.dispatch_sample(sample.0, sample.1, || true, CoreIoInterest::Read);
            assert!(old.control().selects.is_empty());
            assert!(!new.control().selects.is_empty());
        }
        assert_eq!(fired_selects(&notes), [(old_ref.id(), 1)]);
        assert_eq!(peer.send(b"new").unwrap(), 3);
        wait_until("the new select", || fired_selects(&notes).len() > 1);
        assert_eq!(fired_selects(&notes)[1..], [(new_ref.id(), 2)]);
    }

    /// A donor reused while delivery waits for the handle is found invalid,
    /// although nobody registered the number's new socket.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_donor_replaced_before_its_waiters_are_taken_is_invalid() {
        let (reg, notes) = recording_registry(|_| {});
        let (donor, peer) = std::os::unix::net::UnixDatagram::pair().unwrap();
        let (other, _other_peer) = std::os::unix::net::UnixDatagram::pair().unwrap();
        let mut number = std::os::fd::OwnedFd::from(donor);
        let sock_ref = publish_nodup(&reg, number.as_raw_fd());
        let sock = reg.get_socket(sock_ref.id()).unwrap();
        assert!(sock.register_select(read_select(1)));
        sync_reactor(&reg);
        {
            let _lookup = park_reactor_at(&reg.test_hooks.lookup, || {
                assert_eq!(peer.send(b"pkt").unwrap(), 3);
            });
            rustix::io::dup2(&other, &mut number).unwrap();
        }
        wait_until("the select", || !fired_selects(&notes).is_empty());
        assert_eq!(fired_selects(&notes), [(sock_ref.id(), 1)]);
        assert!(sock.poll_fd.lock().unwrap().is_none());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_select_the_kernel_has_no_room_for_stays_armed() {
        for errno in [libc::ENOSPC, libc::ENOMEM] {
            let (reg, notes) = recording_registry(|_| {});
            let (donor, peer) = std::os::unix::net::UnixDatagram::pair().unwrap();
            let sock_ref = publish_nodup(&reg, donor.as_raw_fd());
            let sock = reg.get_socket(sock_ref.id()).unwrap();
            {
                let _parked = park_reactor_at(&reg.test_hooks.pass, || reg.wake_reactor());
                reg.test_hooks.fail_next_ctl.store(errno, Ordering::SeqCst);
                assert!(sock.register_select(read_select(1)));
            }
            sync_reactor(&reg);
            assert_eq!(reg.test_hooks.fail_next_ctl.load(Ordering::SeqCst), 0);
            assert_eq!(fired_selects(&notes), []);
            assert_eq!(peer.send(b"pkt").unwrap(), 3);
            wait_until("the select", || !fired_selects(&notes).is_empty());
            assert_eq!(fired_selects(&notes), [(sock_ref.id(), 1)]);
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn dup_true_handles_on_one_socket_are_each_notified() {
        let (reg, notes) = recording_registry(|_| {});
        let (donor, peer) = std::os::unix::net::UnixDatagram::pair().unwrap();
        // `socket:open(Fd, #{dup => true})` twice: two descriptors for one
        // socket. OTP selects per descriptor, so both waiters see the datagram.
        let publish_dup = || {
            reg.insert_socket(
                Socket::from(std::os::fd::OwnedFd::from(donor.try_clone().unwrap())),
                libc::AF_UNIX,
                libc::SOCK_DGRAM,
                0,
                RawWord::NIL,
            )
        };
        let (a_ref, b_ref) = (publish_dup(), publish_dup());
        assert!(
            reg.get_socket(a_ref.id())
                .unwrap()
                .register_select(read_select(1))
        );
        assert!(
            reg.get_socket(b_ref.id())
                .unwrap()
                .register_select(read_select(2))
        );
        sync_reactor(&reg);
        assert_eq!(peer.send(b"pkt").unwrap(), 3);
        sync_reactor(&reg);
        sync_reactor(&reg);
        let mut fired = fired_selects(&notes);
        fired.sort_by_key(|&(_, select_ref)| select_ref);
        assert_eq!(fired, [(a_ref.id(), 1), (b_ref.id(), 2)]);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn dropping_an_idle_handle_queues_no_reactor_work() {
        let (reg, _notes) = recording_registry(|_| {});
        sync_reactor(&reg);
        // Keep the reactor from draining anything while handles that never
        // selected are published and dropped.
        let _pass = reg.test_hooks.pass.gate.lock().unwrap();
        for _ in 0..4 {
            let (sock, _peer) = std::os::unix::net::UnixDatagram::pair().unwrap();
            drop(reg.insert_socket(
                Socket::from(std::os::fd::OwnedFd::from(sock)),
                libc::AF_UNIX,
                libc::SOCK_DGRAM,
                0,
                RawWord::NIL,
            ));
        }
        assert_eq!(reg.open_socket_count(), 0);
        assert!(reg.armed.lock().nif_dirty_is_empty());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn readiness_sampled_on_a_closed_socket_skips_the_socket_reusing_its_descriptor() {
        let (reg, notes) = recording_registry(|_| {});
        let (donor, peer) = std::os::unix::net::UnixDatagram::pair().unwrap();
        let fd = donor.as_raw_fd();
        let a_ref = publish_nodup(&reg, fd);
        let a = reg.get_socket(a_ref.id()).unwrap();
        // An idle handle on the closed socket stays open throughout.
        let idle_ref = publish_nodup(&reg, fd);

        assert!(a.register_select(read_select(1)));
        sync_reactor(&reg);
        // The reactor samples `A`'s datagram. Before dispatch `A` and its
        // socket close, the descriptor number goes to a new empty socket, and
        // a handle on that socket selects: the old sample is not that socket's
        // readiness.
        let (b_ref, _reused) = {
            let _dispatch = park_reactor_at(&reg.test_hooks.dispatch, || {
                assert_eq!(peer.send(b"pkt").unwrap(), 3);
            });
            assert!(a.close_socket());
            drop(donor);
            let reused = (0..64)
                .map(|_| std::os::unix::net::UnixDatagram::pair().unwrap())
                .find(|(s, t)| s.as_raw_fd() == fd || t.as_raw_fd() == fd)
                .expect("a new socket reuses the closed descriptor number");
            let b_ref = publish_nodup(&reg, fd);
            assert!(
                reg.get_socket(b_ref.id())
                    .unwrap()
                    .register_select(read_select(2))
            );
            (b_ref, reused)
        };
        sync_reactor(&reg);
        sync_reactor(&reg);
        assert_eq!(fired_selects(&notes), []);
        drop((b_ref, idle_ref));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn owned_socket_and_nodup_wrapper_share_one_watch_so_one_datagram_fires_once() {
        // The first select message drains the datagram and selects again, as a
        // receiver would; a second sample of the same datagram would fire it.
        let rearm: Arc<std::sync::OnceLock<(Arc<CoreSocketResource>, Socket)>> = Arc::default();
        let on_note = Arc::clone(&rearm);
        let (reg, notes) = recording_registry(move |note| {
            if let CoreSocketNotification::Select { select_ref: 2, .. } = note
                && let Some((b, sock)) = on_note.get()
            {
                assert_eq!(
                    sock.recv(&mut [std::mem::MaybeUninit::new(0u8); 8])
                        .unwrap(),
                    3
                );
                assert!(b.register_select(read_select(3)));
            }
        });
        let (owned, peer) = std::os::unix::net::UnixDatagram::pair().unwrap();
        let drain = Socket::from(std::os::fd::OwnedFd::from(owned.try_clone().unwrap()));
        let a_ref = reg.insert_socket(
            Socket::from(std::os::fd::OwnedFd::from(owned)),
            libc::AF_UNIX,
            libc::SOCK_DGRAM,
            0,
            RawWord::NIL,
        );
        let a = reg.get_socket(a_ref.id()).unwrap();
        let b_ref = publish_nodup(&reg, a.raw_fd());
        let b = reg.get_socket(b_ref.id()).unwrap();
        assert!(rearm.set((Arc::clone(&b), drain)).is_ok());

        // One pass sees changes on both handles: `B` (polled through the
        // original descriptor) selected and cancelled, and `A` (polled through
        // its own duplicate) selected. While the reactor applies `A`'s select,
        // `B` takes the socket. Only one of the two descriptors may stay
        // watched.
        {
            let pass = reg.test_hooks.pass.gate.lock().unwrap();
            assert!(b.register_select(read_select(0)));
            assert!(reg.cancel_select(b_ref.id(), 0));
            assert!(a.register_select(read_select(1)));
            let _apply = park_reactor_at(&reg.test_hooks.apply, || drop(pass));
            assert!(b.register_select(read_select(2)));
            assert_eq!(peer.send(b"pkt").unwrap(), 3);
        }
        sync_reactor(&reg);
        sync_reactor(&reg);
        assert_eq!(fired_selects(&notes), [(b_ref.id(), 2)]);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn poll_failure_aborts_only_the_current_owners_waits() {
        let (reg, notes) = recording_registry(|_| {});
        let (donor, _peer) = std::os::unix::net::UnixDatagram::pair().unwrap();
        let a_ref = publish_nodup(&reg, donor.as_raw_fd());
        let b_ref = publish_nodup(&reg, donor.as_raw_fd());
        let a = reg.get_socket(a_ref.id()).unwrap();
        let b = reg.get_socket(b_ref.id()).unwrap();

        // The reactor's wait fails; `B`'s select stole `A`'s, so only `B` has a
        // wait to abort.
        assert!(a.register_select(read_select(1)));
        assert!(b.register_select(read_select(2)));
        reg.test_hooks.fail_next_wait.store(true, Ordering::SeqCst);
        reg.wake_reactor();
        let aborted = || -> Vec<_> {
            notes
                .lock()
                .unwrap()
                .iter()
                .filter_map(|n| match n {
                    CoreSocketNotification::Abort {
                        sock,
                        select_ref,
                        reason,
                        ..
                    } => Some((*sock, *select_ref, *reason)),
                    _ => None,
                })
                .collect()
        };
        wait_until("the wait failure's aborts", || !aborted().is_empty());
        assert_eq!(aborted(), [(b_ref.id(), 2, "einval")]);
        assert!(reg.armed.ids().is_empty());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn cancelling_a_superseded_select_drops_the_newer_one() {
        let (reg, notes) = recording_registry(|_| {});
        let (donor, peer) = std::os::unix::net::UnixDatagram::pair().unwrap();
        let a_ref = publish_nodup(&reg, donor.as_raw_fd());
        let b_ref = publish_nodup(&reg, donor.as_raw_fd());
        let a = reg.get_socket(a_ref.id()).unwrap();
        let b = reg.get_socket(b_ref.id()).unwrap();

        // `B`'s select steals `A`'s. Cancelling `A`'s takes the descriptor
        // back (OTP's `enif_select(CANCEL)` steals too), so `B`'s select is
        // gone as well, and `A`'s was no longer pending to cancel.
        assert!(a.register_select(read_select(1)));
        assert!(b.register_select(read_select(2)));
        sync_reactor(&reg);
        assert!(!reg.cancel_select(a_ref.id(), 1));
        assert_eq!(peer.send(b"pkt").unwrap(), 3);
        sync_reactor(&reg);
        sync_reactor(&reg);
        assert_eq!(fired_selects(&notes), []);
        assert!(reg.armed.ids().is_empty());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn closing_a_superseded_handle_drops_the_newer_select() {
        let (reg, notes) = recording_registry(|_| {});
        let (donor, peer) = std::os::unix::net::UnixDatagram::pair().unwrap();
        let a_ref = publish_nodup(&reg, donor.as_raw_fd());
        let b_ref = publish_nodup(&reg, donor.as_raw_fd());
        let a = reg.get_socket(a_ref.id()).unwrap();
        let b = reg.get_socket(b_ref.id()).unwrap();

        // Closing `A`, which selected, takes the descriptor from `B` as OTP's
        // `enif_select(STOP)` does, so `B`'s select never fires.
        assert!(a.register_select(read_select(1)));
        assert!(b.register_select(read_select(2)));
        sync_reactor(&reg);
        drop(a);
        assert!(reg.retire_socket(a_ref.id()));
        assert_eq!(peer.send(b"pkt").unwrap(), 3);
        sync_reactor(&reg);
        sync_reactor(&reg);
        assert_eq!(fired_selects(&notes), []);
        assert!(reg.armed.ids().is_empty());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn invalid_watch_wakes_only_the_current_owner() {
        let (reg, notes) = recording_registry(|_| {});
        let (donor, _peer) = std::os::unix::net::UnixDatagram::pair().unwrap();
        let a_ref = publish_nodup(&reg, donor.as_raw_fd());
        let b_ref = publish_nodup(&reg, donor.as_raw_fd());
        let a = reg.get_socket(a_ref.id()).unwrap();
        let b = reg.get_socket(b_ref.id()).unwrap();

        // The reactor has taken `A`'s select to install its watch when `B`
        // selects and the socket closes. `A`'s watch then fails, but `B`'s
        // select stole `A`'s: only `B` is woken to see the closed descriptor.
        {
            let pass = reg.test_hooks.pass.gate.lock().unwrap();
            assert!(a.register_select(read_select(1)));
            let _apply = park_reactor_at(&reg.test_hooks.apply, || {
                drop(pass);
                reg.wake_reactor();
            });
            assert!(b.register_select(read_select(2)));
            drop(donor);
        }
        sync_reactor(&reg);
        sync_reactor(&reg);
        assert_eq!(fired_selects(&notes), [(b_ref.id(), 2)]);
    }

    /// A connected datagram pair whose first socket takes descriptor number
    /// `fd`, which must be free; the second is its peer. Pairs tried first
    /// stay open until a match, so they cannot recycle lower free numbers.
    #[cfg(target_os = "linux")]
    fn datagram_pair_reusing(
        fd: i32,
    ) -> (
        std::os::unix::net::UnixDatagram,
        std::os::unix::net::UnixDatagram,
    ) {
        let mut tried = Vec::new();
        for _ in 0..64 {
            let (s, t) = std::os::unix::net::UnixDatagram::pair().unwrap();
            if s.as_raw_fd() == fd {
                return (s, t);
            }
            if t.as_raw_fd() == fd {
                return (t, s);
            }
            tried.push((s, t));
        }
        panic!("no new socket reused descriptor number {fd}");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_repeated_close_leaves_another_handles_select_armed() {
        let (reg, notes) = recording_registry(|_| {});
        let (donor, peer) = std::os::unix::net::UnixDatagram::pair().unwrap();
        let a_ref = publish_nodup(&reg, donor.as_raw_fd());
        let b_ref = publish_nodup(&reg, donor.as_raw_fd());
        let a = reg.get_socket(a_ref.id()).unwrap();
        let b = reg.get_socket(b_ref.id()).unwrap();

        // `A`, which selected, closes; `B` then selects. A second close that
        // still holds `A` finds it already closed and stops nothing (OTP
        // checks `IS_OPEN` before `enif_select(STOP)`), so `B` stays armed.
        assert!(a.register_select(read_select(1)));
        sync_reactor(&reg);
        assert!(reg.retire_socket(a_ref.id()));
        assert!(b.register_select(read_select(2)));
        sync_reactor(&reg);
        assert!(!a.close_socket());
        assert_eq!(peer.send(b"pkt").unwrap(), 3);
        sync_reactor(&reg);
        sync_reactor(&reg);
        assert_eq!(fired_selects(&notes), [(b_ref.id(), 2)]);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_dead_unowned_watch_does_not_evict_the_socket_reusing_its_number() {
        // The reactor applies the two handles' selects in the dirty set's
        // arbitrary order; repeating the case covers both orders.
        for _ in 0..16 {
            let (reg, notes) = recording_registry(|_| {});
            let (donor, _peer) = std::os::unix::net::UnixDatagram::pair().unwrap();
            let fd = donor.as_raw_fd();
            let a_ref = publish_nodup(&reg, fd);
            let a = reg.get_socket(a_ref.id()).unwrap();

            // `A` selects while its socket is open, but before the reactor
            // applies that, the socket closes, a new empty socket takes its
            // descriptor number, and a handle `B` on that socket selects.
            let (b_ref, reused) = {
                let _pass = reg.test_hooks.pass.gate.lock().unwrap();
                assert!(a.register_select(read_select(1)));
                drop(donor);
                let reused = datagram_pair_reusing(fd);
                let b_ref = publish_nodup(&reg, fd);
                assert!(
                    reg.get_socket(b_ref.id())
                        .unwrap()
                        .register_select(read_select(2))
                );
                (b_ref, reused)
            };
            let b_fired = || {
                fired_selects(&notes)
                    .into_iter()
                    .filter(|&(sock, _)| sock == b_ref.id())
                    .collect::<Vec<_>>()
            };
            sync_reactor(&reg);
            sync_reactor(&reg);
            // `B`'s empty socket is not ready, and `B` stays watched.
            assert_eq!(b_fired(), []);
            assert_eq!(reused.1.send(b"pkt").unwrap(), 3);
            sync_reactor(&reg);
            sync_reactor(&reg);
            assert_eq!(b_fired(), [(b_ref.id(), 2)]);
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_delayed_open_does_not_publish_a_stale_identity_over_a_newer_lifetime() {
        let (reg, notes) = recording_registry(|_| {});
        let (donor, _donor_peer) = std::os::unix::net::UnixDatagram::pair().unwrap();
        let fd = donor.as_raw_fd();

        // Wrapper `A`'s open is held just after it probes its descriptor.
        // Meanwhile the donor closes, the number goes to a new empty socket,
        // and wrapper `B` on that socket selects and is watched.
        let (b_ref, c_ref, reused) = {
            let open_pause = Arc::clone(&reg.armed.open_pause);
            let gate = open_pause.gate.lock().unwrap();
            reg.armed
                .hold_next_open
                .store(OPEN_AFTER_PROBE, Ordering::SeqCst);
            let (b_ref, reused, c_ref) = std::thread::scope(|scope| {
                let opener = scope.spawn(|| publish_nodup(&reg, fd));
                wait_until("the open to pause", || {
                    open_pause.arrivals.load(Ordering::SeqCst) > 0
                });
                drop(donor);
                let reused = datagram_pair_reusing(fd);
                let b_ref = publish_nodup(&reg, fd);
                assert!(
                    reg.get_socket(b_ref.id())
                        .unwrap()
                        .register_select(read_select(2))
                );
                sync_reactor(&reg);
                drop(gate);
                let _a_ref = opener.join().unwrap();
                // `A` saw the donor, so its stale probe was repeated: `A`
                // probed twice and `B` once.
                assert_eq!(reg.armed.probes.load(Ordering::SeqCst), 3);
                // `A` stays idle. `C` joins `B`'s live descriptor and selects.
                let c_ref = publish_nodup(&reg, fd);
                assert!(
                    reg.get_socket(c_ref.id())
                        .unwrap()
                        .register_select(read_select(3))
                );
                (b_ref, reused, c_ref)
            });
            (b_ref, c_ref, reused)
        };
        sync_reactor(&reg);
        sync_reactor(&reg);
        // The empty socket is not ready, so nothing fires for `B` or `C`.
        assert_eq!(fired_selects(&notes), []);
        assert_eq!(reused.1.send(b"pkt").unwrap(), 3);
        sync_reactor(&reg);
        sync_reactor(&reg);
        // `C`'s select took the descriptor over from `B`, which never fires.
        assert!(
            fired_selects(&notes)
                .iter()
                .all(|&(sock, _)| sock != b_ref.id())
        );
        let _ = c_ref;
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn an_open_probing_its_descriptor_does_not_hold_up_another_sockets_readiness() {
        let (reg, notes) = recording_registry(|_| {});
        let (b_sock, b_peer) = std::os::unix::net::UnixDatagram::pair().unwrap();
        let b_ref = publish_nodup(&reg, b_sock.as_raw_fd());
        assert!(
            reg.get_socket(b_ref.id())
                .unwrap()
                .register_select(read_select(2))
        );
        sync_reactor(&reg);

        // While an open is held at its descriptor probe (which can block on
        // some filesystems), the reactor still delivers `B`'s readiness.
        let (a_sock, _a_peer) = std::os::unix::net::UnixDatagram::pair().unwrap();
        let open_pause = Arc::clone(&reg.armed.open_pause);
        let gate = open_pause.gate.lock().unwrap();
        reg.armed
            .hold_next_open
            .store(OPEN_BEFORE_PROBE, Ordering::SeqCst);
        std::thread::scope(|scope| {
            let opener = scope.spawn(|| publish_nodup(&reg, a_sock.as_raw_fd()));
            wait_until("the open to pause", || {
                open_pause.arrivals.load(Ordering::SeqCst) > 0
            });
            assert_eq!(b_peer.send(b"pkt").unwrap(), 3);
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
            while fired_selects(&notes) != [(b_ref.id(), 2)] && std::time::Instant::now() < deadline
            {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            // Release the open before asserting, so a failure cannot hang.
            let delivered_while_held = fired_selects(&notes) == [(b_ref.id(), 2)];
            drop(gate);
            opener.join().unwrap();
            assert!(delivered_while_held, "B's readiness waited for the open");
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn an_unrelated_open_does_not_make_a_held_open_probe_again() {
        let (reg, _notes) = recording_registry(|_| {});
        let (a_sock, _a_peer) = std::os::unix::net::UnixDatagram::pair().unwrap();
        let (other, _other_peer) = std::os::unix::net::UnixDatagram::pair().unwrap();
        let open_pause = Arc::clone(&reg.armed.open_pause);
        let gate = open_pause.gate.lock().unwrap();
        reg.armed
            .hold_next_open
            .store(OPEN_AFTER_PROBE, Ordering::SeqCst);
        std::thread::scope(|scope| {
            let opener = scope.spawn(|| publish_nodup(&reg, a_sock.as_raw_fd()));
            wait_until("the open to pause", || {
                open_pause.arrivals.load(Ordering::SeqCst) > 0
            });
            // An open of another descriptor starts its own lifetime while
            // `A` holds its probe result, which does not change `A`'s.
            let _other_ref = publish_nodup(&reg, other.as_raw_fd());
            drop(gate);
            opener.join().unwrap();
        });
        assert_eq!(reg.armed.probes.load(Ordering::SeqCst), 2);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_duplicated_file_that_is_not_a_socket_is_admitted_without_a_probe() {
        let (reg, _notes) = recording_registry(|_| {});
        let init = || CoreSocketInit {
            domain: libc::AF_UNIX,
            socktype: libc::SOCK_DGRAM,
            protocol: 0,
            owner_pid: RawWord::NIL,
            from_fd: None,
            otp_opts: CoreSocketOtpOpts::default(),
            connected: false,
        };
        let file = std::fs::File::open("/dev/null").unwrap();
        let backing = CoreSocketBacking::Owned(Socket::from(std::os::fd::OwnedFd::from(file)));
        reg.insert_socket_with_init(backing, init()).unwrap();
        assert_eq!(reg.armed.probes.load(Ordering::SeqCst), 0);

        // A duplicated socket is probed, so wrappers can join its lifetime.
        let (sock, _peer) = std::os::unix::net::UnixDatagram::pair().unwrap();
        let backing = CoreSocketBacking::Owned(Socket::from(std::os::fd::OwnedFd::from(sock)));
        reg.insert_socket_with_init(backing, init()).unwrap();
        assert_eq!(reg.armed.probes.load(Ordering::SeqCst), 1);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn borrowed_socket_open_refuses_an_ambiguous_identity() {
        let (reg, _notes) = recording_registry(|_| {});
        reg.armed.lock().ambiguous_identity = true;
        let (donor, _peer) = std::os::unix::net::UnixDatagram::pair().unwrap();
        let fd = donor.as_raw_fd();
        assert_eq!(
            try_publish_nodup(&reg, fd)
                .err()
                .and_then(|e| e.raw_os_error()),
            Some(libc::ENOTSUP)
        );
        assert_eq!(reg.armed.lock().lifetime_generation(fd), None);
        assert!(reg.armed.ids().is_empty());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn fd_custody_refuses_to_receive_on_a_reused_donor() {
        let reg = Arc::new(CoreSocketRegistry::new());
        let (donor, _peer) = std::os::unix::net::UnixDatagram::pair().unwrap();
        let mut donor = std::os::fd::OwnedFd::from(donor);
        let cold = publish_nodup(&reg, donor.as_raw_fd());
        let res = reg.get_socket(cold.id()).unwrap();
        let (other, peer) = std::os::unix::net::UnixDatagram::pair().unwrap();
        rustix::io::dup2(&other, &mut donor).unwrap();
        peer.send(b"x").unwrap();

        let received = res.with_fd(|fd| {
            crate::net::raw_sockopt::recvmsg_ordinal(fd, &mut [0], 0, libc::MSG_DONTWAIT)
        });
        assert_eq!(
            received.unwrap().err().unwrap().raw_os_error(),
            Some(libc::EBADF)
        );
        let mut byte = [0];
        other.set_nonblocking(true).unwrap();
        assert_eq!(other.recv(&mut byte).unwrap(), 1);
        assert_eq!(&byte, b"x");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_closed_donor_number_is_reported_but_never_used_for_io() {
        let (reg, _notes) = recording_registry(|_| {});
        let donor = std::fs::File::open("/dev/null").unwrap();
        let fd = donor.as_raw_fd();
        drop(donor);

        let handle = publish_nodup(&reg, fd);
        let res = reg.get_socket(handle.id()).unwrap();
        let (_reused, _peer) = datagram_pair_reusing(fd);
        assert_eq!(res.raw_fd(), fd);
        assert_eq!(res.inner.lock().unwrap().as_ref().unwrap().as_raw_fd(), -1);
        assert!(!res.has_valid_poll_target());
        assert_eq!(reg.armed.lock().lifetime_generation(fd), None);
    }

    #[cfg(all(unix, not(target_os = "linux")))]
    #[test]
    fn closing_a_socket_from_its_readiness_notification_closes_it_at_once() {
        use std::io::Read as _;
        let reg = Arc::new(CoreSocketRegistry::new());
        let (stream, peer) = std::os::unix::net::UnixStream::pair().unwrap();
        peer.set_read_timeout(Some(std::time::Duration::from_secs(2)))
            .unwrap();
        let peer = Arc::new(peer);
        let seen: Arc<Mutex<Option<io::Result<usize>>>> = Arc::default();
        let weak = Arc::downgrade(&reg);
        let (sink_peer, sink_seen) = (Arc::clone(&peer), Arc::clone(&seen));
        // The notification closes the socket and waits for its peer to see
        // the close, on the reactor's own thread.
        reg.set_notification_sink(Some(Arc::new(move |note| {
            if let CoreSocketNotification::Select { sock, .. } = note
                && let Some(reg) = weak.upgrade()
            {
                assert!(reg.retire_socket(sock));
                let read = (&*sink_peer).read(&mut [0u8; 8]);
                *sink_seen.lock().unwrap() = Some(read);
            }
        })));
        reg.ensure_reactor().unwrap();
        let s_ref = reg.insert_socket(
            Socket::from(std::os::fd::OwnedFd::from(stream)),
            libc::AF_UNIX,
            libc::SOCK_STREAM,
            0,
            RawWord::NIL,
        );
        assert!(
            reg.get_socket(s_ref.id())
                .unwrap()
                .register_select(CorePendingSelect {
                    caller_pid: RawWord::small(1),
                    interest: CoreIoInterest::Read,
                    select_ref: 1,
                })
        );
        reg.wake_reactor();
        peer.shutdown(std::net::Shutdown::Write).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while seen.lock().unwrap().is_none() {
            assert!(
                std::time::Instant::now() < deadline,
                "timed out waiting for the notification"
            );
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        let read = seen.lock().unwrap().take().unwrap();
        assert_eq!(read.unwrap(), 0, "the peer sees the close as end of file");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn nodup_inode_check_rejects_recycled_pipe_before_first_add_and_on_rearm_and_wakes_waiter() {
        let atoms = AtomTable::with_bootstrap();
        let ets = EtsRegistry::new();
        let reg = Arc::new(CoreSocketRegistry::new());
        let notes: Arc<Mutex<Vec<CoreSocketNotification>>> = Arc::new(Mutex::new(Vec::new()));
        let notes_sink = Arc::clone(&notes);
        reg.set_notification_sink(Some(Arc::new(move |note| {
            notes_sink.lock().unwrap().push(note);
        })));
        reg.ensure_reactor().unwrap();
        let sub: Arc<dyn core::any::Any + Send + Sync> = reg.clone();
        let mut owner = RegionOwner::with_capacity(8192, 256);

        owner
            .with_bif_ctx(|ctx| {
                ctx.set_subsystems(None, Some(Arc::clone(&sub)));
                let mut env = CoreBifEnv::with_defaults(ctx, RawWord::small(1), &atoms, &ets);

                let nodup_opts = alloc_map_from_raw_pairs(
                    env.ctx,
                    &[(
                        RawWord::atom(atoms.intern("dup")),
                        RawWord::atom(ATOM_FALSE),
                    )],
                );
                let nodup_v = env.ctx.brand_raw(nodup_opts);

                // Case A: close + `pipe()` reuse BEFORE first reactor `EPOLL_CTL_ADD`.
                let (donor1, _peer1) = rustix::net::socketpair(
                    rustix::net::AddressFamily::UNIX,
                    rustix::net::SocketType::STREAM,
                    rustix::net::SocketFlags::CLOEXEC,
                    None,
                )
                .expect("pair 1");
                let donor1_fd = donor1.as_raw_fd();
                let fd1_v = env.ctx.brand_raw(RawWord::small(i64::from(donor1_fd)));
                let opened1 = cbif_prim_socket_nif_open_2(&mut env, &[fd1_v, nodup_v])
                    .into_result()
                    .expect("open 1");
                let s1_w = read_tuple(&env.ctx.heap, opened1.raw(BIF_RAW)).unwrap()[1];
                let s1_id = extract_socket_handle(env.ctx, &atoms, s1_w).unwrap();
                let s1_res = reg.get_socket(s1_id).unwrap();

                // Arm waiter `301` while `donor1` is still open, then close `donor1` and
                // replace `donor1_fd` with a readable `pipe()` BEFORE waking the reactor.
                assert!(s1_res.register_select(CorePendingSelect {
                    caller_pid: RawWord::small(1),
                    interest: CoreIoInterest::Read,
                    select_ref: 301,
                }));
                drop(donor1);
                let (p1_rx, p1_tx) = occupy_fd_with_pipe(donor1_fd);
                assert_eq!(rustix::io::write(&p1_tx, b"pipe-before-first-add"), Ok(21));

                notes.lock().unwrap().clear();
                reg.wake_reactor();
                let dl1 = std::time::Instant::now() + std::time::Duration::from_secs(2);
                // The wakeup is emitted after the select is disarmed.
                let woken = || {
                    notes
                        .lock()
                        .unwrap()
                        .iter()
                        .filter(|n| {
                            matches!(
                                n,
                                CoreSocketNotification::Select {
                                    sock,
                                    select_ref: 301,
                                    ..
                                } if *sock == s1_id
                            )
                        })
                        .count()
                };
                while (reg.armed.ids().contains(&s1_id) || woken() == 0)
                    && std::time::Instant::now() < dl1
                {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                assert!(!reg.armed.ids().contains(&s1_id));
                assert_eq!(
                    woken(),
                    1,
                    "waiter 301 must wake once so caller retries and fails instead of hanging"
                );
                // Confirm the readable pipe was NOT attached to `epfd` (0 wakeups while idle).
                std::thread::sleep(std::time::Duration::from_millis(20));
                let w_before = reg.reactor_poll_wakeups.load(Ordering::Acquire);
                std::thread::sleep(std::time::Duration::from_millis(60));
                assert_eq!(reg.reactor_poll_wakeups.load(Ordering::Acquire), w_before);

                // Subsequent `nif_recv_4` on `s1` must fail immediately (never return `select`).
                let s1_v = env.ctx.brand_raw(s1_w);
                let zero_v = env.ctx.brand_raw(RawWord::small(0));
                let raw_retry = env.ctx.heap.alloc_local_ref(302);
                let ref_retry = env.ctx.brand_raw(raw_retry);
                let retry_ret =
                    cbif_prim_socket_nif_recv_4(&mut env, &[s1_v, zero_v, zero_v, ref_retry])
                        .into_result()
                        .expect("retry on recycled pipe");
                assert_ne!(
                    retry_ret.raw(BIF_RAW),
                    RawWord::atom(atoms.intern("select"))
                );
                let _ = cbif_prim_socket_nif_close_1(&mut env, &[s1_v]);
                drop((p1_rx, p1_tx));

                // Case B: close + `pipe()` reuse BETWEEN deselection and rearming.
                let (donor2, _peer2) = rustix::net::socketpair(
                    rustix::net::AddressFamily::UNIX,
                    rustix::net::SocketType::STREAM,
                    rustix::net::SocketFlags::CLOEXEC,
                    None,
                )
                .expect("pair 2");
                let donor2_fd = donor2.as_raw_fd();
                let fd2_v = env.ctx.brand_raw(RawWord::small(i64::from(donor2_fd)));
                let opened2 = cbif_prim_socket_nif_open_2(&mut env, &[fd2_v, nodup_v])
                    .into_result()
                    .expect("open 2");
                let s2_w = read_tuple(&env.ctx.heap, opened2.raw(BIF_RAW)).unwrap()[1];
                let s2_id = extract_socket_handle(env.ctx, &atoms, s2_w).unwrap();
                let s2_res = reg.get_socket(s2_id).unwrap();
                let s2_v = env.ctx.brand_raw(s2_w);

                // First select registers `donor2_fd` in `epfd`, then `cancel_select` removes it.
                let raw_first = env.ctx.heap.alloc_local_ref(401);
                let ref_first = env.ctx.brand_raw(raw_first);
                assert_eq!(
                    cbif_prim_socket_nif_recv_4(&mut env, &[s2_v, zero_v, zero_v, ref_first])
                        .into_result()
                        .unwrap()
                        .raw(BIF_RAW),
                    RawWord::atom(atoms.intern("select"))
                );
                std::thread::sleep(std::time::Duration::from_millis(25));
                assert!(reg.cancel_select(s2_id, 401));
                std::thread::sleep(std::time::Duration::from_millis(25));

                // Rearm waiter `402` while `donor2` is open, then close `donor2` and reuse
                // `donor2_fd` for a readable `pipe()` BEFORE waking the reactor.
                assert!(s2_res.register_select(CorePendingSelect {
                    caller_pid: RawWord::small(1),
                    interest: CoreIoInterest::Read,
                    select_ref: 402,
                }));
                drop(donor2);
                let (p2_rx, p2_tx) = occupy_fd_with_pipe(donor2_fd);
                assert_eq!(rustix::io::write(&p2_tx, b"pipe-between-rearm"), Ok(18));

                notes.lock().unwrap().clear();
                reg.wake_reactor();
                let dl2 = std::time::Instant::now() + std::time::Duration::from_secs(2);
                // The wakeup is emitted after the select is disarmed.
                let woken = || {
                    notes
                        .lock()
                        .unwrap()
                        .iter()
                        .filter(|n| {
                            matches!(
                                n,
                                CoreSocketNotification::Select {
                                    sock,
                                    select_ref: 402,
                                    ..
                                } if *sock == s2_id
                            )
                        })
                        .count()
                };
                while (reg.armed.ids().contains(&s2_id) || woken() == 0)
                    && std::time::Instant::now() < dl2
                {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                assert!(!reg.armed.ids().contains(&s2_id));
                assert_eq!(
                    woken(),
                    1,
                    "waiter 402 must wake once when rearmed donor fails inode verification"
                );
                std::thread::sleep(std::time::Duration::from_millis(20));
                let w2_before = reg.reactor_poll_wakeups.load(Ordering::Acquire);
                std::thread::sleep(std::time::Duration::from_millis(60));
                assert_eq!(reg.reactor_poll_wakeups.load(Ordering::Acquire), w2_before);

                let _ = cbif_prim_socket_nif_close_1(&mut env, &[s2_v]);
                drop((p2_rx, p2_tx));
            })
            .unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn owned_socket_and_nodup_wrapper_transfer_selection_ownership_both_ways() {
        let atoms = AtomTable::with_bootstrap();
        let ets = EtsRegistry::new();
        let reg = Arc::new(CoreSocketRegistry::new());
        let notes: Arc<Mutex<Vec<CoreSocketNotification>>> = Arc::new(Mutex::new(Vec::new()));
        let notes_sink = Arc::clone(&notes);
        reg.set_notification_sink(Some(Arc::new(move |note| {
            notes_sink.lock().unwrap().push(note);
        })));
        reg.ensure_reactor().unwrap();
        let sub: Arc<dyn core::any::Any + Send + Sync> = reg.clone();
        let mut owner = RegionOwner::with_capacity(8192, 256);

        owner
            .with_bif_ctx(|ctx| {
                ctx.set_subsystems(None, Some(Arc::clone(&sub)));
                let mut env = CoreBifEnv::with_defaults(ctx, RawWord::small(1), &atoms, &ets);

                // Create an `Owned` UDP socket via `nif_open/4`, bind it to loopback, and
                // wrap its underlying `raw_fd` with `socket:open(Fd, #{dup => false})`.
                let d_v = env.ctx.brand_raw(RawWord::atom(atoms.intern("inet")));
                let t_v = env.ctx.brand_raw(RawWord::atom(atoms.intern("dgram")));
                let p_v = env
                    .ctx
                    .brand_raw(RawWord::small(i64::from(libc::IPPROTO_UDP)));
                let empty_opts = alloc_map_from_raw_pairs(env.ctx, &[]);
                let empty_v = env.ctx.brand_raw(empty_opts);
                let opened_orig = cbif_prim_socket_nif_open_4(&mut env, &[d_v, t_v, p_v, empty_v])
                    .into_result()
                    .expect("open owned udp");
                let orig_w = read_tuple(&env.ctx.heap, opened_orig.raw(BIF_RAW)).unwrap()[1];
                let orig_id = extract_socket_handle(env.ctx, &atoms, orig_w).expect("orig id");
                let orig_res = reg.get_socket(orig_id).expect("orig res");
                let orig_fd = orig_res.raw_fd();
                let orig_v = env.ctx.brand_raw(orig_w);

                let sender =
                    std::net::UdpSocket::bind("127.0.0.1:0").expect("bind external udp sender");
                let loopback: std::net::SocketAddr = "127.0.0.1:0".parse().unwrap();
                {
                    let g = orig_res.inner.lock().unwrap();
                    g.as_ref()
                        .unwrap()
                        .bind(&socket2::SockAddr::from(loopback))
                        .expect("bind orig");
                }
                let dest_addr = {
                    let g = orig_res.inner.lock().unwrap();
                    g.as_ref()
                        .unwrap()
                        .local_addr()
                        .unwrap()
                        .as_socket()
                        .unwrap()
                };

                let nodup_opts = alloc_map_from_raw_pairs(
                    env.ctx,
                    &[(
                        RawWord::atom(atoms.intern("dup")),
                        RawWord::atom(ATOM_FALSE),
                    )],
                );
                let fd_v = env.ctx.brand_raw(RawWord::small(i64::from(orig_fd)));
                let nodup_v = env.ctx.brand_raw(nodup_opts);
                let opened_wrap = cbif_prim_socket_nif_open_2(&mut env, &[fd_v, nodup_v])
                    .into_result()
                    .expect("open nodup wrapper");
                let wrap_w = read_tuple(&env.ctx.heap, opened_wrap.raw(BIF_RAW)).unwrap()[1];
                let wrap_id = extract_socket_handle(env.ctx, &atoms, wrap_w).expect("wrap id");
                let wrap_v = env.ctx.brand_raw(wrap_w);

                // 1. `Orig` selects first (`601`), `Wrap` (`dup => false`) selects second (`602`).
                //    `Wrap` must steal control of `orig_fd` so ONLY `Wrap` receives readiness.
                let zero_v = env.ctx.brand_raw(RawWord::small(0));
                let raw_601 = env.ctx.heap.alloc_local_ref(601);
                let raw_602 = env.ctx.heap.alloc_local_ref(602);
                let ref_601 = env.ctx.brand_raw(raw_601);
                let ref_602 = env.ctx.brand_raw(raw_602);
                assert_eq!(
                    cbif_prim_socket_nif_recv_4(&mut env, &[orig_v, zero_v, zero_v, ref_601])
                        .into_result()
                        .unwrap()
                        .raw(BIF_RAW),
                    RawWord::atom(atoms.intern("select"))
                );
                assert_eq!(
                    cbif_prim_socket_nif_recv_4(&mut env, &[wrap_v, zero_v, zero_v, ref_602])
                        .into_result()
                        .unwrap()
                        .raw(BIF_RAW),
                    RawWord::atom(atoms.intern("select"))
                );
                std::thread::sleep(std::time::Duration::from_millis(20));

                notes.lock().unwrap().clear();
                sender.send_to(b"one", dest_addr).expect("send one");
                let dl1 = std::time::Instant::now() + std::time::Duration::from_secs(2);
                while notes.lock().unwrap().is_empty() && std::time::Instant::now() < dl1 {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
                {
                    let got = notes.lock().unwrap();
                    assert_eq!(
                        got.len(),
                        1,
                        "expected single readiness winner, got {got:?}"
                    );
                    assert!(matches!(
                        got[0],
                        CoreSocketNotification::Select {
                            sock,
                            select_ref: 602,
                            ..
                        } if sock == wrap_id
                    ));
                }
                let _ = cbif_prim_socket_nif_recv_4(&mut env, &[wrap_v, zero_v, zero_v, ref_602]);
                let _ = reg.cancel_select(orig_id, 601);

                // 2. Reverse order: `Wrap` selects first (`603`), `Orig` selects second (`604`).
                //    `Orig` must reclaim control so ONLY `Orig` receives readiness.
                let raw_603 = env.ctx.heap.alloc_local_ref(603);
                let raw_604 = env.ctx.heap.alloc_local_ref(604);
                let ref_603 = env.ctx.brand_raw(raw_603);
                let ref_604 = env.ctx.brand_raw(raw_604);
                assert_eq!(
                    cbif_prim_socket_nif_recv_4(&mut env, &[wrap_v, zero_v, zero_v, ref_603])
                        .into_result()
                        .unwrap()
                        .raw(BIF_RAW),
                    RawWord::atom(atoms.intern("select"))
                );
                assert_eq!(
                    cbif_prim_socket_nif_recv_4(&mut env, &[orig_v, zero_v, zero_v, ref_604])
                        .into_result()
                        .unwrap()
                        .raw(BIF_RAW),
                    RawWord::atom(atoms.intern("select"))
                );
                std::thread::sleep(std::time::Duration::from_millis(20));

                notes.lock().unwrap().clear();
                sender.send_to(b"two", dest_addr).expect("send two");
                let dl2 = std::time::Instant::now() + std::time::Duration::from_secs(2);
                while notes.lock().unwrap().is_empty() && std::time::Instant::now() < dl2 {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
                {
                    let got = notes.lock().unwrap();
                    assert_eq!(
                        got.len(),
                        1,
                        "expected single readiness winner, got {got:?}"
                    );
                    assert!(matches!(
                        got[0],
                        CoreSocketNotification::Select {
                            sock,
                            select_ref: 604,
                            ..
                        } if sock == orig_id
                    ));
                }
                let _ = cbif_prim_socket_nif_recv_4(&mut env, &[orig_v, zero_v, zero_v, ref_604]);
                let _ = reg.cancel_select(wrap_id, 603);

                let _ = cbif_prim_socket_nif_close_1(&mut env, &[wrap_v]);
                let _ = cbif_prim_socket_nif_close_1(&mut env, &[orig_v]);
            })
            .unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn reactor_survives_emfile_poller_rebuild_and_recovers_once_fd_freed() {
        if std::env::var_os("DREAMVM_EMFILE_ISOLATED").is_none() {
            let out = std::process::Command::new(std::env::current_exe().expect("current_exe"))
                .arg("--exact")
                .arg("net::core_inet::tests::reactor_survives_emfile_poller_rebuild_and_recovers_once_fd_freed")
                .arg("--nocapture")
                .env("DREAMVM_EMFILE_ISOLATED", "1")
                .output()
                .expect("spawn isolated EMFILE subprocess");
            assert!(
                out.status.success(),
                "isolated EMFILE test failed:\nstdout:\n{}\nstderr:\n{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            return;
        }

        let atoms = AtomTable::with_bootstrap();
        let ets = EtsRegistry::new();
        let reg = Arc::new(CoreSocketRegistry::new());
        let notes: Arc<Mutex<Vec<CoreSocketNotification>>> = Arc::new(Mutex::new(Vec::new()));
        let notes_sink = Arc::clone(&notes);
        reg.set_notification_sink(Some(Arc::new(move |note| {
            notes_sink.lock().unwrap().push(note);
        })));
        reg.ensure_reactor().unwrap();
        let sub: Arc<dyn core::any::Any + Send + Sync> = reg.clone();
        let mut owner = RegionOwner::with_capacity(8192, 256);

        owner
            .with_bif_ctx(|ctx| {
                ctx.set_subsystems(None, Some(Arc::clone(&sub)));
                let mut env = CoreBifEnv::with_defaults(ctx, RawWord::small(1), &atoms, &ets);

                let (donor, peer) = rustix::net::socketpair(
                    rustix::net::AddressFamily::UNIX,
                    rustix::net::SocketType::STREAM,
                    rustix::net::SocketFlags::CLOEXEC,
                    None,
                )
                .expect("donor pair");
                let kept_dup =
                    rustix::io::fcntl_dupfd_cloexec(&donor, 0).expect("dup donor keeping file_A");
                let donor_fd = donor.as_raw_fd();

                let (live_donor, live_peer) = rustix::net::socketpair(
                    rustix::net::AddressFamily::UNIX,
                    rustix::net::SocketType::STREAM,
                    rustix::net::SocketFlags::CLOEXEC,
                    None,
                )
                .expect("live pair");

                let nodup_opts = alloc_map_from_raw_pairs(
                    env.ctx,
                    &[(
                        RawWord::atom(atoms.intern("dup")),
                        RawWord::atom(ATOM_FALSE),
                    )],
                );
                let nodup_v = env.ctx.brand_raw(nodup_opts);
                let fd_v = env.ctx.brand_raw(RawWord::small(i64::from(donor_fd)));
                let live_fd_v = env
                    .ctx
                    .brand_raw(RawWord::small(i64::from(live_donor.as_raw_fd())));

                let opened = cbif_prim_socket_nif_open_2(&mut env, &[fd_v, nodup_v])
                    .into_result()
                    .unwrap();
                let sock_w = read_tuple(&env.ctx.heap, opened.raw(BIF_RAW)).unwrap()[1];
                let sock_id = extract_socket_handle(env.ctx, &atoms, sock_w).unwrap();
                let sock_v = env.ctx.brand_raw(sock_w);

                let opened_live = cbif_prim_socket_nif_open_2(&mut env, &[live_fd_v, nodup_v])
                    .into_result()
                    .unwrap();
                let live_w = read_tuple(&env.ctx.heap, opened_live.raw(BIF_RAW)).unwrap()[1];
                let live_id = extract_socket_handle(env.ctx, &atoms, live_w).unwrap();
                let live_v = env.ctx.brand_raw(live_w);

                let zero_v = env.ctx.brand_raw(RawWord::small(0));
                let raw_701 = env.ctx.heap.alloc_local_ref(701);
                let ref_701 = env.ctx.brand_raw(raw_701);
                assert_eq!(
                    cbif_prim_socket_nif_recv_4(&mut env, &[sock_v, zero_v, zero_v, ref_701])
                        .into_result()
                        .unwrap()
                        .raw(BIF_RAW),
                    RawWord::atom(atoms.intern("select"))
                );
                std::thread::sleep(std::time::Duration::from_millis(25));

                // Close `donor` (leaving `file_A` alive via `kept_dup`) and recycle `donor_fd`
                // onto a `pipe()` before clamping `RLIMIT_NOFILE`.
                drop(donor);
                let (pipe_rx, pipe_tx) = occupy_fd_with_pipe(donor_fd);

                // Clamp soft `RLIMIT_NOFILE` to `0` so `EpollPoller::new()` fails with real
                // kernel `EMFILE`, then cancel `701` (`EPOLL_CTL_DEL` -> `ENOENT` -> rebuild).
                let clamp =
                    crate::net::raw_sockopt::ScopedSoftNofileClamp::zero().expect("clamp nofile");
                assert_eq!(
                    crate::net::raw_sockopt::EpollPoller::new()
                        .err()
                        .and_then(|e| e.raw_os_error()),
                    Some(libc::EMFILE)
                );
                assert!(reg.cancel_select(sock_id, 701));

                // Make `file_A` readable only once `701` is cancelled. The orphaned `epitem`
                // still carries `sock_id`'s token until the reactor drops the watch, so readiness
                // written earlier can legitimately fire and consume `701` before the cancel.
                assert_eq!(rustix::io::write(&peer, b"readable-orphan"), Ok(15));
                let w_emfile_start = reg.reactor_poll_wakeups.load(Ordering::Acquire);
                std::thread::sleep(std::time::Duration::from_millis(25));
                let w_emfile_end = reg.reactor_poll_wakeups.load(Ordering::Acquire);
                assert!(
                    w_emfile_end.saturating_sub(w_emfile_start) < 60,
                    "orphan backoff must bound wakeups while EMFILE blocks rebuild"
                );

                // Restore `RLIMIT_NOFILE` WITHOUT calling `wake_reactor()`: the reactor must
                // still be alive, complete its deferred `epfd` rebuild automatically, go idle,
                // and deliver readiness on `live_id` afterward.
                drop(clamp);
                std::thread::sleep(std::time::Duration::from_millis(35));
                let w_idle_before = reg.reactor_poll_wakeups.load(Ordering::Acquire);
                std::thread::sleep(std::time::Duration::from_millis(60));
                assert_eq!(
                    reg.reactor_poll_wakeups.load(Ordering::Acquire),
                    w_idle_before,
                    "reactor must finish epfd rebuild after EMFILE clears and stay idle"
                );

                notes.lock().unwrap().clear();
                let raw_702 = env.ctx.heap.alloc_local_ref(702);
                let ref_702 = env.ctx.brand_raw(raw_702);
                assert_eq!(
                    cbif_prim_socket_nif_recv_4(&mut env, &[live_v, zero_v, zero_v, ref_702])
                        .into_result()
                        .unwrap()
                        .raw(BIF_RAW),
                    RawWord::atom(atoms.intern("select"))
                );
                assert_eq!(rustix::io::write(&live_peer, b"alive"), Ok(5));
                let dl = std::time::Instant::now() + std::time::Duration::from_secs(2);
                while notes.lock().unwrap().is_empty() && std::time::Instant::now() < dl {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                assert!(notes.lock().unwrap().iter().any(|n| matches!(
                    n,
                    CoreSocketNotification::Select {
                        sock,
                        select_ref: 702,
                        ..
                    } if *sock == live_id
                )));

                let _ = cbif_prim_socket_nif_close_1(&mut env, &[sock_v]);
                let _ = cbif_prim_socket_nif_close_1(&mut env, &[live_v]);
                drop((pipe_rx, pipe_tx, kept_dup, peer, live_donor, live_peer));
            })
            .unwrap();
    }

    /// Runs `body` with one process's BIF environment over a private socket
    /// registry.
    fn with_socket_env(body: impl FnOnce(&mut CoreBifEnv<'_, '_, '_>, &Arc<CoreSocketRegistry>)) {
        let atoms = AtomTable::with_bootstrap();
        let ets = EtsRegistry::new();
        let reg = Arc::new(CoreSocketRegistry::new());
        let sub: Arc<dyn core::any::Any + Send + Sync> = reg.clone();
        let mut owner = RegionOwner::with_capacity(8192, 256);
        owner
            .with_bif_ctx(|ctx| {
                ctx.set_subsystems(None, Some(Arc::clone(&sub)));
                let mut env = CoreBifEnv::with_defaults(ctx, RawWord::small(1), &atoms, &ets);
                body(&mut env, &reg);
            })
            .unwrap();
    }

    /// Calls BIF `$f` with raw argument words, giving its result term or error.
    macro_rules! nif {
        ($env:expr, $f:ident, [$($arg:expr),* $(,)?]) => {{
            let args = [$($env.ctx.brand_raw($arg)),*];
            $f($env, &args).into_result().map(|v| v.raw(BIF_RAW))
        }};
    }

    fn atom(env: &CoreBifEnv<'_, '_, '_>, name: &str) -> RawWord {
        RawWord::atom(env.meta.atoms.intern(name))
    }

    fn elems(env: &CoreBifEnv<'_, '_, '_>, w: RawWord) -> Vec<RawWord> {
        read_tuple(&env.ctx.heap, w).expect("a tuple").to_vec()
    }

    /// Inserts `sock` as an open socket owned by the calling process and
    /// returns its handle term.
    fn adopt(
        env: &mut CoreBifEnv<'_, '_, '_>,
        reg: &Arc<CoreSocketRegistry>,
        sock: Socket,
        domain: i32,
        socktype: i32,
        protocol: i32,
    ) -> RawWord {
        let cold = reg.insert_socket(sock, domain, socktype, protocol, env.meta.self_pid);
        alloc_socket_handle_word(env.ctx, &cold)
    }

    fn info_counter(env: &mut CoreBifEnv<'_, '_, '_>, sock: RawWord, key: &str) -> i64 {
        let info = nif!(env, cbif_prim_socket_nif_info_1, [sock]).unwrap();
        let counters = map_field(env, info, "counters").expect("counters");
        map_field(env, counters, key)
            .and_then(RawWord::as_small)
            .unwrap_or_else(|| panic!("counter {key}"))
    }

    /// A socket the reactor could never wait on, because no descriptor is
    /// left for its poll duplicate, is refused with the host error rather
    /// than published.
    #[cfg(target_os = "linux")]
    #[test]
    fn open_without_a_descriptor_for_the_reactor_reports_emfile() {
        use rustix::process::{Resource, getrlimit, setrlimit};

        with_socket_env(|env, reg| {
            let sock = Socket::new(socket2::Domain::IPV4, socket2::Type::STREAM, None).unwrap();
            let fd = RawWord::small(i64::from(sock.as_raw_fd()));
            let opts = alloc_map_from_raw_pairs(env.ctx, &[]);
            // Start the reactor while descriptors are still available.
            reg.ensure_reactor().unwrap();

            let limit = getrlimit(Resource::Nofile);
            let mut lowered = limit;
            lowered.current = Some(256);
            setrlimit(Resource::Nofile, lowered).unwrap();
            let mut spare = Vec::new();
            while let Ok(f) = std::fs::File::open("/dev/null") {
                spare.push(f);
            }
            // Room for the adopted duplicate, none for the reactor's.
            spare.pop();
            let opened = nif!(env, cbif_prim_socket_nif_open_2, [fd, opts]);
            drop(spare);
            setrlimit(Resource::Nofile, limit).unwrap();

            let opened = opened.expect("open_2 answers");
            assert_eq!(
                elems(env, opened),
                [atom(env, "error"), atom(env, "emfile")]
            );
            assert_eq!(reg.open_socket_count(), 0);
            assert_eq!(reg.total_opened_count(), 0);
            // The duplicate shares the donor's mode; the refusal left it alone.
            assert!(!is_nonblocking(&sock), "a refused open changed the donor");
        });
    }

    /// When the readiness reactor cannot start, opening a socket reports the
    /// host error instead of publishing a socket nobody will wake, and the
    /// next open starts the reactor.
    #[cfg(target_os = "linux")]
    #[test]
    fn open_reports_a_reactor_that_cannot_start_and_retries_it() {
        use rustix::process::{Resource, getrlimit, setrlimit};

        with_socket_env(|env, reg| {
            let sock = Socket::new(socket2::Domain::IPV4, socket2::Type::STREAM, None).unwrap();
            let fd = RawWord::small(i64::from(sock.as_raw_fd()));
            let nodup =
                alloc_map_from_raw_pairs(env.ctx, &[(atom(env, "dup"), RawWord::atom(ATOM_FALSE))]);

            let limit = getrlimit(Resource::Nofile);
            let mut lowered = limit;
            lowered.current = Some(256);
            setrlimit(Resource::Nofile, lowered).unwrap();
            let mut spare = Vec::new();
            while let Ok(f) = std::fs::File::open("/dev/null") {
                spare.push(f);
            }
            let refused = nif!(env, cbif_prim_socket_nif_open_2, [fd, nodup]);
            drop(spare);
            setrlimit(Resource::Nofile, limit).unwrap();

            let refused = refused.expect("open_2 answers");
            assert_eq!(
                elems(env, refused),
                [atom(env, "error"), atom(env, "emfile")]
            );
            assert!(!reg.waker.is_started());
            assert_eq!(reg.total_opened_count(), 0);
            assert!(!is_nonblocking(&sock), "a refused open changed the donor");

            let opened = nif!(env, cbif_prim_socket_nif_open_2, [fd, nodup]).unwrap();
            assert_eq!(elems(env, opened)[0], RawWord::atom(ATOM_OK));
            assert!(reg.waker.is_started());
            assert!(
                is_nonblocking(&sock),
                "an adopted descriptor is made nonblocking"
            );
        });
    }

    #[cfg(target_os = "linux")]
    fn is_nonblocking(fd: impl std::os::fd::AsFd) -> bool {
        rustix::fs::fcntl_getfl(fd)
            .unwrap()
            .contains(rustix::fs::OFlags::NONBLOCK)
    }

    /// When the reactor thread cannot be spawned, opening a socket reports
    /// the host error and leaves the reactor unstarted, so the next open
    /// starts it.
    #[cfg(target_os = "linux")]
    #[test]
    fn open_reports_a_reactor_thread_that_cannot_spawn_and_retries_it() {
        use rustix::process::{Resource, getrlimit, setrlimit};

        with_socket_env(|env, reg| {
            let sock = Socket::new(socket2::Domain::IPV4, socket2::Type::STREAM, None).unwrap();
            let fd = RawWord::small(i64::from(sock.as_raw_fd()));
            let nodup =
                alloc_map_from_raw_pairs(env.ctx, &[(atom(env, "dup"), RawWord::atom(ATOM_FALSE))]);

            // No new threads for this user while the limit is lowered.
            let limit = getrlimit(Resource::Nproc);
            let mut lowered = limit;
            lowered.current = Some(0);
            setrlimit(Resource::Nproc, lowered).unwrap();
            let refused = nif!(env, cbif_prim_socket_nif_open_2, [fd, nodup]);
            setrlimit(Resource::Nproc, limit).unwrap();

            let refused = refused.expect("open_2 answers");
            assert_eq!(
                elems(env, refused),
                [atom(env, "error"), atom(env, "eagain")]
            );
            assert!(!reg.waker.is_started());
            assert_eq!(reg.total_opened_count(), 0);
            assert!(!is_nonblocking(&sock), "a refused open changed the donor");

            let opened = nif!(env, cbif_prim_socket_nif_open_2, [fd, nodup]).unwrap();
            assert_eq!(elems(env, opened)[0], RawWord::atom(ATOM_OK));
            assert!(reg.waker.is_started());
        });
    }

    /// A failed reactor poll aborts every armed wait with the poll's error
    /// and frees the request queues, so the next wait arms normally.
    #[test]
    fn a_failed_reactor_poll_aborts_every_armed_wait() {
        with_socket_env(|env, reg| {
            let notes: Arc<Mutex<Vec<CoreSocketNotification>>> = Arc::default();
            let sink = Arc::clone(&notes);
            reg.set_notification_sink(Some(Arc::new(move |note| {
                sink.lock().unwrap().push(note);
            })));
            let (a, _b) = std::os::unix::net::UnixStream::pair().unwrap();
            let s = adopt(
                env,
                reg,
                Socket::from(a),
                libc::AF_UNIX,
                libc::SOCK_STREAM,
                0,
            );
            let zero = RawWord::small(0);
            let first = env.ctx.heap.alloc_local_ref(41);
            let waited = nif!(env, cbif_prim_socket_nif_recv_4, [s, zero, zero, first]).unwrap();
            assert_eq!(waited, atom(env, "select"));

            reg.abort_all_waits("einval");

            let aborted: Vec<(u64, &str)> = notes
                .lock()
                .unwrap()
                .iter()
                .filter_map(|n| match n {
                    CoreSocketNotification::Abort {
                        select_ref, reason, ..
                    } => Some((*select_ref, *reason)),
                    _ => None,
                })
                .collect();
            assert_eq!(aborted, [(41, "einval")]);
            assert!(reg.armed.ids().is_empty());

            let second = env.ctx.heap.alloc_local_ref(42);
            let waited = nif!(env, cbif_prim_socket_nif_recv_4, [s, zero, zero, second]).unwrap();
            assert_eq!(waited, atom(env, "select"));
        });
    }

    #[test]
    fn socket_info_counters_track_packet_maxima_failures_and_waits() {
        with_socket_env(|env, reg| {
            let (a, b) = std::os::unix::net::UnixStream::pair().unwrap();
            let a = adopt(
                env,
                reg,
                Socket::from(a),
                libc::AF_UNIX,
                libc::SOCK_STREAM,
                0,
            );
            let b = adopt(
                env,
                reg,
                Socket::from(b),
                libc::AF_UNIX,
                libc::SOCK_STREAM,
                0,
            );
            let zero = RawWord::small(0);
            for (len, ref_id) in [(3, 1), (10, 2), (1, 3)] {
                let data = alloc_binary_raw(&mut env.ctx.heap, &vec![7u8; len]);
                let r = env.ctx.heap.alloc_local_ref(ref_id);
                assert_eq!(
                    nif!(env, cbif_prim_socket_nif_send_4, [a, data, zero, r]),
                    Ok(RawWord::atom(ATOM_OK))
                );
            }
            assert_eq!(info_counter(env, a, "write_byte"), 14);
            assert_eq!(info_counter(env, a, "write_pkg"), 3);
            assert_eq!(info_counter(env, a, "write_pkg_max"), 10);

            for (len, ref_id) in [(3, 4), (11, 5)] {
                let r = env.ctx.heap.alloc_local_ref(ref_id);
                let len = RawWord::small(len);
                let got = nif!(env, cbif_prim_socket_nif_recv_4, [b, len, zero, r]).unwrap();
                assert_eq!(elems(env, got)[0], RawWord::atom(ATOM_OK));
            }
            assert_eq!(info_counter(env, b, "read_byte"), 14);
            assert_eq!(info_counter(env, b, "read_pkg"), 2);
            assert_eq!(info_counter(env, b, "read_pkg_max"), 11);

            // A polling receive that times out with some bytes counts them
            // as a packet.
            let data = alloc_binary_raw(&mut env.ctx.heap, b"abc");
            let r = env.ctx.heap.alloc_local_ref(6);
            assert_eq!(
                nif!(env, cbif_prim_socket_nif_send_4, [a, data, zero, r]),
                Ok(RawWord::atom(ATOM_OK))
            );
            let (five, poll) = (RawWord::small(5), atom(env, "zero"));
            let got = nif!(env, cbif_prim_socket_nif_recv_4, [b, five, zero, poll]).unwrap();
            assert_eq!(elems(env, got)[0], atom(env, "timeout"));
            assert_eq!(info_counter(env, b, "read_byte"), 17);
            assert_eq!(info_counter(env, b, "read_pkg"), 3);
            assert_eq!(info_counter(env, b, "read_pkg_max"), 11);

            // OTP's Unix backend never counts read waits, even while a
            // receive waits.
            let r = env.ctx.heap.alloc_local_ref(7);
            let waiting = nif!(env, cbif_prim_socket_nif_recv_4, [b, zero, zero, r]).unwrap();
            assert_eq!(waiting, atom(env, "select"));
            let info = nif!(env, cbif_prim_socket_nif_info_1, [b]).unwrap();
            assert_eq!(map_field(env, info, "num_readers"), Some(RawWord::small(1)));
            assert_eq!(info_counter(env, b, "read_waits"), 0);
            let recv = atom(env, "recv");
            let _ = nif!(env, cbif_prim_socket_nif_cancel_3, [b, recv, r]);
            assert_eq!(info_counter(env, b, "read_tries"), 4);

            // The peer's end of stream fails the next receive, and a send
            // after shutting down writes fails.
            let write = atom(env, "write");
            assert_eq!(
                nif!(env, cbif_prim_socket_nif_shutdown_2, [a, write]),
                Ok(RawWord::atom(ATOM_OK))
            );
            let r = env.ctx.heap.alloc_local_ref(8);
            let eof = nif!(env, cbif_prim_socket_nif_recv_4, [b, zero, zero, r]).unwrap();
            assert_eq!(elems(env, eof)[1], atom(env, "closed"));
            assert_eq!(info_counter(env, b, "read_fails"), 1);
            let data = alloc_binary_raw(&mut env.ctx.heap, b"x");
            let r = env.ctx.heap.alloc_local_ref(9);
            let failed = nif!(env, cbif_prim_socket_nif_send_4, [a, data, zero, r]).unwrap();
            assert_eq!(elems(env, failed)[0], atom(env, "error"));
            assert_eq!(info_counter(env, a, "write_fails"), 1);
            assert_eq!(info_counter(env, a, "write_pkg"), 4);
        });
    }

    #[test]
    fn socket_info_accept_counters_count_attempts_waits_and_successes() {
        with_socket_env(|env, reg| {
            let listener = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP)).unwrap();
            listener
                .bind(&std::net::SocketAddr::from(([127, 0, 0, 1], 0)).into())
                .unwrap();
            listener.listen(4).unwrap();
            let addr = listener.local_addr().unwrap().as_socket().unwrap();
            let l = adopt(
                env,
                reg,
                listener,
                libc::AF_INET,
                libc::SOCK_STREAM,
                libc::IPPROTO_TCP,
            );
            let r = env.ctx.heap.alloc_local_ref(11);
            assert_eq!(
                nif!(env, cbif_prim_socket_nif_accept_2, [l, r]),
                Ok(atom(env, "select"))
            );
            // As on OTP's Unix backend, only an accept that waits again
            // counts as waiting.
            assert_eq!(info_counter(env, l, "acc_tries"), 1);
            assert_eq!(info_counter(env, l, "acc_waits"), 0);
            assert_eq!(info_counter(env, l, "acc_success"), 0);
            assert_eq!(
                nif!(env, cbif_prim_socket_nif_accept_2, [l, r]),
                Ok(atom(env, "select"))
            );
            assert_eq!(info_counter(env, l, "acc_waits"), 1);
            let _peer = std::net::TcpStream::connect(addr).unwrap();
            let accepted = nif!(env, cbif_prim_socket_nif_accept_2, [l, r]).unwrap();
            assert_eq!(elems(env, accepted)[0], RawWord::atom(ATOM_OK));
            assert_eq!(info_counter(env, l, "acc_tries"), 3);
            assert_eq!(info_counter(env, l, "acc_waits"), 1);
            assert_eq!(info_counter(env, l, "acc_success"), 1);
            assert_eq!(info_counter(env, l, "acc_fails"), 0);
        });
    }

    #[test]
    fn getopt_of_an_option_the_socket_does_not_serve_is_invalid_socket_option() {
        with_socket_env(|env, reg| {
            let sock = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP)).unwrap();
            let s = adopt(
                env,
                reg,
                sock,
                libc::AF_INET,
                libc::SOCK_STREAM,
                libc::IPPROTO_TCP,
            );
            let level = RawWord::small(i64::from(crate::net::sctp_sys::IPPROTO_SCTP));
            let opt = RawWord::small(14);
            let invalid = |env: &CoreBifEnv<'_, '_, '_>, w: RawWord| {
                elems(env, w) == [atom(env, "invalid"), atom(env, "socket_option")]
            };
            let got = nif!(env, cbif_prim_socket_nif_getopt_3, [s, level, opt]).unwrap();
            assert!(invalid(env, got));
            let (kind, value) = (atom(env, "value"), atom(env, "undefined"));
            let got = nif!(
                env,
                cbif_prim_socket_nif_getopt_5,
                [s, level, opt, kind, value]
            )
            .unwrap();
            assert!(invalid(env, got));
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn default_protocol_reads_back_from_the_kernel_and_counts_by_protocol() {
        with_socket_env(|env, _reg| {
            let open = |env: &mut CoreBifEnv<'_, '_, '_>, domain: &str| {
                let (d, t, p) = (atom(env, domain), atom(env, "stream"), RawWord::small(0));
                let opts = alloc_map_from_raw_pairs(env.ctx, &[]);
                let opened = nif!(env, cbif_prim_socket_nif_open_4, [d, t, p, opts]).unwrap();
                elems(env, opened)[1]
            };
            let inet = open(env, "inet");
            let local = open(env, "local");
            let socket = atom(env, "socket");
            let so_protocol = RawWord::small(i64::from(libc::SO_PROTOCOL));
            let got = nif!(
                env,
                cbif_prim_socket_nif_getopt_3,
                [inet, socket, so_protocol]
            )
            .unwrap();
            assert_eq!(
                elems(env, got)[1],
                RawWord::small(i64::from(libc::IPPROTO_TCP))
            );
            let got = nif!(
                env,
                cbif_prim_socket_nif_getopt_3,
                [local, socket, so_protocol]
            )
            .unwrap();
            assert_eq!(elems(env, got)[1], atom(env, "default"));
            let info = nif!(env, cbif_prim_socket_nif_info_1, [inet]).unwrap();
            assert_eq!(
                map_field(env, info, "protocol"),
                Some(RawWord::small(i64::from(libc::IPPROTO_TCP)))
            );

            let global = nif!(env, cbif_prim_socket_nif_info_0, []).unwrap();
            let counters = map_field(env, global, "counters").unwrap();
            let count = |env: &CoreBifEnv<'_, '_, '_>, key: &str| {
                map_field(env, counters, key).and_then(RawWord::as_small)
            };
            assert_eq!(count(env, "num_sockets"), Some(2));
            assert_eq!(count(env, "num_ptcp"), Some(1));
            assert_eq!(count(env, "num_pip"), Some(1));
            assert_eq!(count(env, "num_dinet6"), Some(1));
        });
    }

    #[test]
    fn cancel_matches_the_callers_operation_and_rejects_unknown_operations() {
        with_socket_env(|env, reg| {
            let (a, _b) = std::os::unix::net::UnixStream::pair().unwrap();
            let s = adopt(
                env,
                reg,
                Socket::from(a),
                libc::AF_UNIX,
                libc::SOCK_STREAM,
                0,
            );
            let (recv, bogus) = (atom(env, "recv"), atom(env, "bogus"));
            let r = env.ctx.heap.alloc_local_ref(21);
            assert_eq!(
                nif!(env, cbif_prim_socket_nif_cancel_3, [s, bogus, r]),
                Err(BifErr::BadArg)
            );
            assert_eq!(
                nif!(
                    env,
                    cbif_prim_socket_nif_cancel_3,
                    [s, recv, RawWord::small(21)]
                ),
                Err(BifErr::BadArg)
            );
            assert_eq!(
                nif!(env, cbif_prim_socket_nif_cancel_3, [s, recv, r]),
                Ok(atom(env, "not_found"))
            );
            let zero = RawWord::small(0);
            assert_eq!(
                nif!(env, cbif_prim_socket_nif_recv_4, [s, zero, zero, r]),
                Ok(atom(env, "select"))
            );
            let other = env.ctx.heap.alloc_local_ref(22);
            assert_eq!(
                nif!(env, cbif_prim_socket_nif_cancel_3, [s, recv, other]),
                Ok(atom(env, "not_found"))
            );
            // The receive's own handle cancelled as a send leaves it armed.
            let send = atom(env, "send");
            assert_eq!(
                nif!(env, cbif_prim_socket_nif_cancel_3, [s, send, r]),
                Ok(atom(env, "not_found"))
            );
            assert_eq!(
                nif!(env, cbif_prim_socket_nif_cancel_3, [s, recv, r]),
                Ok(RawWord::atom(ATOM_OK))
            );
        });
    }

    #[test]
    fn cancel_connect_stops_connecting_only_for_the_pending_connector() {
        with_socket_env(|env, reg| {
            let sock = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP)).unwrap();
            let cold = reg.insert_socket(
                sock,
                libc::AF_INET,
                libc::SOCK_STREAM,
                libc::IPPROTO_TCP,
                env.meta.self_pid,
            );
            let res = reg.get_socket(cold.id()).unwrap();
            let s = alloc_socket_handle_word(env.ctx, &cold);
            {
                let mut ctrl = res.control();
                ctrl.write_state |= ESOCK_STATE_CONNECTING;
                ctrl.connect_state = ConnectState::Connecting {
                    pid: env.meta.self_pid,
                    select_ref: 31,
                    ready: false,
                };
            }
            let connecting = || res.control().write_state & ESOCK_STATE_CONNECTING != 0;

            let connect = atom(env, "connect");
            let other = env.ctx.heap.alloc_local_ref(32);
            let got = nif!(env, cbif_prim_socket_nif_cancel_3, [s, connect, other]).unwrap();
            assert_eq!(
                elems(env, got),
                [atom(env, "error"), atom(env, "not_found")]
            );
            assert!(connecting());

            // Its readiness message went out already: no select is pending.
            let pending = env.ctx.heap.alloc_local_ref(31);
            assert_eq!(
                nif!(env, cbif_prim_socket_nif_cancel_3, [s, connect, pending]),
                Ok(atom(env, "select_sent"))
            );
            assert!(!connecting());
            let got = nif!(env, cbif_prim_socket_nif_cancel_3, [s, connect, pending]).unwrap();
            assert_eq!(
                elems(env, got),
                [atom(env, "error"), atom(env, "not_found")]
            );
        });
    }

    #[test]
    fn getnameinfo_honours_flags_and_rejects_bad_ones_without_dns() {
        with_socket_env(|env, _reg| {
            let addr = {
                let pairs = [
                    (atom(env, "addr"), atom(env, "loopback")),
                    (atom(env, "family"), atom(env, "inet")),
                    (atom(env, "port"), RawWord::small(7)),
                ];
                alloc_map_from_raw_pairs(env.ctx, &pairs)
            };
            let names = |env: &mut CoreBifEnv<'_, '_, '_>, flags: &[&str]| {
                let flags: Vec<RawWord> = flags.iter().map(|f| atom(env, f)).collect();
                let flags = alloc_list_words(env.ctx, &flags);
                let got = nif!(env, cbif_prim_net_getnameinfo_2, [addr, flags])?;
                let info = elems(env, got)[1];
                let text =
                    |key| read_iodata(env.ctx, map_field(env, info, key).unwrap(), 256).unwrap();
                Ok::<_, BifErr>((text("host"), text("service")))
            };
            assert_eq!(
                names(env, &["numerichost", "numericserv"]),
                Ok((b"127.0.0.1".to_vec(), b"7".to_vec()))
            );
            // The services table names port 7 without a host lookup.
            assert_eq!(
                names(env, &["numerichost", "dgram"]),
                Ok((b"127.0.0.1".to_vec(), b"echo".to_vec()))
            );
            assert_eq!(names(env, &["numerichost", "bogus"]), Err(BifErr::BadArg));
            let undefined = atom(env, "undefined");
            let got = nif!(
                env,
                cbif_prim_net_getnameinfo_2,
                [RawWord::small(1), undefined]
            )
            .unwrap();
            assert_eq!(elems(env, got), [atom(env, "error"), atom(env, "einval")]);
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn native_getopt_sizes_follow_otp_and_pktoptions_stays_bounded() {
        with_socket_env(|env, reg| {
            let sock = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP)).unwrap();
            let s = adopt(
                env,
                reg,
                sock,
                libc::AF_INET,
                libc::SOCK_STREAM,
                libc::IPPROTO_TCP,
            );
            let (socket, native) = (atom(env, "socket"), atom(env, "native"));
            let sndbuf = RawWord::small(i64::from(libc::SO_SNDBUF));
            let get = |env: &mut CoreBifEnv<'_, '_, '_>, spec: RawWord| {
                nif!(
                    env,
                    cbif_prim_socket_nif_getopt_5,
                    [s, socket, sndbuf, native, spec]
                )
                .unwrap()
            };
            let binary_len = |env: &CoreBifEnv<'_, '_, '_>, w: RawWord| {
                read_bin_bytes(&env.ctx.heap, elems(env, w)[1]).map(|b| b.len())
            };
            // Zero probes with no buffer, which Linux refuses for this option.
            let got = get(env, RawWord::small(0));
            assert_eq!(elems(env, got), [atom(env, "error"), atom(env, "efault")]);
            let got = get(env, RawWord::small(-1));
            assert_eq!(elems(env, got), [atom(env, "error"), atom(env, "einval")]);
            let got = get(env, RawWord::small(2));
            assert_eq!(binary_len(env, got), Some(2));
            let got = get(env, RawWord::small(8));
            assert_eq!(binary_len(env, got), Some(4));
            let got = get(env, RawWord::small(1 << 40));
            assert_eq!(elems(env, got), [atom(env, "invalid"), atom(env, "value")]);
            let integer = atom(env, "integer");
            let got = get(env, integer);
            assert!(elems(env, got)[1].as_small().is_some_and(|n| n > 0));

            // A huge control-buffer size must not decide the allocation.
            let (otp, zero) = (atom(env, "otp"), RawWord::small(0));
            let huge = RawWord::small(1 << 40);
            assert_eq!(
                nif!(
                    env,
                    cbif_prim_socket_nif_setopt_5,
                    [s, otp, RawWord::small(1006), huge, zero]
                ),
                Ok(RawWord::atom(ATOM_OK))
            );
            let ip = RawWord::small(i64::from(libc::IPPROTO_IP));
            let pktoptions = RawWord::small(i64::from(libc::IP_PKTOPTIONS));
            let (value, undefined) = (atom(env, "value"), atom(env, "undefined"));
            let got = nif!(
                env,
                cbif_prim_socket_nif_getopt_5,
                [s, ip, pktoptions, value, undefined]
            )
            .unwrap();
            assert_eq!(elems(env, got)[0], RawWord::atom(ATOM_OK));
        });
    }

    #[test]
    fn another_process_cannot_cancel_or_finalize_a_callers_operation() {
        with_socket_env(|env, reg| {
            let (a, _b) = std::os::unix::net::UnixStream::pair().unwrap();
            let s = adopt(
                env,
                reg,
                Socket::from(a),
                libc::AF_UNIX,
                libc::SOCK_STREAM,
                0,
            );
            let (zero, recv) = (RawWord::small(0), atom(env, "recv"));
            let r = env.ctx.heap.alloc_local_ref(41);
            assert_eq!(
                nif!(env, cbif_prim_socket_nif_recv_4, [s, zero, zero, r]),
                Ok(atom(env, "select"))
            );
            let owner = env.meta.self_pid;
            env.meta.self_pid = RawWord::small(2);
            assert_eq!(
                nif!(env, cbif_prim_socket_nif_cancel_3, [s, recv, r]),
                Ok(atom(env, "not_found"))
            );
            env.meta.self_pid = owner;
            assert_eq!(
                nif!(env, cbif_prim_socket_nif_cancel_3, [s, recv, r]),
                Ok(RawWord::atom(ATOM_OK))
            );

            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let listen_port = listener.local_addr().unwrap().port();
            let sock = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP)).unwrap();
            let cold = reg.insert_socket(
                sock,
                libc::AF_INET,
                libc::SOCK_STREAM,
                libc::IPPROTO_TCP,
                env.meta.self_pid,
            );
            let res = reg.get_socket(cold.id()).unwrap();
            let c = alloc_socket_handle_word(env.ctx, &cold);
            let connector = RawWord::small(3);
            {
                let mut ctrl = res.control();
                ctrl.write_state |= ESOCK_STATE_CONNECTING;
                ctrl.connect_state = ConnectState::Connecting {
                    pid: connector,
                    select_ref: 42,
                    ready: false,
                };
                res.link_pid(connector);
            }
            let connecting = || res.control().write_state & ESOCK_STATE_CONNECTING != 0;
            // Only the connector finalizes its connect.
            let _ = dreamvm_core_bif::yielding::take_pending_cold_outcome();
            assert!(cbif_prim_socket_nif_connect_1(env, &[env.ctx.brand_raw(c)]).is_cold_outcome());
            assert!(dreamvm_core_bif::yielding::take_pending_cold_outcome().is_some());
            assert!(connecting());
            // Connecting again answers another process `already`.
            let addr = {
                let pairs = [
                    (atom(env, "addr"), atom(env, "loopback")),
                    (atom(env, "family"), atom(env, "inet")),
                    (atom(env, "port"), RawWord::small(i64::from(listen_port))),
                ];
                alloc_map_from_raw_pairs(env.ctx, &pairs)
            };
            let r = env.ctx.heap.alloc_local_ref(43);
            let got = nif!(env, cbif_prim_socket_nif_connect_3, [c, r, addr]).unwrap();
            assert_eq!(elems(env, got), [atom(env, "error"), atom(env, "already")]);
            // The connector's exit forgets its connect, after which there is
            // nothing to finalize.
            reg.on_process_exit(connector);
            assert!(!connecting());
            assert_eq!(res.control().connect_state, ConnectState::Idle);
            assert!(cbif_prim_socket_nif_connect_1(env, &[env.ctx.brand_raw(c)]).is_cold_outcome());
            assert!(dreamvm_core_bif::yielding::take_pending_cold_outcome().is_some());
            // The connector's own connect call completes against a live peer
            // (and if `EINPROGRESS`, finalizes cleanly once ready).
            let r = env.ctx.heap.alloc_local_ref(44);
            let first = nif!(env, cbif_prim_socket_nif_connect_3, [c, r, addr]).unwrap();
            if first == atom(env, "select") {
                let _accepted = listener.accept().unwrap();
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
                loop {
                    let res_w = nif!(env, cbif_prim_socket_nif_connect_3, [c, r, addr]).unwrap();
                    if res_w == RawWord::atom(ATOM_OK) {
                        break;
                    }
                    assert!(
                        std::time::Instant::now() < deadline,
                        "connect did not finish"
                    );
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
            } else {
                assert_eq!(first, RawWord::atom(ATOM_OK));
            }
            assert!(!connecting());
            assert_eq!(res.control().connect_state, ConnectState::Connected);
        });
    }

    #[test]
    fn a_short_stream_sendmsg_finishes_its_packet_on_the_next_call() {
        with_socket_env(|env, reg| {
            let (a, b) = std::os::unix::net::UnixStream::pair().unwrap();
            let a = Socket::from(a);
            a.set_send_buffer_size(4096).unwrap();
            let s = adopt(env, reg, a, libc::AF_UNIX, libc::SOCK_STREAM, 0);
            let mut peer = b;
            peer.set_nonblocking(true).unwrap();
            let total = 256 * 1024;
            let mut rest = vec![5u8; total];
            let r = env.ctx.heap.alloc_local_ref(51);
            let (zero, nil) = (RawWord::small(0), RawWord::NIL);
            let mut sends = 0;
            loop {
                // `prim_socket:sendmsg/4` hands each call the unsent rest as
                // the vector while the message keeps its original `iov`.
                let bin = alloc_binary_raw(&mut env.ctx.heap, &rest);
                let iov = alloc_list_words(env.ctx, &[bin]);
                let msg = alloc_map_from_raw_pairs(
                    env.ctx,
                    &[(atom(env, "ctrl"), nil), (atom(env, "iov"), nil)],
                );
                let got =
                    nif!(env, cbif_prim_socket_nif_sendmsg_5, [s, msg, zero, r, iov]).unwrap();
                sends += 1;
                if got == RawWord::atom(ATOM_OK) {
                    break;
                }
                let [tag, written] = elems(env, got)[..] else {
                    panic!("unexpected sendmsg reply");
                };
                assert_eq!(tag, atom(env, "select"));
                rest.drain(..usize::try_from(written.as_small().unwrap()).unwrap());
                assert_eq!(info_counter(env, s, "write_pkg"), 0);
                let mut sink = vec![0u8; total];
                while std::io::Read::read(&mut peer, &mut sink).is_ok_and(|n| n > 0) {}
            }
            assert!(sends > 1, "the first sendmsg should have been short");
            assert_eq!(info_counter(env, s, "write_pkg"), 1);
            assert_eq!(info_counter(env, s, "write_byte"), total as i64);
            assert_eq!(info_counter(env, s, "write_pkg_max"), total as i64);
        });
    }

    #[test]
    fn native_option_numbers_beyond_a_c_int_are_integer_range_errors() {
        with_socket_env(|env, reg| {
            let sock = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP)).unwrap();
            let s = adopt(
                env,
                reg,
                sock,
                libc::AF_INET,
                libc::SOCK_STREAM,
                libc::IPPROTO_TCP,
            );
            let huge = alloc_u64_word(&mut env.ctx.heap, 1 << 40);
            let (socket, native, integer) = (
                atom(env, "socket"),
                atom(env, "native"),
                atom(env, "integer"),
            );
            let range = |env: &CoreBifEnv<'_, '_, '_>, w: RawWord| {
                let [invalid, detail] = elems(env, w)[..] else {
                    return false;
                };
                invalid == atom(env, "invalid")
                    && elems(env, detail)[0] == atom(env, "integer_range")
            };
            let got = nif!(
                env,
                cbif_prim_socket_nif_getopt_5,
                [s, socket, huge, native, integer]
            )
            .unwrap();
            assert!(range(env, got));
            let got = nif!(
                env,
                cbif_prim_socket_nif_getopt_5,
                [s, huge, RawWord::small(7), native, integer]
            )
            .unwrap();
            assert!(range(env, got));
            let (one, flag) = (RawWord::small(1), RawWord::small(1));
            let got = nif!(
                env,
                cbif_prim_socket_nif_setopt_5,
                [s, socket, huge, one, flag]
            )
            .unwrap();
            assert!(range(env, got));
        });
    }

    #[test]
    fn a_split_receive_measures_each_call_against_the_maximum() {
        with_socket_env(|env, reg| {
            let (a, b) = std::os::unix::net::UnixStream::pair().unwrap();
            let a = adopt(
                env,
                reg,
                Socket::from(a),
                libc::AF_UNIX,
                libc::SOCK_STREAM,
                0,
            );
            let b = adopt(
                env,
                reg,
                Socket::from(b),
                libc::AF_UNIX,
                libc::SOCK_STREAM,
                0,
            );
            let zero = RawWord::small(0);
            let send = |env: &mut CoreBifEnv<'_, '_, '_>, bytes: &[u8], ref_id| {
                let data = alloc_binary_raw(&mut env.ctx.heap, bytes);
                let r = env.ctx.heap.alloc_local_ref(ref_id);
                assert_eq!(
                    nif!(env, cbif_prim_socket_nif_send_4, [a, data, zero, r]),
                    Ok(RawWord::atom(ATOM_OK))
                );
            };
            send(env, b"abc", 61);
            let r = env.ctx.heap.alloc_local_ref(62);
            let five = RawWord::small(5);
            let got = nif!(env, cbif_prim_socket_nif_recv_4, [b, five, zero, r]).unwrap();
            assert_eq!(elems(env, got)[0], atom(env, "select"));
            assert_eq!(info_counter(env, b, "read_pkg_max"), 3);
            assert_eq!(info_counter(env, b, "read_pkg"), 0);
            send(env, b"de", 63);
            let two = RawWord::small(2);
            let got = nif!(env, cbif_prim_socket_nif_recv_4, [b, two, zero, r]).unwrap();
            assert_eq!(elems(env, got)[0], RawWord::atom(ATOM_OK));
            assert_eq!(info_counter(env, b, "read_byte"), 5);
            assert_eq!(info_counter(env, b, "read_pkg"), 1);
            assert_eq!(info_counter(env, b, "read_pkg_max"), 3);
        });
    }

    #[test]
    fn sockaddr_decoding_follows_the_family_and_its_required_fields() {
        with_socket_env(|env, _reg| {
            let map = |env: &mut CoreBifEnv<'_, '_, '_>, pairs: &[(&str, RawWord)]| {
                let pairs: Vec<(RawWord, RawWord)> =
                    pairs.iter().map(|(k, v)| (atom(env, k), *v)).collect();
                alloc_map_from_raw_pairs(env.ctx, &pairs)
            };
            let decode = |env: &CoreBifEnv<'_, '_, '_>, w: RawWord| {
                decode_sockaddr(env.ctx, env.meta.atoms, w)
            };
            let (inet, inet6, local, loopback) = (
                atom(env, "inet"),
                atom(env, "inet6"),
                atom(env, "local"),
                atom(env, "loopback"),
            );
            // OTP passes the port through `htons`, keeping its low 16 bits.
            let w = map(
                env,
                &[
                    ("family", inet),
                    ("addr", loopback),
                    ("port", RawWord::small(70000)),
                ],
            );
            let sa = decode(env, w).unwrap().as_socket().unwrap();
            assert_eq!(sa.port(), 4464);
            // Each field the family takes is required.
            let w = map(env, &[("family", inet), ("addr", loopback)]);
            assert_eq!(decode(env, w).err(), Some(BifErr::BadArg));
            let w = map(env, &[("family", inet), ("port", RawWord::small(9))]);
            assert_eq!(decode(env, w).err(), Some(BifErr::BadArg));
            let w = map(
                env,
                &[
                    ("family", inet6),
                    ("addr", loopback),
                    ("port", RawWord::small(9)),
                ],
            );
            assert_eq!(decode(env, w).err(), Some(BifErr::BadArg));
            let zero = RawWord::small(0);
            let w = map(
                env,
                &[
                    ("family", inet6),
                    ("addr", loopback),
                    ("port", zero),
                    ("flowinfo", zero),
                    ("scope_id", zero),
                ],
            );
            assert!(decode(env, w).is_ok());
            // A field of another family is not read.
            let bogus = atom(env, "bogus");
            let w = map(
                env,
                &[
                    ("family", inet),
                    ("addr", loopback),
                    ("port", zero),
                    ("flowinfo", bogus),
                ],
            );
            assert!(decode(env, w).is_ok());
            // A local address is iodata under `path`.
            let path = alloc_binary_raw(&mut env.ctx.heap, b"/tmp/x");
            let w = map(env, &[("family", local), ("path", path)]);
            assert!(decode(env, w).is_ok());
            let w = map(env, &[("family", local), ("addr", path)]);
            assert_eq!(decode(env, w).err(), Some(BifErr::BadArg));
            let chars = alloc_list_words(env.ctx, &[RawWord::small(47), RawWord::small(120)]);
            let w = map(env, &[("family", local), ("path", chars)]);
            assert!(decode(env, w).is_ok());
            let unix = atom(env, "unix");
            let w = map(env, &[("family", unix), ("path", path)]);
            assert_eq!(decode(env, w).err(), Some(BifErr::BadArg));
        });
    }

    #[test]
    fn socket_commands_follow_otp_and_report_their_flags() {
        with_socket_env(|env, _reg| {
            let command = |env: &mut CoreBifEnv<'_, '_, '_>, cmd: &str, data: Option<RawWord>| {
                let mut pairs = vec![(atom(env, "command"), atom(env, cmd))];
                if let Some(d) = data {
                    pairs.push((atom(env, "data"), d));
                }
                alloc_map_from_raw_pairs(env.ctx, &pairs)
            };
            let truth = RawWord::atom(ATOM_TRUE);
            let raised = |ret: BifRet<'_>| {
                let _ = &ret;
                ret.is_cold_outcome()
                    && dreamvm_core_bif::yielding::take_pending_cold_outcome().is_some()
            };
            let c = command(env, "debug", None);
            assert_eq!(
                nif!(env, cbif_prim_socket_nif_command_1, [c]),
                Err(BifErr::BadArg)
            );
            // The Unix backend answers `ok` for a command it does not know.
            let c = command(env, "bogus", Some(truth));
            assert_eq!(
                nif!(env, cbif_prim_socket_nif_command_1, [c]),
                Ok(RawWord::atom(ATOM_OK))
            );
            let c = command(env, "debug", Some(RawWord::small(1)));
            let args = [env.ctx.brand_raw(c)];
            let _ = dreamvm_core_bif::yielding::take_pending_cold_outcome();
            assert!(cbif_prim_socket_nif_command_1(env, &args).is_cold_outcome());
            let reason_raw = match dreamvm_core_bif::yielding::take_pending_cold_outcome()
                .as_deref()
            {
                Some(dreamvm_core_bif::yielding::BifColdOutcome::Exception {
                    reason_raw, ..
                }) => *reason_raw,
                _ => panic!("expected an exception"),
            };
            let [invalid, detail] = elems(env, reason_raw)[..] else {
                panic!("expected {{invalid, Detail}}");
            };
            assert_eq!(invalid, atom(env, "invalid"));
            assert_eq!(elems(env, detail), [atom(env, "data"), RawWord::small(1)]);
            for flag in ["debug", "socket_debug"] {
                let c = command(env, flag, Some(truth));
                assert_eq!(
                    nif!(env, cbif_prim_socket_nif_command_1, [c]),
                    Ok(RawWord::atom(ATOM_OK))
                );
            }
            let info = nif!(env, cbif_prim_socket_nif_info_0, []).unwrap();
            assert_eq!(map_field(env, info, "debug"), Some(truth));
            assert_eq!(map_field(env, info, "socket_debug"), Some(truth));

            // `prim_net` has only `debug`.
            let c = command(env, "use_registry", Some(truth));
            let args = [env.ctx.brand_raw(c)];
            assert!(raised(cbif_prim_net_nif_command_1(env, &args)));
            let c = command(env, "debug", Some(truth));
            assert_eq!(
                nif!(env, cbif_prim_net_nif_command_1, [c]),
                Ok(RawWord::atom(ATOM_OK))
            );
            let info = nif!(env, cbif_prim_net_nif_info_0, []).unwrap();
            assert_eq!(map_field(env, info, "debug"), Some(truth));
        });
    }

    #[test]
    fn open_checks_its_arguments_in_otp_order() {
        with_socket_env(|env, _reg| {
            let (inet, stream) = (atom(env, "inet"), atom(env, "stream"));
            let opts = alloc_map_from_raw_pairs(env.ctx, &[]);
            let tcp = RawWord::small(i64::from(libc::IPPROTO_TCP));
            let invalid = |env: &CoreBifEnv<'_, '_, '_>, w: RawWord, what: &str| {
                elems(env, w) == [atom(env, "invalid"), atom(env, what)]
            };
            let huge = alloc_u64_word(&mut env.ctx.heap, 1 << 40);
            let got = nif!(env, cbif_prim_socket_nif_open_4, [inet, stream, huge, opts]).unwrap();
            assert_eq!(elems(env, got)[0], atom(env, "invalid"));
            let named = atom(env, "tcp");
            assert_eq!(
                nif!(
                    env,
                    cbif_prim_socket_nif_open_4,
                    [inet, stream, named, opts]
                ),
                Err(BifErr::BadArg)
            );
            let not_map = RawWord::NIL;
            assert_eq!(
                nif!(
                    env,
                    cbif_prim_socket_nif_open_4,
                    [inet, stream, tcp, not_map]
                ),
                Err(BifErr::BadArg)
            );
            let bogus = atom(env, "bogus");
            let got = nif!(env, cbif_prim_socket_nif_open_4, [bogus, stream, tcp, opts]).unwrap();
            assert!(invalid(env, got, "domain"));
            let got = nif!(env, cbif_prim_socket_nif_open_4, [inet, bogus, tcp, opts]).unwrap();
            assert!(invalid(env, got, "type"));
            // Native domain and type numbers are accepted.
            let (d, t) = (
                RawWord::small(i64::from(libc::AF_INET)),
                RawWord::small(i64::from(libc::SOCK_STREAM)),
            );
            let got = nif!(env, cbif_prim_socket_nif_open_4, [d, t, tcp, opts]).unwrap();
            assert_eq!(elems(env, got)[0], RawWord::atom(ATOM_OK));
        });
    }

    #[test]
    fn an_accept_that_cannot_wait_leaves_the_socket_not_accepting() {
        with_socket_env(|env, reg| {
            let listener = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP)).unwrap();
            listener
                .bind(&std::net::SocketAddr::from(([127, 0, 0, 1], 0)).into())
                .unwrap();
            listener.listen(4).unwrap();
            let cold = reg.insert_socket(
                listener,
                libc::AF_INET,
                libc::SOCK_STREAM,
                libc::IPPROTO_TCP,
                env.meta.self_pid,
            );
            let res = reg.get_socket(cold.id()).unwrap();
            let l = alloc_socket_handle_word(env.ctx, &cold);
            let not_a_ref = atom(env, "bogus");
            assert_eq!(
                nif!(env, cbif_prim_socket_nif_accept_2, [l, not_a_ref]),
                Err(BifErr::BadArg)
            );
            assert_eq!(res.control().read_state & ESOCK_STATE_ACCEPTING, 0);
            let r = env.ctx.heap.alloc_local_ref(71);
            assert_eq!(
                nif!(env, cbif_prim_socket_nif_accept_2, [l, r]),
                Ok(atom(env, "select"))
            );
            assert_ne!(res.control().read_state & ESOCK_STATE_ACCEPTING, 0);
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_restricted_policy_refuses_a_native_raw_type_with_modifier_bits() {
        with_socket_env(|env, reg| {
            reg.set_net_policy(CoreNetPolicy::EgressAllowlist {
                cidrs: Arc::from(Vec::new()),
                allow_ports: Arc::from(Vec::new()),
                allow_loopback_bind: true,
                max_connects: u64::MAX,
                connect_count: Arc::new(AtomicU64::new(0)),
                audit: None,
            });
            let opts = alloc_map_from_raw_pairs(env.ctx, &[]);
            let inet = atom(env, "inet");
            let raw_cloexec = RawWord::small(i64::from(libc::SOCK_RAW | libc::SOCK_CLOEXEC));
            let got = nif!(
                env,
                cbif_prim_socket_nif_open_4,
                [inet, raw_cloexec, RawWord::small(0), opts]
            )
            .unwrap();
            assert_eq!(elems(env, got), [atom(env, "error"), atom(env, "eacces")]);
            let stream = atom(env, "stream");
            let tcp = RawWord::small(i64::from(libc::IPPROTO_TCP));
            let got = nif!(env, cbif_prim_socket_nif_open_4, [inet, stream, tcp, opts]).unwrap();
            assert_eq!(elems(env, got)[0], RawWord::atom(ATOM_OK));
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn info_keeps_a_type_without_a_name_as_its_number() {
        with_socket_env(|env, _reg| {
            let opts = alloc_map_from_raw_pairs(env.ctx, &[]);
            let local = atom(env, "local");
            let stream_nonblock =
                RawWord::small(i64::from(libc::SOCK_STREAM | libc::SOCK_NONBLOCK));
            let opened = nif!(
                env,
                cbif_prim_socket_nif_open_4,
                [local, stream_nonblock, RawWord::small(0), opts]
            )
            .unwrap();
            let s = elems(env, opened)[1];
            let info = nif!(env, cbif_prim_socket_nif_info_1, [s]).unwrap();
            assert_eq!(map_field(env, info, "type"), Some(stream_nonblock));
            assert_eq!(map_field(env, info, "domain"), Some(local));
            // The kernel reports the type without its modifier bits.
            let (socket, so_type) = (
                atom(env, "socket"),
                RawWord::small(i64::from(libc::SO_TYPE)),
            );
            let got = nif!(env, cbif_prim_socket_nif_getopt_3, [s, socket, so_type]).unwrap();
            assert_eq!(elems(env, got)[1], atom(env, "stream"));
        });
    }

    #[test]
    fn a_wait_that_fails_to_register_publishes_no_operation_state() {
        with_socket_env(|env, reg| {
            let sock = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP)).unwrap();
            let cold =
                reg.insert_socket(sock, libc::AF_INET, libc::SOCK_STREAM, 0, env.meta.self_pid);
            let res = reg.get_socket(cold.id()).unwrap();
            res.close_socket();
            for op in [CoreIoOp::Accept, CoreIoOp::Connect] {
                let ret = handle_socket_would_block(env, &res, op, CoreIoInterest::Write, Some(81));
                let got = ret.into_result().unwrap().raw(BIF_RAW);
                assert_eq!(elems(env, got)[1], atom(env, "closed"));
            }
            {
                let ctrl = res.control();
                assert_eq!(ctrl.read_state & ESOCK_STATE_ACCEPTING, 0);
                assert_eq!(ctrl.write_state & ESOCK_STATE_CONNECTING, 0);
                assert_eq!(ctrl.connect_state, ConnectState::Idle);
            }

            // A registered connect wait publishes `connecting` and its connector.
            let sock = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP)).unwrap();
            let cold =
                reg.insert_socket(sock, libc::AF_INET, libc::SOCK_STREAM, 0, env.meta.self_pid);
            let res = reg.get_socket(cold.id()).unwrap();
            let ret = handle_socket_would_block(
                env,
                &res,
                CoreIoOp::Connect,
                CoreIoInterest::Write,
                Some(82),
            );
            assert_eq!(
                ret.into_result().map(|v| v.raw(BIF_RAW)),
                Ok(atom(env, "select"))
            );
            {
                let ctrl = res.control();
                assert_ne!(ctrl.write_state & ESOCK_STATE_CONNECTING, 0);
                assert_eq!(
                    ctrl.connect_state,
                    ConnectState::Connecting {
                        pid: env.meta.self_pid,
                        select_ref: 82,
                        ready: false,
                    }
                );
            }
        });
    }

    #[test]
    fn connect_and_cancel_check_their_handle_as_otp_does() {
        with_socket_env(|env, reg| {
            let sock = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP)).unwrap();
            let s = adopt(
                env,
                reg,
                sock,
                libc::AF_INET,
                libc::SOCK_STREAM,
                libc::IPPROTO_TCP,
            );
            let addr = {
                let pairs = [
                    (atom(env, "addr"), atom(env, "loopback")),
                    (atom(env, "family"), atom(env, "inet")),
                    (atom(env, "port"), atom(env, "x")),
                ];
                alloc_map_from_raw_pairs(env.ctx, &pairs)
            };
            // The handle is checked before the (undecodable) address.
            let bogus = atom(env, "bogus");
            assert_eq!(
                nif!(env, cbif_prim_socket_nif_connect_3, [s, bogus, addr]),
                Err(BifErr::BadArg)
            );

            // An external reference is a reference, but names nothing here.
            let words = dreamvm_core_word::erly_bridge::external_ref_words(
                dreamvm_core_word::NodeSlot(1),
                &[1, 2, 3],
            )
            .unwrap();
            let words = words.as_words();
            let top = env.ctx.heap.young_top;
            env.ctx.heap.young[top..top + words.len()].copy_from_slice(words);
            env.ctx.heap.young_top = top + words.len();
            let external = RawWord::direct(TAG_BOXED, SPACE_YOUNG, top);
            let (recv, connect) = (atom(env, "recv"), atom(env, "connect"));
            assert_eq!(
                nif!(env, cbif_prim_socket_nif_cancel_3, [s, recv, external]),
                Ok(atom(env, "not_found"))
            );
            let got = nif!(env, cbif_prim_socket_nif_cancel_3, [s, connect, external]).unwrap();
            assert_eq!(
                elems(env, got),
                [atom(env, "error"), atom(env, "not_found")]
            );
        });
    }

    #[test]
    fn the_last_acceptor_exiting_stops_the_socket_accepting() {
        with_socket_env(|env, reg| {
            let listener = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP)).unwrap();
            listener
                .bind(&std::net::SocketAddr::from(([127, 0, 0, 1], 0)).into())
                .unwrap();
            listener.listen(4).unwrap();
            let owner = env.meta.self_pid;
            let l = adopt(
                env,
                reg,
                listener,
                libc::AF_INET,
                libc::SOCK_STREAM,
                libc::IPPROTO_TCP,
            );
            let acceptor = RawWord::small(5);
            env.meta.self_pid = acceptor;
            let r = env.ctx.heap.alloc_local_ref(91);
            assert_eq!(
                nif!(env, cbif_prim_socket_nif_accept_2, [l, r]),
                Ok(atom(env, "select"))
            );
            env.meta.self_pid = owner;
            reg.on_process_exit(acceptor);
            let r = env.ctx.heap.alloc_local_ref(92);
            assert_eq!(
                nif!(env, cbif_prim_socket_nif_accept_2, [l, r]),
                Ok(atom(env, "select"))
            );
            assert_eq!(info_counter(env, l, "acc_waits"), 0);
        });
    }

    /// Sets the `{otp, Opt}` option numbered `opt` on `sock`.
    fn set_otp_option(env: &mut CoreBifEnv<'_, '_, '_>, sock: RawWord, opt: i64, value: RawWord) {
        let (otp, zero) = (atom(env, "otp"), RawWord::small(0));
        assert_eq!(
            nif!(
                env,
                cbif_prim_socket_nif_setopt_5,
                [sock, otp, RawWord::small(opt), value, zero]
            ),
            Ok(RawWord::atom(ATOM_OK))
        );
    }

    /// `{otp, rcvbuf}` and `{otp, rcvctrlbuf}` accept sizes no host could
    /// allocate; a receive that takes its size from them still completes.
    #[test]
    fn receives_without_a_length_bound_their_configured_buffers() {
        with_socket_env(|env, reg| {
            let (peer, local) = std::os::unix::net::UnixDatagram::pair().unwrap();
            let s = adopt(
                env,
                reg,
                Socket::from(local),
                libc::AF_UNIX,
                libc::SOCK_DGRAM,
                0,
            );
            let unallocatable = RawWord::small(1 << 59);
            set_otp_option(env, s, 1004, unallocatable);
            set_otp_option(env, s, 1006, unallocatable);
            let (zero, poll) = (RawWord::small(0), atom(env, "zero"));

            peer.send(b"from").unwrap();
            let got = nif!(
                env,
                cbif_prim_socket_nif_recvfrom_safe_4,
                [s, zero, zero, poll]
            )
            .unwrap();
            assert_eq!(elems(env, got)[0], RawWord::atom(ATOM_OK));

            // Default data size, explicit control size.
            peer.send(b"data").unwrap();
            let sixteen = RawWord::small(16);
            let got = nif!(
                env,
                cbif_prim_socket_nif_recvmsg_5,
                [s, zero, sixteen, zero, poll]
            )
            .unwrap();
            assert_eq!(elems(env, got)[0], RawWord::atom(ATOM_OK));

            // Explicit data size, default control size.
            peer.send(b"ctrl").unwrap();
            let got = nif!(
                env,
                cbif_prim_socket_nif_recvmsg_5,
                [s, sixteen, zero, zero, poll]
            )
            .unwrap();
            assert_eq!(elems(env, got)[0], RawWord::atom(ATOM_OK));
        });
    }

    /// A `recvmmsg` batch whose data and control backing exceeds the batch
    /// cap answers `{error, enomem}` before allocating; a batch of full-size
    /// UDP datagrams fits.
    #[test]
    fn recvmmsg_rejects_batch_backing_beyond_its_cap() {
        with_socket_env(|env, reg| {
            let (_peer, local) = std::os::unix::net::UnixDatagram::pair().unwrap();
            let s = adopt(
                env,
                reg,
                Socket::from(local),
                libc::AF_UNIX,
                libc::SOCK_DGRAM,
                0,
            );
            let (zero, poll) = (RawWord::small(0), atom(env, "zero"));
            let vlen = RawWord::small(1024);
            let mib = RawWord::small(1024 * 1024);
            let got = nif!(
                env,
                cbif_prim_socket_nif_recvmmsg_6,
                [s, vlen, mib, zero, zero, poll]
            )
            .unwrap();
            assert_eq!(elems(env, got), [atom(env, "error"), atom(env, "enomem")]);
            assert_eq!(info_counter(env, s, "read_tries"), 0);

            let datagram = RawWord::small(65535);
            let got = nif!(
                env,
                cbif_prim_socket_nif_recvmmsg_6,
                [s, vlen, datagram, zero, zero, poll]
            );
            if cfg!(any(target_os = "linux", target_os = "android")) {
                assert_eq!(got, Ok(atom(env, "timeout")));
            }
        });
    }

    #[test]
    fn recvfrom_on_a_stream_at_end_of_stream_fails_closed() {
        with_socket_env(|env, reg| {
            let (a, b) = std::os::unix::net::UnixStream::pair().unwrap();
            let s = adopt(
                env,
                reg,
                Socket::from(b),
                libc::AF_UNIX,
                libc::SOCK_STREAM,
                0,
            );
            drop(a);
            let (zero, r) = (RawWord::small(0), env.ctx.heap.alloc_local_ref(95));
            let got = nif!(
                env,
                cbif_prim_socket_nif_recvfrom_safe_4,
                [s, zero, zero, r]
            )
            .unwrap();
            assert_eq!(elems(env, got), [atom(env, "error"), atom(env, "closed")]);
            assert_eq!(info_counter(env, s, "read_fails"), 1);
            // An empty datagram is data.
            let (c, d) = std::os::unix::net::UnixDatagram::pair().unwrap();
            let s = adopt(
                env,
                reg,
                Socket::from(d),
                libc::AF_UNIX,
                libc::SOCK_DGRAM,
                0,
            );
            c.send(b"").unwrap();
            let r = env.ctx.heap.alloc_local_ref(96);
            let got = nif!(
                env,
                cbif_prim_socket_nif_recvfrom_safe_4,
                [s, zero, zero, r]
            )
            .unwrap();
            assert_eq!(elems(env, got)[0], RawWord::atom(ATOM_OK));
        });
    }

    #[test]
    fn unarmed_send_einval_and_dirty_sendfile_einval_never_wedge_writers_queue() {
        with_socket_env(|env, reg| {
            let sock = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP)).unwrap();
            let cold = reg.insert_socket(
                sock,
                libc::AF_INET,
                libc::SOCK_DGRAM,
                libc::IPPROTO_UDP,
                env.meta.self_pid,
            );
            let id = cold.id();
            let res = reg.get_socket(id).unwrap();
            let s = alloc_socket_handle_word(env.ctx, &cold);

            // 1. Immediate `sendto` returning `EINVAL` (mismatched IPv6 address on an
            //    IPv4 UDP socket) with NO armed select must release `writers.current`
            //    so a subsequent writer is never wedged in `writersQ`.
            let v6_zero_addr = env.ctx.heap.alloc_tuple(&[RawWord::small(0); 8]);
            let v6_addr = alloc_map_from_raw_pairs(
                env.ctx,
                &[
                    (atom(env, "family"), atom(env, "inet6")),
                    (atom(env, "port"), RawWord::small(9999)),
                    (atom(env, "addr"), v6_zero_addr),
                    (atom(env, "flowinfo"), RawWord::small(0)),
                    (atom(env, "scope_id"), RawWord::small(0)),
                ],
            );
            let payload = alloc_binary_raw(&mut env.ctx.heap, b"x");
            let r1 = env.ctx.heap.alloc_local_ref(301);
            let got = nif!(
                env,
                cbif_prim_socket_nif_sendto_5,
                [s, payload, v6_addr, RawWord::small(0), r1]
            )
            .unwrap();
            assert_eq!(elems(env, got)[0], atom(env, "error"));
            let waiter_pid = RawWord::pid(202, 0);
            assert!(
                !res.control()
                    .requests
                    .held_by_other(CoreRequestKind::Writer, waiter_pid),
                "unarmed error send must clear writers.current"
            );

            // 2. A `ParkedDirty` sendfile finishing with `{error, einval}` must also
            //    clear `writers.current` and activate the queued waiter.
            let notes: Arc<Mutex<Vec<CoreSocketNotification>>> = Arc::new(Mutex::new(Vec::new()));
            let notes_sink = Arc::clone(&notes);
            reg.set_notification_sink(Some(Arc::new(move |n| {
                notes_sink.lock().unwrap().push(n);
            })));
            reg.ensure_reactor().unwrap();
            {
                let mut ctrl = res.control();
                assert!(matches!(
                    ctrl.requests
                        .enter(CoreRequestKind::Writer, env.meta.self_pid, 302),
                    requests::CoreRequestEntry::Proceed
                ));
                ctrl.requests
                    .hold(CoreRequestKind::Writer, env.meta.self_pid);
                assert!(matches!(
                    ctrl.requests
                        .enter(CoreRequestKind::Writer, waiter_pid, 303),
                    requests::CoreRequestEntry::Queued
                ));
            }
            let r_sf = env.ctx.heap.alloc_local_ref(302);
            let sf_args = [env.ctx.brand_raw(s), env.ctx.brand_raw(r_sf)];
            let run = SendfileRun {
                calls: Vec::new(),
                end: Err(io::Error::from_raw_os_error(libc::EINVAL)),
            };
            let hold = SendfileHold {
                registry: Arc::clone(reg),
                socket: Arc::clone(&res),
                id,
                pid: env.meta.self_pid,
                abandoned: true,
            };
            let finished = finish_sendfile_job(env, &sf_args, (run, hold))
                .into_result()
                .unwrap()
                .raw(BIF_RAW);
            assert_eq!(
                elems(env, finished),
                [atom(env, "error"), atom(env, "einval")]
            );
            assert!(
                !res.control()
                    .requests
                    .held_by_other(CoreRequestKind::Writer, waiter_pid),
                "waiter_pid must now own the writer turn after dirty sendfile EINVAL"
            );
            let dl = std::time::Instant::now() + Duration::from_secs(2);
            while !notes.lock().unwrap().iter().any(|n| {
                matches!(
                    n,
                    CoreSocketNotification::Select {
                        target_pid,
                        select_ref: 303,
                        ..
                    } if *target_pid == waiter_pid
                )
            }) && std::time::Instant::now() < dl
            {
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(notes.lock().unwrap().iter().any(|n| matches!(
                n,
                CoreSocketNotification::Select {
                    target_pid,
                    select_ref: 303,
                    ..
                } if *target_pid == waiter_pid
            )));
        });
    }

    #[test]
    fn finish_connect_verifies_readiness_and_concurrent_connect_reports_already() {
        with_socket_env(|env, reg| {
            let sock = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP)).unwrap();
            let cold = reg.insert_socket(
                sock,
                libc::AF_INET,
                libc::SOCK_STREAM,
                libc::IPPROTO_TCP,
                env.meta.self_pid,
            );
            let res = reg.get_socket(cold.id()).unwrap();
            let s = alloc_socket_handle_word(env.ctx, &cold);

            // Simulate an in-progress non-blocking connect whose SYN has not completed.
            res.control().connect_state = ConnectState::Connecting {
                pid: env.meta.self_pid,
                select_ref: 401,
                ready: false,
            };

            // A concurrent `connect/3` from another process while already connecting
            // must fail with `{error, already}`.
            let loop_addr = env.ctx.heap.alloc_tuple(&[
                RawWord::small(127),
                RawWord::small(0),
                RawWord::small(0),
                RawWord::small(1),
            ]);
            let addr = alloc_map_from_raw_pairs(
                env.ctx,
                &[
                    (atom(env, "family"), atom(env, "inet")),
                    (atom(env, "port"), RawWord::small(1)),
                    (atom(env, "addr"), loop_addr),
                ],
            );
            let saved_pid = env.meta.self_pid;
            env.meta.self_pid = RawWord::pid(409, 0);
            let r2 = env.ctx.heap.alloc_local_ref(402);
            let concurrent = nif!(env, cbif_prim_socket_nif_connect_3, [s, r2, addr]).unwrap();
            env.meta.self_pid = saved_pid;
            assert_eq!(
                elems(env, concurrent),
                [atom(env, "error"), atom(env, "already")]
            );

            // `finish_connect` (`nif_connect/1`) on an unready, unconnected socket must NOT
            // prematurely return `ok`.
            let premature = nif!(env, cbif_prim_socket_nif_connect_1, [s]).unwrap();
            assert_ne!(premature, RawWord::atom(ATOM_OK));
            assert_eq!(
                elems(env, premature),
                [atom(env, "error"), atom(env, "einprogress")]
            );
            assert!(matches!(
                res.control().connect_state,
                ConnectState::Connecting { .. }
            ));

            // Unknown ref on `nif_cancel(S, connect, UnknownRef)` returns `{error, not_found}`.
            let unknown_ref = env.ctx.heap.alloc_local_ref(499);
            let cancelled = nif!(
                env,
                cbif_prim_socket_nif_cancel_3,
                [s, atom(env, "connect"), unknown_ref]
            )
            .unwrap();
            assert_eq!(
                elems(env, cancelled),
                [atom(env, "error"), atom(env, "not_found")]
            );
        });
    }

    #[test]
    fn controlling_process_transfer_retires_socket_when_new_owner_dies() {
        with_socket_env(|env, reg| {
            let dead_pid = RawWord::pid(999, 0);
            reg.set_process_liveness(Some(Arc::new(move |pid| pid != dead_pid)));

            let sock = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP)).unwrap();
            let cold = reg.insert_socket(
                sock,
                libc::AF_INET,
                libc::SOCK_DGRAM,
                libc::IPPROTO_UDP,
                env.meta.self_pid,
            );
            let id = cold.id();
            let s = alloc_socket_handle_word(env.ctx, &cold);

            set_otp_option(env, s, 1003, dead_pid);
            assert!(
                reg.get_socket(id).is_none(),
                "transferring controlling_process to a dead pid must retire the socket"
            );
            assert_eq!(
                reg.on_process_exit(dead_pid),
                0,
                "retired socket must not remain indexed under dead_pid"
            );
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn numeric_socktype_with_modifier_bits_matches_stream_semantics() {
        with_socket_env(|env, reg| {
            let before_info = nif!(env, cbif_prim_socket_nif_info_0, []).unwrap();
            let before_counters = map_field(env, before_info, "counters").unwrap();
            let before_streams = map_field(env, before_counters, "num_tstreams")
                .and_then(RawWord::as_small)
                .unwrap();

            let (a, b) = std::os::unix::net::UnixStream::pair().unwrap();
            let stream_flags = libc::SOCK_STREAM | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC;
            let cold = reg.insert_socket(
                Socket::from(b),
                libc::AF_UNIX,
                stream_flags,
                0,
                env.meta.self_pid,
            );
            let res = reg.get_socket(cold.id()).unwrap();
            assert_eq!(res.base_socktype(), libc::SOCK_STREAM);

            let after_info = nif!(env, cbif_prim_socket_nif_info_0, []).unwrap();
            let after_counters = map_field(env, after_info, "counters").unwrap();
            let after_streams = map_field(env, after_counters, "num_tstreams")
                .and_then(RawWord::as_small)
                .unwrap();
            assert_eq!(after_streams, before_streams + 1);

            // EOF on a stream socket opened with numeric `SOCK_STREAM | SOCK_NONBLOCK`
            // must return `{error, closed}`, not an empty datagram `{ok, ...}`.
            drop(a);
            let s = alloc_socket_handle_word(env.ctx, &cold);
            let r = env.ctx.heap.alloc_local_ref(501);
            let got = nif!(
                env,
                cbif_prim_socket_nif_recvfrom_safe_4,
                [s, RawWord::small(0), RawWord::small(0), r]
            )
            .unwrap();
            assert_eq!(elems(env, got), [atom(env, "error"), atom(env, "closed")]);
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn sendmmsg_partial_acceptance_preserves_unsent_tail_messages() {
        with_socket_env(|env, reg| {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap();
            let client = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP)).unwrap();
            let _ = client.set_send_buffer_size(4096);
            client.connect(&addr.into()).unwrap();
            let (server, _) = listener.accept().unwrap();
            let _ = Socket::from(server).set_recv_buffer_size(4096);

            let s = adopt(
                env,
                reg,
                client,
                libc::AF_INET,
                libc::SOCK_STREAM,
                libc::IPPROTO_TCP,
            );
            let payload = alloc_binary_raw(&mut env.ctx.heap, &vec![b'z'; 4096]);
            let iov = alloc_list_words(env.ctx, &[payload]);
            let msg = alloc_map_from_raw_pairs(env.ctx, &[(atom(env, "iov"), iov)]);
            let msg_count = 128usize;
            let msgs = alloc_list_words(env.ctx, &vec![msg; msg_count]);
            let r = env.ctx.heap.alloc_local_ref(502);
            let got = nif!(
                env,
                cbif_prim_socket_nif_sendmmsg_4,
                [s, msgs, RawWord::small(0), r]
            )
            .unwrap();
            let [ok_tag, rest_list] = elems(env, got)[..] else {
                panic!("expected {{ok, PartialList}} under TCP sendmmsg backpressure, got {got:?}");
            };
            assert_eq!(ok_tag, RawWord::atom(ATOM_OK));
            let mut entries = Vec::new();
            let mut cur = rest_list;
            while let Some((hd, tl)) = env.ctx.as_cons(env.ctx.brand_raw(cur)) {
                let [idx, written] = elems(env, hd.raw(BIF_RAW))[..] else {
                    panic!("expected {{Index, Written}} tuple");
                };
                entries.push((
                    idx.as_small().expect("index small") as usize,
                    written.as_small().expect("written small") as usize,
                ));
                cur = tl.raw(BIF_RAW);
            }
            assert_eq!(cur, RawWord::NIL);
            assert!(
                !entries.is_empty(),
                "backpressured sendmmsg must report unsent tail"
            );
            // Every unsent tail index through `msg_count - 1` must be preserved.
            let last = entries.last().copied().unwrap();
            assert_eq!(last, (msg_count - 1, 0));
            // Indices must be strictly increasing up to `msg_count - 1` with no gaps.
            for win in entries.windows(2) {
                assert_eq!(win[0].0 + 1, win[1].0);
            }
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn sendfile_dup_failure_returns_emfile_without_running_inline() {
        if std::env::var_os("DREAMVM_EMFILE_ISOLATED").is_none() {
            let out = std::process::Command::new(std::env::current_exe().expect("current_exe"))
                .arg("--exact")
                .arg("net::core_inet::tests::sendfile_dup_failure_returns_emfile_without_running_inline")
                .arg("--nocapture")
                .env("DREAMVM_EMFILE_ISOLATED", "1")
                .output()
                .expect("spawn isolated EMFILE subprocess");
            assert!(
                out.status.success(),
                "isolated sendfile EMFILE test failed:\nstdout:\n{}\nstderr:\n{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            return;
        }

        with_socket_env(|env, reg| {
            let (a, _b) = std::os::unix::net::UnixStream::pair().unwrap();
            let cold = reg.insert_socket(
                Socket::from(a),
                libc::AF_UNIX,
                libc::SOCK_STREAM,
                0,
                env.meta.self_pid,
            );
            let res = reg.get_socket(cold.id()).unwrap();
            let file = std::fs::File::open("/dev/zero").unwrap();
            res.control().sendfile_source =
                Some(dreamvm_resources::SendfileSource::OsFd(file.into()));
            let s = alloc_socket_handle_word(env.ctx, &cold);
            let r = env.ctx.heap.alloc_local_ref(503);

            // Exhaust the per-process fd table (`RLIMIT_NOFILE = 256` with all slots
            // occupied) so `try_clone()` (`fcntl(F_DUPFD_CLOEXEC, 3)`) returns `EMFILE`.
            let saved_limit = rustix::process::getrlimit(rustix::process::Resource::Nofile);
            let mut lowered = saved_limit;
            lowered.current = Some(256);
            rustix::process::setrlimit(rustix::process::Resource::Nofile, lowered).unwrap();
            let mut filler = Vec::new();
            while let Ok(f) = std::fs::File::open("/dev/null") {
                filler.push(f);
            }
            let got = nif!(
                env,
                cbif_prim_socket_nif_sendfile_4,
                [s, r, RawWord::small(0), RawWord::small(16)]
            )
            .unwrap();
            drop(filler);
            rustix::process::setrlimit(rustix::process::Resource::Nofile, saved_limit).unwrap();

            assert_eq!(elems(env, got), [atom(env, "error"), atom(env, "emfile")]);
            assert!(
                !res.control()
                    .requests
                    .held_by_other(CoreRequestKind::Writer, RawWord::pid(901, 0)),
                "failed sendfile dup must not leave writers.current held"
            );
        });
    }

    #[test]
    fn prim_net_info_dirty_dispatch_raw_flowinfo_and_peeloff_validation() {
        with_socket_env(|env, reg| {
            // 1. `prim_net:nif_info/0` reports `netns => true` on Linux.
            let info = nif!(env, cbif_prim_net_nif_info_0, []).unwrap();
            assert_eq!(
                map_field(env, info, "netns"),
                Some(RawWord::atom(if cfg!(target_os = "linux") {
                    ATOM_TRUE
                } else {
                    ATOM_FALSE
                }))
            );

            // 2. `getservbyname`, `getservbyport`, and `getifaddrs` dispatch onto dirty I/O.
            let resources_key = env.meta.resources.table_id();
            let woke_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let woke_cb = Arc::clone(&woke_count);
            let _dirty_guard = dreamvm_nif::typed_bif::register_dirty_bif_waker(
                resources_key,
                Arc::new(AtomTable::with_bootstrap()),
                Arc::new(dreamvm_core_heap::cold_resources::SharedColdResourceTable::new()),
                Arc::new(move |_| {
                    woke_cb.fetch_add(1, Ordering::AcqRel);
                    true
                }),
                Arc::new(std::sync::atomic::AtomicUsize::new(1)),
            );
            let saved_pid = env.meta.self_pid;
            let pid1 = RawWord::pid(42, 0);
            let pid2 = RawWord::pid(43, 0);
            let pid3 = RawWord::pid(44, 0);
            let http = alloc_list_words(
                env.ctx,
                &[
                    RawWord::small(b'h' as i64),
                    RawWord::small(b't' as i64),
                    RawWord::small(b't' as i64),
                    RawWord::small(b'p' as i64),
                ],
            );
            let tcp = alloc_list_words(
                env.ctx,
                &[
                    RawWord::small(b't' as i64),
                    RawWord::small(b'c' as i64),
                    RawWord::small(b'p' as i64),
                ],
            );
            let empty_map = alloc_map_from_raw_pairs(env.ctx, &[]);
            env.meta.self_pid = pid1;
            let ret1 = cbif_prim_net_getservbyname_2(
                env,
                &[env.ctx.brand_raw(http), env.ctx.brand_raw(tcp)],
            );
            assert!(ret1.is_cold_outcome());
            assert!(matches!(
                *dreamvm_core_bif::yielding::take_pending_cold_outcome()
                    .expect("getservbyname dirty park trap"),
                dreamvm_core_bif::yielding::BifColdOutcome::Trap { .. }
            ));

            env.meta.self_pid = pid2;
            let ret2 = cbif_prim_net_getservbyport_2(
                env,
                &[
                    env.ctx.brand_raw(RawWord::small(80)),
                    env.ctx.brand_raw(tcp),
                ],
            );
            assert!(ret2.is_cold_outcome());
            assert!(matches!(
                *dreamvm_core_bif::yielding::take_pending_cold_outcome()
                    .expect("getservbyport dirty park trap"),
                dreamvm_core_bif::yielding::BifColdOutcome::Trap { .. }
            ));

            env.meta.self_pid = pid3;
            let ret3 = cbif_prim_net_getifaddrs_1(env, &[env.ctx.brand_raw(empty_map)]);
            assert!(ret3.is_cold_outcome());
            assert!(matches!(
                *dreamvm_core_bif::yielding::take_pending_cold_outcome()
                    .expect("getifaddrs dirty park trap"),
                dreamvm_core_bif::yielding::BifColdOutcome::Trap { .. }
            ));
            assert_eq!(
                dreamvm_nif::typed_bif::in_flight_dirty_bif_count(resources_key),
                3,
                "all three prim_net lookups must park onto the dirty I/O pool"
            );
            for pid in [pid1, pid2, pid3] {
                dreamvm_nif::typed_bif::on_actor_exit_dirty_bif(resources_key, pid);
            }
            assert_eq!(
                dreamvm_nif::typed_bif::in_flight_dirty_bif_count(resources_key),
                0
            );
            env.meta.self_pid = saved_pid;
            drop(_dirty_guard);
            let _ = woke_count;

            // 3. Concurrent thread-safe `getservbyname_lookup` / `getservbyport_lookup`.
            let threads: Vec<_> = (0..4)
                .map(|_| {
                    std::thread::spawn(|| {
                        for _ in 0..8 {
                            let _ =
                                crate::net::net_nif::getservbyname_lookup(c"http", Some(c"tcp"));
                            let _ = crate::net::net_nif::getservbyport_lookup(80, Some(c"tcp"));
                        }
                    })
                })
                .collect();
            for t in threads {
                t.join().expect("service lookup thread");
            }

            // 4. Raw `sin6_flowinfo` round-trip (no `htonl`/`ntohl` byte-swapping).
            let raw_flow: u32 = 0x0001_2345;
            let addr_v6 = env.ctx.heap.alloc_tuple(&[
                RawWord::small(0),
                RawWord::small(0),
                RawWord::small(0),
                RawWord::small(0),
                RawWord::small(0),
                RawWord::small(0),
                RawWord::small(0),
                RawWord::small(1),
            ]);
            let sa_map = alloc_map_from_raw_pairs(
                env.ctx,
                &[
                    (atom(env, "family"), atom(env, "inet6")),
                    (atom(env, "port"), RawWord::small(443)),
                    (atom(env, "addr"), addr_v6),
                    (atom(env, "flowinfo"), RawWord::small(i64::from(raw_flow))),
                    (atom(env, "scope_id"), RawWord::small(7)),
                ],
            );
            let sock_addr = decode_sockaddr(env.ctx, env.meta.atoms, sa_map).expect("decode v6");
            let encoded = encode_sockaddr(env.ctx, env.meta.atoms, &sock_addr);
            assert_eq!(
                map_field(env, encoded, "flowinfo"),
                Some(RawWord::small(i64::from(raw_flow)))
            );
            let owned_sa = crate::net::net_nif::SockAddrOwned::V6 {
                port: 443,
                segs: [0, 0, 0, 0, 0, 0, 0, 1],
                flowinfo: raw_flow,
                scope_id: 7,
            };
            let encoded_owned = encode_sockaddr_owned(env.ctx, env.meta.atoms, &owned_sa);
            assert_eq!(
                map_field(env, encoded_owned, "flowinfo"),
                Some(RawWord::small(i64::from(raw_flow)))
            );
            let (_, _, raw_back, _) =
                crate::net::raw_sockopt::sockaddr_v6_raw_fields(&sock_addr).expect("raw v6 fields");
            assert_eq!(raw_back, raw_flow);

            // 5. `nif_peeloff/2` validates arity, handle, assoc_id, and closed state.
            assert_eq!(
                cbif_prim_socket_nif_peeloff_2(env, &[]).into_result().err(),
                Some(BifErr::BadArity)
            );
            assert_eq!(
                nif!(
                    env,
                    cbif_prim_socket_nif_peeloff_2,
                    [atom(env, "not_a_sock"), RawWord::small(1)]
                ),
                Err(BifErr::BadArg)
            );
            let sock = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP)).unwrap();
            let s = adopt(
                env,
                reg,
                sock,
                libc::AF_INET,
                libc::SOCK_DGRAM,
                libc::IPPROTO_UDP,
            );
            assert_eq!(
                nif!(
                    env,
                    cbif_prim_socket_nif_peeloff_2,
                    [s, atom(env, "not_an_int")]
                ),
                Err(BifErr::BadArg)
            );
            let got = nif!(env, cbif_prim_socket_nif_peeloff_2, [s, RawWord::small(1)]).unwrap();
            assert_eq!(elems(env, got), [atom(env, "error"), atom(env, "enotsup")]);
            assert_eq!(
                nif!(env, cbif_prim_socket_nif_close_1, [s]),
                Ok(RawWord::atom(ATOM_OK))
            );
            let closed = nif!(env, cbif_prim_socket_nif_peeloff_2, [s, RawWord::small(1)]).unwrap();
            assert_eq!(
                elems(env, closed),
                [atom(env, "error"), atom(env, "closed")]
            );
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn on_process_exit_for_unrelated_pid_triggers_zero_reactor_wakeups() {
        with_socket_env(|env, reg| {
            let notes: Arc<Mutex<Vec<CoreSocketNotification>>> = Arc::new(Mutex::new(Vec::new()));
            let notes_sink = Arc::clone(&notes);
            reg.set_notification_sink(Some(Arc::new(move |n| {
                notes_sink.lock().unwrap().push(n);
            })));
            reg.ensure_reactor().unwrap();

            let mut pairs = Vec::new();
            let mut handles = Vec::new();
            for i in 0..4u64 {
                let (peer, local) = std::os::unix::net::UnixDatagram::pair().unwrap();
                let s = adopt(
                    env,
                    reg,
                    Socket::from(local),
                    libc::AF_UNIX,
                    libc::SOCK_DGRAM,
                    0,
                );
                let r = env.ctx.heap.alloc_local_ref(600 + i);
                assert_eq!(
                    nif!(
                        env,
                        cbif_prim_socket_nif_recv_4,
                        [s, RawWord::small(0), RawWord::small(0), r]
                    ),
                    Ok(atom(env, "select"))
                );
                pairs.push(peer);
                handles.push(s);
            }
            std::thread::sleep(Duration::from_millis(25));
            let wakeups_before = reg.reactor_poll_wakeups.load(Ordering::Acquire);
            for pid_num in 5000..5100 {
                assert_eq!(reg.on_process_exit(RawWord::pid(pid_num, 0)), 0);
            }
            std::thread::sleep(Duration::from_millis(25));
            assert_eq!(
                reg.reactor_poll_wakeups.load(Ordering::Acquire),
                wakeups_before,
                "unrelated process exits must cause zero reactor wakeups"
            );

            // Trigger readiness on just socket 2 across two cycles to verify incremental epoll.
            for cycle in 0..2u64 {
                notes.lock().unwrap().clear();
                pairs[2].send(b"ping").unwrap();
                let dl = std::time::Instant::now() + Duration::from_secs(2);
                while notes.lock().unwrap().is_empty() && std::time::Instant::now() < dl {
                    std::thread::sleep(Duration::from_millis(5));
                }
                assert_eq!(notes.lock().unwrap().len(), 1);
                let r = env.ctx.heap.alloc_local_ref(700 + cycle);
                let got = nif!(
                    env,
                    cbif_prim_socket_nif_recv_4,
                    [handles[2], RawWord::small(0), RawWord::small(0), r]
                )
                .unwrap();
                assert_eq!(elems(env, got)[0], RawWord::atom(ATOM_OK));
                let r_rearm = env.ctx.heap.alloc_local_ref(750 + cycle);
                assert_eq!(
                    nif!(
                        env,
                        cbif_prim_socket_nif_recv_4,
                        [handles[2], RawWord::small(0), RawWord::small(0), r_rearm]
                    ),
                    Ok(atom(env, "select"))
                );
            }
        });
    }

    /// A connected Unix socket in `reg` that is to send `len` immutable bytes.
    fn immutable_transfer(
        env: &mut CoreBifEnv<'_, '_, '_>,
        reg: &Arc<CoreSocketRegistry>,
        len: usize,
    ) -> (
        ColdRef,
        Arc<CoreSocketResource>,
        std::os::unix::net::UnixStream,
    ) {
        let (a, peer) = std::os::unix::net::UnixStream::pair().unwrap();
        a.set_nonblocking(true).unwrap();
        peer.set_nonblocking(true).unwrap();
        let cold = reg.insert_socket(
            Socket::from(a),
            libc::AF_UNIX,
            libc::SOCK_STREAM,
            0,
            env.meta.self_pid,
        );
        let res = reg.get_socket(cold.id()).unwrap();
        res.control().sendfile_source = Some(dreamvm_resources::SendfileSource::ImmutableBytes(
            vec![b'i'; len].into(),
        ));
        (cold, res, peer)
    }

    /// Starts `nif_sendfile/4` from `offset` to the end with handle `ref_id`.
    /// `Err` is a transfer that yielded.
    fn start_immutable(
        env: &mut CoreBifEnv<'_, '_, '_>,
        cold: &ColdRef,
        ref_id: u64,
        offset: usize,
    ) -> Result<RawWord, Box<dyn CoreYieldingBif>> {
        use dreamvm_core_bif::yielding::{BifColdOutcome, take_pending_cold_outcome};
        let s = alloc_socket_handle_word(env.ctx, cold);
        let r = env.ctx.heap.alloc_local_ref(ref_id);
        let offset = RawWord::small(offset as i64);
        let reply = nif!(
            env,
            cbif_prim_socket_nif_sendfile_4,
            [s, r, offset, RawWord::small(0)]
        );
        match take_pending_cold_outcome().map(|outcome| *outcome) {
            Some(BifColdOutcome::Yield { work, .. }) => Err(work),
            Some(_) => panic!("an unexpected outcome"),
            None => Ok(reply.expect("a reply")),
        }
    }

    fn step_immutable(
        env: &mut CoreBifEnv<'_, '_, '_>,
        work: &mut dyn CoreYieldingBif,
    ) -> Option<RawWord> {
        let mut roots = ProcWordVec::new_in(OriginAlloc::new());
        let mut table = ColdResourceTable::default();
        match work.step(env.ctx, env.meta.atoms, &mut table, &mut roots, 4_000) {
            CoreYieldStep::Yielded { .. } => None,
            CoreYieldStep::Complete { result, .. } => Some(result),
            _ => panic!("an unexpected step"),
        }
    }

    /// `{Tag, Sent}` of a finished transfer.
    fn run_immutable(
        env: &mut CoreBifEnv<'_, '_, '_>,
        cold: &ColdRef,
        ref_id: u64,
        offset: usize,
    ) -> (RawWord, usize) {
        let reply = start_immutable(env, cold, ref_id, offset).unwrap_or_else(|mut work| {
            loop {
                if let Some(reply) = step_immutable(env, work.as_mut()) {
                    break reply;
                }
            }
        });
        let [tag, sent] = elems(env, reply)[..] else {
            panic!("a pair");
        };
        (tag, sent.as_small().expect("a count") as usize)
    }

    fn writer_is_held(res: &CoreSocketResource) -> bool {
        let other = RawWord::pid(901, 0);
        let mut ctrl = res.control();
        ctrl.requests.held_by_other(CoreRequestKind::Writer, other)
    }

    #[test]
    fn immutable_sendfile_selects_only_when_the_socket_is_full() {
        use std::io::Read as _;
        with_socket_env(|env, reg| {
            let len = 4 << 20;
            let (cold, res, mut peer) = immutable_transfer(env, reg, len);
            let select = atom(env, "select");
            let (tag, mut offset) = run_immutable(env, &cold, 601, 0);
            assert_eq!(tag, select);
            assert!(
                offset > ImmutableSendfileYield::QUANTUM,
                "quanta go on until the socket is full, sent {offset}"
            );
            assert!(writer_is_held(&res));
            assert_eq!(res.control().selects.len(), 1);
            // Still full: nothing sent, and the source stays for the next call.
            assert_eq!(run_immutable(env, &cold, 602, offset), (select, 0));
            assert!(res.control().sendfile_source.is_some());

            let mut received = 0;
            let mut buf = vec![0; 1 << 16];
            let mut drain = |peer: &mut std::os::unix::net::UnixStream| {
                while let Ok(n @ 1..) = peer.read(&mut buf) {
                    received += n;
                }
                received
            };
            for ref_id in 603.. {
                drain(&mut peer);
                let (tag, sent) = run_immutable(env, &cold, ref_id, offset);
                offset += sent;
                if tag == RawWord::atom(ATOM_OK) {
                    break;
                }
                assert_eq!(tag, select);
            }
            assert_eq!((offset, drain(&mut peer)), (len, len));
            assert!(!writer_is_held(&res));
            assert!(res.control().sendfile_source.is_none());
        });
    }

    #[test]
    fn a_dropped_immutable_sendfile_passes_the_writer_turn_on() {
        with_socket_env(|env, reg| {
            let (cold, res, _peer) = immutable_transfer(env, reg, 4 << 20);
            let work = start_immutable(env, &cold, 611, 0).expect_err("a yield");
            let next = RawWord::pid(77, 0);
            let entry = res.enter_request(CoreRequestKind::Writer, next, 612);
            assert!(matches!(entry, requests::CoreRequestEntry::Queued));
            // The caller exits between its turns: first its requests are
            // dropped, then its parked call.
            assert!(
                res.control()
                    .requests
                    .drop_pid(env.meta.self_pid)
                    .is_empty()
            );
            drop(work);
            let mut ctrl = res.control();
            assert!(ctrl.sendfile_source.is_none());
            assert!(!ctrl.requests.held_by_other(CoreRequestKind::Writer, next));
            assert!(ctrl.selects.iter().any(|w| w.select_ref == 612));
        });
    }

    #[test]
    fn a_socket_closed_between_quanta_ends_its_immutable_sendfile() {
        with_socket_env(|env, reg| {
            let (cold, res, _peer) = immutable_transfer(env, reg, 4 << 20);
            let mut work = start_immutable(env, &cold, 621, 0).expect_err("a yield");
            reg.retire_socket(cold.id());
            let reply = step_immutable(env, work.as_mut()).expect("an end");
            assert_eq!(elems(env, reply), [atom(env, "error"), atom(env, "closed")]);
            assert!(res.control().sendfile_source.is_none());
            assert!(!writer_is_held(&res));
        });
    }

    /// A close marks the socket before it takes the descriptor away.
    #[test]
    fn an_immutable_sendfile_sends_nothing_once_a_close_has_begun() {
        use std::io::Read as _;
        with_socket_env(|env, reg| {
            let (cold, res, mut peer) = immutable_transfer(env, reg, 4 << 20);
            let mut work = start_immutable(env, &cold, 625, 0).expect_err("a yield");
            let mut buf = vec![0; 1 << 16];
            while let Ok(1..) = peer.read(&mut buf) {}
            res.control().closed = true;
            res.closed_flag.store(true, Ordering::Release);
            assert!(res.inner.lock().unwrap().is_some());
            let reply = step_immutable(env, work.as_mut()).expect("an end");
            assert_eq!(elems(env, reply), [atom(env, "error"), atom(env, "closed")]);
            let unread = peer.read(&mut buf).expect_err("nothing sent");
            assert_eq!(unread.kind(), io::ErrorKind::WouldBlock);
        });
    }

    #[test]
    fn sendfile_rejects_a_bad_select_handle_before_it_sends() {
        use std::io::Read as _;
        with_socket_env(|env, reg| {
            let (cold, res, mut peer) = immutable_transfer(env, reg, 16);
            let s = alloc_socket_handle_word(env.ctx, &cold);
            let (bad, zero) = (atom(env, "nowait"), RawWord::small(0));
            let four = nif!(env, cbif_prim_socket_nif_sendfile_4, [s, bad, zero, zero]);
            assert_eq!(four, Err(BifErr::BadArg));
            let five = nif!(
                env,
                cbif_prim_socket_nif_sendfile_5,
                [s, bad, zero, zero, zero]
            );
            assert_eq!(five, Err(BifErr::BadArg));
            assert!(!writer_is_held(&res));
            assert!(res.control().sendfile_source.is_some());
            let sent = peer.read(&mut [0; 16]);
            assert_eq!(sent.unwrap_err().kind(), io::ErrorKind::WouldBlock);
        });
    }

    /// A `dup => false` socket on a donor, about to send immutable bytes.
    #[cfg(target_os = "linux")]
    fn borrowed_transfer(
        reg: &Arc<CoreSocketRegistry>,
    ) -> (
        ColdRef,
        Arc<CoreSocketResource>,
        std::os::fd::OwnedFd,
        std::os::unix::net::UnixStream,
    ) {
        let (donor, peer) = std::os::unix::net::UnixStream::pair().unwrap();
        donor.set_nonblocking(true).unwrap();
        peer.set_nonblocking(true).unwrap();
        let cold = publish_nodup(reg, donor.as_raw_fd());
        let res = reg.get_socket(cold.id()).unwrap();
        res.control().sendfile_source = Some(dreamvm_resources::SendfileSource::ImmutableBytes(
            vec![b'i'; 4 << 20].into(),
        ));
        (cold, res, donor.into(), peer)
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn an_immutable_sendfile_never_sends_on_a_reused_donor() {
        use std::io::Read as _;
        with_socket_env(|env, reg| {
            let ebadf = [atom(env, "error"), atom(env, "ebadf")];
            // The number is reused between two quanta, by a blocking socket.
            let (cold, res, mut donor, mut peer) = borrowed_transfer(reg);
            let mut work = start_immutable(env, &cold, 641, 0).expect_err("a yield");
            let (other, mut other_peer) = std::os::unix::net::UnixStream::pair().unwrap();
            other_peer.set_nonblocking(true).unwrap();
            rustix::io::dup2(&other, &mut donor).unwrap();
            let reply = step_immutable(env, work.as_mut()).expect("an end");
            assert_eq!(elems(env, reply), ebadf);
            assert!(res.control().sendfile_source.is_none());
            assert!(!writer_is_held(&res));
            drop(work);
            let mut got = Vec::new();
            peer.read_to_end(&mut got).expect("the pin is gone too");
            assert_eq!(got.len(), ImmutableSendfileYield::QUANTUM);

            // It is reused before the call.
            let (cold, res, mut donor, _peer) = borrowed_transfer(reg);
            rustix::io::dup2(&other, &mut donor).unwrap();
            let reply = start_immutable(env, &cold, 642, 0);
            let reply = reply.unwrap_or_else(|_| panic!("an end"));
            assert_eq!(elems(env, reply), ebadf);
            assert!(!writer_is_held(&res));
            let sent = other_peer.read(&mut [0; 16]);
            assert_eq!(sent.unwrap_err().kind(), io::ErrorKind::WouldBlock);
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn an_immutable_sendfile_does_not_block_on_a_blocking_donor() {
        with_socket_env(|env, reg| {
            let (cold, _res, donor, _peer) = borrowed_transfer(reg);
            rustix::io::ioctl_fionbio(&donor, false).unwrap();
            let (tag, sent) = run_immutable(env, &cold, 651, 0);
            assert_eq!(tag, atom(env, "select"));
            assert!((1..4 << 20).contains(&sent), "sent {sent}");
        });
    }

    #[test]
    fn sendfile_checks_its_range_before_the_writer_queue() {
        use std::io::Read as _;
        with_socket_env(|env, reg| {
            let (cold, res, mut peer) = immutable_transfer(env, reg, 16);
            let other = RawWord::pid(901, 0);
            res.enter_request(CoreRequestKind::Writer, other, 661);
            let s = alloc_socket_handle_word(env.ctx, &cold);
            let r = env.ctx.heap.alloc_local_ref(662);
            let zero = RawWord::small(0);
            let wide = dreamvm_core_heap::bigint::from_u128(&mut env.ctx.heap, 1 << 64);
            let half = from_u64(&mut env.ctx.heap, 1 << 63);
            let (negative, no_integer) = (RawWord::small(-1), atom(env, "x"));
            let call = |env: &mut CoreBifEnv<'_, '_, '_>, offset, count| {
                nif!(env, cbif_prim_socket_nif_sendfile_4, [s, r, offset, count])
            };
            for (offset, count, bad) in [
                (zero, wide, wide),
                (zero, negative, negative),
                (half, zero, half),
                (half, wide, half),
            ] {
                let reply = call(env, offset, count).expect("a reply");
                let [invalid, range] = elems(env, reply)[..] else {
                    panic!("a pair");
                };
                assert_eq!(invalid, atom(env, "invalid"));
                assert_eq!(elems(env, range), [atom(env, "integer_range"), bad]);
            }
            assert_eq!(call(env, half, no_integer), Err(BifErr::BadArg));
            assert_eq!(call(env, zero, half), Ok(atom(env, "select")));
            res.control().requests.drop_pid(env.meta.self_pid);
            res.control().requests.drop_pid(other);

            // A count past the end sends what there is.
            let r = env.ctx.heap.alloc_local_ref(663);
            let reply = nif!(env, cbif_prim_socket_nif_sendfile_4, [s, r, zero, half]);
            let sent = elems(env, reply.expect("a reply"));
            assert_eq!(sent, [RawWord::atom(ATOM_OK), RawWord::small(16)]);
            assert_eq!(peer.read(&mut [0; 32]).unwrap(), 16);
            // The range is checked on a closed socket too.
            reg.retire_socket(cold.id());
            let reply = nif!(env, cbif_prim_socket_nif_sendfile_4, [s, r, zero, wide]);
            assert_eq!(elems(env, reply.expect("a reply"))[0], atom(env, "invalid"));
        });
    }

    #[test]
    fn a_collected_socket_tells_its_monitors_once() {
        with_socket_env(|_env, reg| {
            let notes = Arc::new(Mutex::new(Vec::new()));
            let seen = Arc::clone(&notes);
            let table = reg.cold_table().clone();
            reg.set_notification_sink(Some(Arc::new(move |note| {
                if let CoreSocketNotification::Down {
                    target_pid,
                    mon_ref,
                    sock,
                    reason,
                } = note
                {
                    // What the message's socket term holds on to.
                    let held = table.custody(sock).expect("a socket");
                    let down = (target_pid, mon_ref, reason);
                    seen.lock().unwrap().push((down, held));
                }
            })));
            let watcher = RawWord::pid(78, 0);
            let open = || {
                let (a, _) = std::os::unix::net::UnixStream::pair().unwrap();
                let (domain, kind) = (libc::AF_UNIX, libc::SOCK_STREAM);
                reg.insert_socket(Socket::from(a), domain, kind, 0, RawWord::pid(79, 0))
            };
            let (collected, closed) = (open(), open());
            for (sock, mon_ref) in [(&collected, 671), (&collected, 672), (&closed, 673)] {
                let outcome = reg.monitor_socket(sock.id(), watcher, mon_ref);
                assert_eq!(outcome, CoreSocketMonitor::Attached);
            }
            assert!(reg.demonitor_socket(collected.id(), 672));
            let id = collected.id();
            drop(collected);
            let (down, reported) = notes.lock().unwrap().pop().expect("a 'DOWN'");
            assert_eq!(down, (watcher, 671, "closed"));
            assert!(notes.lock().unwrap().is_empty());
            // The message names a closed socket, for as long as it is kept.
            let again = reg.monitor_socket(reported.id(), watcher, 675);
            assert_eq!(again, CoreSocketMonitor::Closed);
            assert_eq!(reg.closed_socket_count(), 1);
            drop(reported);
            assert_eq!(reg.closed_socket_count(), 0);
            // Nothing tells the retired handle from that of another table.
            let gone = reg.monitor_socket(id, watcher, 674);
            assert_eq!(gone, CoreSocketMonitor::NotASocket);
            reg.retire_socket(closed.id());
            drop(closed);
            assert_eq!(notes.lock().unwrap().len(), 1);
        });
    }

    #[test]
    fn a_monitor_on_a_closed_socket_is_refused_without_a_message() {
        with_socket_env(|env, reg| {
            let (cold, _res, _peer) = immutable_transfer(env, reg, 1);
            let notes = Arc::new(Mutex::new(Vec::new()));
            let seen = Arc::clone(&notes);
            reg.set_notification_sink(Some(Arc::new(move |note| seen.lock().unwrap().push(note))));
            let watcher = RawWord::pid(78, 0);
            let monitor = |mon_ref| reg.monitor_socket(cold.id(), watcher, mon_ref);
            assert_eq!(monitor(631), CoreSocketMonitor::Attached);
            reg.retire_socket(cold.id());
            assert_eq!(monitor(632), CoreSocketMonitor::Closed);
            let downs: Vec<u64> = notes
                .lock()
                .unwrap()
                .iter()
                .filter_map(|note| match note {
                    CoreSocketNotification::Down { mon_ref, .. } => Some(*mon_ref),
                    _ => None,
                })
                .collect();
            assert_eq!(downs, [631]);
        });
    }

    fn list_len(env: &CoreBifEnv<'_, '_, '_>, mut list: RawWord) -> usize {
        let mut len = 0;
        while let Some((_, tail)) = env.ctx.as_cons(env.ctx.brand_raw(list)) {
            len += 1;
            list = tail.raw(BIF_RAW);
        }
        len
    }

    /// A TCP socket owned by the calling process, and its handle.
    fn adopt_tcp(env: &mut CoreBifEnv<'_, '_, '_>, reg: &Arc<CoreSocketRegistry>) -> RawWord {
        let sock = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP)).unwrap();
        adopt(
            env,
            reg,
            sock,
            libc::AF_INET,
            libc::SOCK_STREAM,
            libc::IPPROTO_TCP,
        )
    }

    #[test]
    fn closing_a_closed_socket_is_refused_and_finalizing_needs_a_prior_close() {
        use dreamvm_core_bif::yielding::{BifColdOutcome, take_pending_cold_outcome};

        with_socket_env(|env, reg| {
            let s = adopt_tcp(env, reg);
            let ok = RawWord::atom(ATOM_OK);

            // `essio_fin_close` raises `{invalid, state}` for a socket that
            // is not closing.
            let _ = take_pending_cold_outcome();
            let args = [env.ctx.brand_raw(s)];
            assert!(cbif_prim_socket_nif_finalize_close_1(env, &args).is_cold_outcome());
            match take_pending_cold_outcome().as_deref() {
                Some(BifColdOutcome::Exception {
                    class: ExcClass::Error,
                    reason_raw,
                    ..
                }) => assert_eq!(
                    elems(env, *reason_raw),
                    [atom(env, "invalid"), atom(env, "state")]
                ),
                other => panic!("expected error:{{invalid, state}}, got {other:?}"),
            }
            assert_eq!(reg.open_socket_count(), 1, "finalize must not close");

            assert_eq!(nif!(env, cbif_prim_socket_nif_close_1, [s]), Ok(ok));
            assert_eq!(reg.open_socket_count(), 0);
            let again = nif!(env, cbif_prim_socket_nif_close_1, [s]).unwrap();
            assert_eq!(elems(env, again), [atom(env, "error"), atom(env, "closed")]);
            // The close that `socket:close/1` admitted completes, once.
            assert_eq!(
                nif!(env, cbif_prim_socket_nif_finalize_close_1, [s]),
                Ok(ok)
            );
            let again = nif!(env, cbif_prim_socket_nif_finalize_close_1, [s]).unwrap();
            assert_eq!(elems(env, again), [atom(env, "error"), atom(env, "closed")]);

            let bogus = atom(env, "bogus");
            assert_eq!(
                nif!(env, cbif_prim_socket_nif_close_1, [bogus]),
                Err(BifErr::BadArg)
            );
            assert_eq!(
                nif!(env, cbif_prim_socket_nif_finalize_close_1, [bogus]),
                Err(BifErr::BadArg)
            );
        });
    }

    #[test]
    fn only_the_close_that_took_the_socket_finalizes_it() {
        with_socket_env(|env, reg| {
            let ok = RawWord::atom(ATOM_OK);
            // A closed-by-owner-exit tombstone is nobody's to finalize.
            let s = adopt_tcp(env, reg);
            reg.on_process_exit(env.meta.self_pid);
            let got = nif!(env, cbif_prim_socket_nif_finalize_close_1, [s]).unwrap();
            assert_eq!(elems(env, got), [atom(env, "error"), atom(env, "closed")]);
            let got = nif!(env, cbif_prim_socket_nif_close_1, [s]).unwrap();
            assert_eq!(elems(env, got), [atom(env, "error"), atom(env, "closed")]);

            // Of racing closes exactly one is the closer, and it finalizes once.
            let closer = env.meta.self_pid;
            for _ in 0..32 {
                let s = adopt_tcp(env, reg);
                let id = extract_socket_handle(env.ctx, env.meta.atoms, s).unwrap();
                let barrier = std::sync::Barrier::new(8);
                let won = std::thread::scope(|scope| {
                    let racers: Vec<_> = (0..8)
                        .map(|_| {
                            scope.spawn(|| {
                                barrier.wait();
                                reg.close_by_caller(id, closer)
                            })
                        })
                        .collect();
                    racers
                        .into_iter()
                        .filter_map(|racer| racer.join().unwrap().then_some(()))
                        .count()
                });
                assert_eq!(won, 1, "one close takes the socket");
                assert_eq!(
                    nif!(env, cbif_prim_socket_nif_finalize_close_1, [s]),
                    Ok(ok)
                );
                let got = nif!(env, cbif_prim_socket_nif_finalize_close_1, [s]).unwrap();
                assert_eq!(elems(env, got), [atom(env, "error"), atom(env, "closed")]);
            }
        });
    }

    #[test]
    fn only_the_closing_process_finalizes_its_close() {
        use dreamvm_core_bif::yielding::{BifColdOutcome, take_pending_cold_outcome};

        with_socket_env(|env, reg| {
            let ok = RawWord::atom(ATOM_OK);
            let closer = env.meta.self_pid;
            let s = adopt_tcp(env, reg);
            assert_eq!(nif!(env, cbif_prim_socket_nif_close_1, [s]), Ok(ok));

            // Another process cannot consume the closer's finalization
            // (`essio_fin_close` raises `{invalid, state}` for it).
            env.meta.self_pid = RawWord::small(2);
            let _ = take_pending_cold_outcome();
            let args = [env.ctx.brand_raw(s)];
            assert!(cbif_prim_socket_nif_finalize_close_1(env, &args).is_cold_outcome());
            match take_pending_cold_outcome().as_deref() {
                Some(BifColdOutcome::Exception {
                    class: ExcClass::Error,
                    reason_raw,
                    ..
                }) => assert_eq!(
                    elems(env, *reason_raw),
                    [atom(env, "invalid"), atom(env, "state")]
                ),
                other => panic!("expected error:{{invalid, state}}, got {other:?}"),
            }

            // The closer still finalizes once, then sees `{error, closed}`.
            env.meta.self_pid = closer;
            assert_eq!(
                nif!(env, cbif_prim_socket_nif_finalize_close_1, [s]),
                Ok(ok)
            );
            let again = nif!(env, cbif_prim_socket_nif_finalize_close_1, [s]).unwrap();
            assert_eq!(elems(env, again), [atom(env, "error"), atom(env, "closed")]);
        });
    }

    #[test]
    fn a_handle_of_another_kind_never_resolves_to_a_socket() {
        with_socket_env(|env, reg| {
            let s = adopt_tcp(env, reg);
            let id = extract_socket_handle(env.ctx, env.meta.atoms, s).unwrap();
            let forged = ColdHandleId {
                kind: ColdKind::MagicRef,
                ..id
            };
            assert!(reg.get_socket(id).is_some());
            assert!(reg.get_socket(forged).is_none());
            assert!(reg.get_closed_info(forged).is_none());
            reg.retire_socket(id);
            assert!(reg.get_closed_info(id).is_some());
            assert!(reg.get_closed_info(forged).is_none());
        });
    }

    #[test]
    fn supports_answers_an_empty_list_for_a_key_it_does_not_name() {
        with_socket_env(|env, _reg| {
            for key in [
                RawWord::small(1),
                RawWord::NIL,
                atom(env, "nonsense"),
                env.ctx.heap.alloc_local_ref(7),
            ] {
                assert_eq!(
                    nif!(env, cbif_prim_socket_nif_supports_1, [key]),
                    Ok(RawWord::NIL)
                );
            }
        });
    }

    #[test]
    fn the_registry_option_can_only_be_turned_on() {
        with_socket_env(|env, reg| {
            let notes = Arc::new(Mutex::new(Vec::new()));
            let seen = Arc::clone(&notes);
            reg.set_notification_sink(Some(Arc::new(move |note| seen.lock().unwrap().push(note))));
            let s = adopt_tcp(env, reg);
            let res = reg.get_socket(extract_socket_handle(env.ctx, env.meta.atoms, s).unwrap());
            let res = res.unwrap();
            let (otp, zero) = (atom(env, "otp"), RawWord::small(0));
            let set = |env: &mut CoreBifEnv<'_, '_, '_>, value| {
                nif!(
                    env,
                    cbif_prim_socket_nif_setopt_5,
                    [s, otp, RawWord::small(1010), value, zero]
                )
                .unwrap()
            };
            let (on, off) = (RawWord::atom(ATOM_TRUE), RawWord::atom(ATOM_FALSE));
            let invalid_value = |env: &CoreBifEnv<'_, '_, '_>, got| {
                elems(env, got) == [atom(env, "invalid"), atom(env, "value")]
            };

            res.control().otp_opts.use_registry = false;
            let got = set(env, off);
            assert!(invalid_value(env, got), "disabling is refused");
            assert!(!res.control().otp_opts.use_registry);
            assert!(notes.lock().unwrap().is_empty());

            assert_eq!(set(env, on), RawWord::atom(ATOM_OK));
            assert!(res.control().otp_opts.use_registry);
            assert_eq!(notes.lock().unwrap().len(), 1, "enabling registers once");
            assert_eq!(set(env, on), RawWord::atom(ATOM_OK));
            assert_eq!(notes.lock().unwrap().len(), 1);

            let got = set(env, off);
            assert!(invalid_value(env, got), "an enabled socket stays enabled");
            assert!(res.control().otp_opts.use_registry);
        });
    }

    #[test]
    fn a_raw_option_value_beyond_the_iodata_cap_is_a_system_limit() {
        with_socket_env(|env, reg| {
            let s = adopt_tcp(env, reg);
            let chunk = vec![0u8; 1 << 20];
            let bin = alloc_binary_raw(&mut env.ctx.heap, &chunk);
            let list = alloc_list_words(env.ctx, &vec![bin; MAX_INET_IO_BYTES / chunk.len() + 1]);
            let (level, opt) = (
                RawWord::small(i64::from(libc::SOL_SOCKET)),
                RawWord::small(i64::from(libc::SO_SNDBUF)),
            );
            assert_eq!(
                nif!(
                    env,
                    cbif_prim_socket_nif_setopt_5,
                    [s, level, opt, list, RawWord::small(1)]
                ),
                Err(BifErr::SystemLimit)
            );
            // So is a binary of that size.
            let huge = alloc_binary_raw(&mut env.ctx.heap, &vec![0u8; MAX_INET_IO_BYTES + 1]);
            assert_eq!(
                nif!(
                    env,
                    cbif_prim_socket_nif_setopt_5,
                    [s, level, opt, huge, RawWord::small(1)]
                ),
                Err(BifErr::SystemLimit)
            );
            // A list that is no iodata is still the option's own value error.
            let junk = alloc_list_words(env.ctx, &[atom(env, "junk")]);
            let got = nif!(
                env,
                cbif_prim_socket_nif_setopt_5,
                [s, level, opt, junk, RawWord::small(1)]
            )
            .unwrap();
            let [error, detail] = elems(env, got)[..] else {
                panic!("expected an error tuple");
            };
            assert_eq!(error, atom(env, "error"));
            assert_eq!(
                elems(env, detail),
                [atom(env, "invalid"), atom(env, "value")]
            );
        });
    }

    #[test]
    fn plural_name_calls_check_their_association_argument() {
        with_socket_env(|env, reg| {
            let s = adopt_tcp(env, reg);
            let zero = RawWord::small(0);
            let got = nif!(env, cbif_prim_socket_nif_socknames_2, [s, zero]).unwrap();
            let [ok, addrs] = elems(env, got)[..] else {
                panic!("expected {{ok, Addrs}}");
            };
            assert_eq!(ok, RawWord::atom(ATOM_OK));
            assert_eq!(list_len(env, addrs), 1);

            let word = atom(env, "assoc");
            let huge = RawWord::small(1 << 40);
            for names in [
                cbif_prim_socket_nif_socknames_2,
                cbif_prim_socket_nif_peernames_2,
            ] {
                let args = [env.ctx.brand_raw(s), env.ctx.brand_raw(word)];
                assert_eq!(names(env, &args).into_result(), Err(BifErr::BadArg));
                let args = [env.ctx.brand_raw(s), env.ctx.brand_raw(huge)];
                let got = names(env, &args).into_result().unwrap().raw(BIF_RAW);
                let [invalid, range] = elems(env, got)[..] else {
                    panic!("expected an integer_range tuple");
                };
                assert_eq!(invalid, atom(env, "invalid"));
                assert_eq!(elems(env, range)[0], atom(env, "integer_range"));
                // The socket is checked before the association.
                let bogus = atom(env, "bogus");
                let args = [env.ctx.brand_raw(bogus), env.ctx.brand_raw(word)];
                assert_eq!(names(env, &args).into_result(), Err(BifErr::BadArg));
            }
        });
    }

    #[test]
    fn the_association_is_checked_before_a_closed_socket_is_refused() {
        with_socket_env(|env, reg| {
            let s = adopt_tcp(env, reg);
            // `sctp_assoc_t` is read as a signed or an unsigned 32-bit integer.
            for assoc in [i64::from(i32::MIN), 0, i64::from(u32::MAX)] {
                let got = nif!(
                    env,
                    cbif_prim_socket_nif_socknames_2,
                    [s, RawWord::small(assoc)]
                )
                .unwrap();
                assert_eq!(elems(env, got)[0], RawWord::atom(ATOM_OK), "{assoc}");
            }
            let beyond = RawWord::small(i64::from(u32::MAX) + 1);
            let below = RawWord::small(i64::from(i32::MIN) - 1);
            let word = atom(env, "assoc");
            nif!(env, cbif_prim_socket_nif_close_1, [s]).unwrap();
            for names in [
                cbif_prim_socket_nif_socknames_2,
                cbif_prim_socket_nif_peernames_2,
            ] {
                for bad in [beyond, below] {
                    let args = [env.ctx.brand_raw(s), env.ctx.brand_raw(bad)];
                    let got = names(env, &args).into_result().unwrap().raw(BIF_RAW);
                    let [invalid, range] = elems(env, got)[..] else {
                        panic!("expected an integer_range tuple");
                    };
                    assert_eq!(invalid, atom(env, "invalid"));
                    assert_eq!(elems(env, range)[0], atom(env, "integer_range"));
                }
                let args = [env.ctx.brand_raw(s), env.ctx.brand_raw(word)];
                assert_eq!(names(env, &args).into_result(), Err(BifErr::BadArg));
                let args = [env.ctx.brand_raw(s), env.ctx.brand_raw(RawWord::small(0))];
                let got = names(env, &args).into_result().unwrap().raw(BIF_RAW);
                assert_eq!(elems(env, got), [atom(env, "error"), atom(env, "closed")]);
            }
        });
    }

    #[test]
    fn the_interface_table_keeps_a_data_error_apart_from_a_resource_limit() {
        with_socket_env(|env, _reg| {
            let got = if_names_reply(env, SelectedIfNamesHost::SystemLimit);
            assert_eq!(got.into_result(), Err(BifErr::SystemLimit));
            let got = if_names_reply(env, SelectedIfNamesHost::Corrupt)
                .into_result()
                .unwrap()
                .raw(BIF_RAW);
            assert_eq!(elems(env, got), [atom(env, "error"), atom(env, "eio")]);
            let got = if_names_reply(env, SelectedIfNamesHost::Error("enomem"))
                .into_result()
                .unwrap()
                .raw(BIF_RAW);
            assert_eq!(elems(env, got), [atom(env, "error"), atom(env, "enomem")]);
        });
    }

    #[test]
    fn sendmsg_sends_its_vector_argument_not_the_iov_kept_in_the_message() {
        with_socket_env(|env, reg| {
            let (s, mut peer) = adopt_unix_pair(env, reg, libc::SOCK_STREAM);
            let (zero, nil) = (RawWord::small(0), RawWord::NIL);
            let stale = alloc_binary_raw(&mut env.ctx.heap, b"stale");
            let kept = alloc_list_words(env.ctx, &[stale]);
            let fresh = alloc_binary_raw(&mut env.ctx.heap, b"fresh");
            let rest = alloc_list_words(env.ctx, &[fresh]);
            let iov = atom(env, "iov");
            for (n, with_ctrl) in [(70, false), (71, true)] {
                let mut pairs = vec![(iov, kept)];
                if with_ctrl {
                    pairs.push((atom(env, "ctrl"), nil));
                }
                let msg = alloc_map_from_raw_pairs(env.ctx, &pairs);
                let r = env.ctx.heap.alloc_local_ref(n);
                assert_eq!(
                    nif!(env, cbif_prim_socket_nif_sendmsg_5, [s, msg, zero, r, rest]),
                    Ok(RawWord::atom(ATOM_OK))
                );
                let mut got = [0u8; 5];
                std::io::Read::read_exact(&mut peer, &mut got).unwrap();
                assert_eq!(&got, b"fresh", "ctrl: {with_ctrl}");
            }
            let not_a_map = RawWord::small(1);
            let r = env.ctx.heap.alloc_local_ref(72);
            assert_eq!(
                nif!(
                    env,
                    cbif_prim_socket_nif_sendmsg_5,
                    [s, not_a_map, zero, r, rest]
                ),
                Err(BifErr::BadArg)
            );
        });
    }

    #[test]
    fn a_denied_sendmsg_is_audited_after_the_socket_lock_is_released() {
        with_socket_env(|env, reg| {
            let (s, _peer) = adopt_unix_pair(env, reg, libc::SOCK_STREAM);
            let res = reg.get_socket(extract_socket_handle(env.ctx, env.meta.atoms, s).unwrap());
            let res = res.unwrap();
            let lock_was_free = Arc::new(AtomicU64::new(0));
            let (probe, seen) = (Arc::clone(&res), Arc::clone(&lock_was_free));
            reg.set_net_policy(CoreNetPolicy::DenyAll {
                audit: Some(Arc::new(move |_op, _target| {
                    seen.fetch_add(u64::from(probe.inner.try_lock().is_ok()), Ordering::SeqCst);
                })),
            });
            let bin = alloc_binary_raw(&mut env.ctx.heap, b"x");
            let iov = alloc_list_words(env.ctx, &[bin]);
            let ctrl = atom(env, "ctrl");
            let plain = alloc_map_from_raw_pairs(env.ctx, &[]);
            let controlled = alloc_map_from_raw_pairs(env.ctx, &[(ctrl, RawWord::NIL)]);
            for (n, msg) in [(73, plain), (82, controlled)] {
                let r = env.ctx.heap.alloc_local_ref(n);
                let got = nif!(
                    env,
                    cbif_prim_socket_nif_sendmsg_5,
                    [s, msg, RawWord::small(0), r, iov]
                )
                .unwrap();
                assert_eq!(elems(env, got), [atom(env, "error"), atom(env, "eacces")]);
            }
            assert_eq!(lock_was_free.load(Ordering::SeqCst), 2);
        });
    }

    #[test]
    fn a_sendmsg_without_an_address_is_checked_against_the_peer_it_goes_to() {
        use std::net::UdpSocket;

        with_socket_env(|env, reg| {
            let timeout = Some(std::time::Duration::from_secs(10));
            let allowed = UdpSocket::bind("127.0.0.1:0").unwrap();
            let denied = UdpSocket::bind("127.0.0.1:0").unwrap();
            allowed.set_read_timeout(timeout).unwrap();
            denied
                .set_read_timeout(Some(std::time::Duration::from_millis(50)))
                .unwrap();
            let (allowed_addr, denied_addr) =
                (allowed.local_addr().unwrap(), denied.local_addr().unwrap());
            let audited = Arc::new(Mutex::new(Vec::new()));
            let seen = Arc::clone(&audited);
            reg.set_net_policy(CoreNetPolicy::EgressAllowlist {
                cidrs: Arc::from(vec![IpCidr::parse("127.0.0.0/8").unwrap()]),
                allow_ports: Arc::from(vec![allowed_addr.port()]),
                allow_loopback_bind: true,
                max_connects: u64::MAX,
                connect_count: Arc::new(AtomicU64::new(0)),
                audit: Some(Arc::new(move |op, target| {
                    seen.lock().unwrap().push(format!("{op} {target}"));
                })),
            });
            let sock = Socket::new(Domain::IPV4, Type::DGRAM, None).unwrap();
            sock.connect(&denied_addr.into()).unwrap();
            let s = adopt(env, reg, sock, libc::AF_INET, libc::SOCK_DGRAM, 0);
            let res = reg
                .get_socket(extract_socket_handle(env.ctx, env.meta.atoms, s).unwrap())
                .unwrap();
            let bin = alloc_binary_raw(&mut env.ctx.heap, b"hi");
            let iov = alloc_list_words(env.ctx, &[bin]);
            let msg = alloc_map_from_raw_pairs(env.ctx, &[]);
            let send = |env: &mut CoreBifEnv<'_, '_, '_>, n| {
                let r = env.ctx.heap.alloc_local_ref(n);
                nif!(
                    env,
                    cbif_prim_socket_nif_sendmsg_5,
                    [s, msg, RawWord::small(0), r, iov]
                )
                .unwrap()
            };

            // The datagram goes to the peer the socket has now, which the
            // policy refuses; nothing leaves.
            let got = send(env, 83);
            assert_eq!(elems(env, got), [atom(env, "error"), atom(env, "eacces")]);
            assert_eq!(*audited.lock().unwrap(), [format!("sendmsg {denied_addr}")]);
            assert!(denied.recv(&mut [0u8; 8]).is_err());

            // After a reconnect to an allowed peer it is that peer that is
            // checked, and that peer that receives it.
            res.inner
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .connect(&allowed_addr.into())
                .unwrap();
            assert_eq!(send(env, 84), RawWord::atom(ATOM_OK));
            let mut got = [0u8; 8];
            assert_eq!(allowed.recv(&mut got).unwrap(), 2);
            assert_eq!(&got[..2], b"hi");
            assert_eq!(audited.lock().unwrap().len(), 1);
        });
    }

    #[test]
    fn a_connected_sendmsg_does_not_spend_the_connect_allowance_again() {
        use std::net::UdpSocket;

        with_socket_env(|env, reg| {
            let allowed = UdpSocket::bind("127.0.0.1:0").unwrap();
            let blocked = UdpSocket::bind("127.0.0.1:0").unwrap();
            allowed
                .set_read_timeout(Some(std::time::Duration::from_secs(10)))
                .unwrap();
            let (allowed_addr, blocked_addr) =
                (allowed.local_addr().unwrap(), blocked.local_addr().unwrap());
            // The one connection `connect` was allowed is spent already.
            let connect_count = Arc::new(AtomicU64::new(1));
            reg.set_net_policy(CoreNetPolicy::EgressAllowlist {
                cidrs: Arc::from(vec![IpCidr::parse("127.0.0.0/8").unwrap()]),
                allow_ports: Arc::from(vec![allowed_addr.port()]),
                allow_loopback_bind: true,
                max_connects: 1,
                connect_count: Arc::clone(&connect_count),
                audit: None,
            });
            let sock = Socket::new(Domain::IPV4, Type::DGRAM, None).unwrap();
            sock.connect(&allowed_addr.into()).unwrap();
            let s = adopt(env, reg, sock, libc::AF_INET, libc::SOCK_DGRAM, 0);
            let res = reg
                .get_socket(extract_socket_handle(env.ctx, env.meta.atoms, s).unwrap())
                .unwrap();
            let bin = alloc_binary_raw(&mut env.ctx.heap, b"hi");
            let iov = alloc_list_words(env.ctx, &[bin]);
            let plain = alloc_map_from_raw_pairs(env.ctx, &[]);

            for n in [85, 86] {
                let r = env.ctx.heap.alloc_local_ref(n);
                assert_eq!(
                    nif!(
                        env,
                        cbif_prim_socket_nif_sendmsg_5,
                        [s, plain, RawWord::small(0), r, iov]
                    ),
                    Ok(RawWord::atom(ATOM_OK)),
                    "plain sendmsg {n} to the connected peer"
                );
                assert_eq!(allowed.recv(&mut [0u8; 8]).unwrap(), 2);
            }
            assert_eq!(connect_count.load(Ordering::SeqCst), 1);
            assert_eq!(res.snapshot_counters().write_tries, 2);

            // A peer the policy refuses is still refused, and a refused send
            // is not a tried write.
            let addr = alloc_map_from_raw_pairs(
                env.ctx,
                &[
                    (atom(env, "family"), atom(env, "inet")),
                    (atom(env, "addr"), atom(env, "loopback")),
                    (
                        atom(env, "port"),
                        RawWord::small(i64::from(blocked_addr.port())),
                    ),
                ],
            );
            let to_blocked = alloc_map_from_raw_pairs(env.ctx, &[(atom(env, "addr"), addr)]);
            let r = env.ctx.heap.alloc_local_ref(87);
            let got = nif!(
                env,
                cbif_prim_socket_nif_sendmsg_5,
                [s, to_blocked, RawWord::small(0), r, iov]
            )
            .unwrap();
            assert_eq!(elems(env, got), [atom(env, "error"), atom(env, "eacces")]);
            assert_eq!(res.snapshot_counters().write_tries, 2);
        });
    }

    /// An external reference's words, placed on the heap.
    fn alloc_external_ref(env: &mut CoreBifEnv<'_, '_, '_>, ids: &[u32]) -> RawWord {
        let words =
            dreamvm_core_word::erly_bridge::external_ref_words(dreamvm_core_word::NodeSlot(1), ids)
                .unwrap();
        let words = words.as_words();
        let top = env.ctx.heap.young_top;
        env.ctx.heap.young[top..top + words.len()].copy_from_slice(words);
        env.ctx.heap.young_top = top + words.len();
        RawWord::direct(TAG_BOXED, SPACE_YOUNG, top)
    }

    #[test]
    fn a_sendmsg_checks_its_flags_and_queues_an_external_reference_behind_a_writer() {
        with_socket_env(|env, reg| {
            let (s, _peer) = adopt_unix_pair(env, reg, libc::SOCK_STREAM);
            let res = reg
                .get_socket(extract_socket_handle(env.ctx, env.meta.atoms, s).unwrap())
                .unwrap();
            let limit = host_iov_max();
            let one = alloc_binary_raw(&mut env.ctx.heap, b"x");
            let iov = iov_with_an_empty_binary(env, limit, &[one]);
            let (first, second) = (env.meta.self_pid, RawWord::small(2));
            let r1 = env.ctx.heap.alloc_local_ref(88);
            let got = nif!(env, cbif_prim_socket_nif_sendv_3, [s, iov, r1]).unwrap();
            assert_eq!(elems(env, got)[0], atom(env, "iov"));

            // The first writer holds the turn; a rival's flags are still
            // checked before it is queued.
            env.meta.self_pid = second;
            let msg = alloc_map_from_raw_pairs(env.ctx, &[]);
            let rest = alloc_list_words(env.ctx, &[one]);
            let r2 = env.ctx.heap.alloc_local_ref(89);
            assert_eq!(
                nif!(
                    env,
                    cbif_prim_socket_nif_sendmsg_5,
                    [s, msg, atom(env, "no_flags"), r2, rest]
                ),
                Err(BifErr::BadArg)
            );
            assert!(
                !res.control()
                    .requests
                    .is_waiting(CoreRequestKind::Writer, second),
                "a call that fails to decode is not queued"
            );

            // An external reference queues like a local one, and its queue key
            // depends only on the reference's own fields, not later heap words.
            let external = alloc_external_ref(env, &[1, 2, 3]);
            let key_before = requests::queue_key(&env.ctx.heap, external).unwrap();
            let _after = alloc_binary_raw(&mut env.ctx.heap, b"later-heap-allocation");
            let key_after = requests::queue_key(&env.ctx.heap, external).unwrap();
            assert_eq!(key_before, key_after);
            assert_eq!(
                nif!(
                    env,
                    cbif_prim_socket_nif_sendmsg_5,
                    [s, msg, RawWord::small(0), external, rest]
                ),
                Ok(atom(env, "select"))
            );
            assert!(
                res.control()
                    .requests
                    .is_waiting(CoreRequestKind::Writer, second)
            );
            env.meta.self_pid = first;
        });
    }

    /// A stream socket pair, the first end adopted as an open socket and the
    /// second end ready to be read with a bound on every wait.
    fn adopt_unix_pair(
        env: &mut CoreBifEnv<'_, '_, '_>,
        reg: &Arc<CoreSocketRegistry>,
        socktype: i32,
    ) -> (RawWord, std::os::unix::net::UnixStream) {
        use std::os::unix::net::UnixStream;
        let (a, b) = UnixStream::pair().unwrap();
        b.set_read_timeout(Some(std::time::Duration::from_secs(10)))
            .unwrap();
        let s = adopt(env, reg, Socket::from(a), libc::AF_UNIX, socktype, 0);
        (s, b)
    }

    /// An `iov` of `ones` one-byte binaries with an empty one after the
    /// first `ones - 1`, so the last `ones` terms count one more than the
    /// bytes they carry, then `rest`.
    fn iov_with_an_empty_binary(
        env: &mut CoreBifEnv<'_, '_, '_>,
        window: usize,
        rest: &[RawWord],
    ) -> RawWord {
        let one = alloc_binary_raw(&mut env.ctx.heap, b"x");
        let empty = alloc_binary_raw(&mut env.ctx.heap, b"");
        let mut items = vec![one; window - 1];
        items.push(empty);
        items.extend_from_slice(rest);
        alloc_list_words(env.ctx, &items)
    }

    #[test]
    fn a_vectored_send_hands_the_kernel_one_window_and_keeps_the_tail() {
        with_socket_env(|env, reg| {
            let (s, mut peer) = adopt_unix_pair(env, reg, libc::SOCK_STREAM);
            let limit = host_iov_max();
            let one = alloc_binary_raw(&mut env.ctx.heap, b"x");
            // The window holds `limit` terms, empty binaries counted, so one
            // byte fewer goes out than the window has binaries. What follows
            // it, a term that is no binary, is only judged on its own turn.
            let junk = RawWord::small(7);
            let iov = iov_with_an_empty_binary(env, limit, &[one, junk]);
            let r = env.ctx.heap.alloc_local_ref(74);
            let got = nif!(env, cbif_prim_socket_nif_sendv_3, [s, iov, r]).unwrap();
            assert_eq!(
                elems(env, got),
                [atom(env, "iov"), RawWord::small(limit as i64 - 1)]
            );
            let mut sent = vec![0u8; limit - 1];
            std::io::Read::read_exact(&mut peer, &mut sent).unwrap();

            // The caller re-sends the rest, which is validated on its turn.
            let rest = alloc_list_words(env.ctx, &[one, junk]);
            let got = nif!(env, cbif_prim_socket_nif_sendv_3, [s, rest, r]).unwrap();
            assert_eq!(elems(env, got), [atom(env, "invalid"), atom(env, "iov")]);

            let rest = alloc_list_words(env.ctx, &[one]);
            assert_eq!(
                nif!(env, cbif_prim_socket_nif_sendv_3, [s, rest, r]),
                Ok(RawWord::atom(ATOM_OK))
            );
        });
    }

    #[test]
    fn a_datagram_vector_past_the_window_is_refused_whole() {
        with_socket_env(|env, reg| {
            let (s, peer) = adopt_unix_pair(env, reg, libc::SOCK_DGRAM);
            let limit = host_iov_max();
            let one = alloc_binary_raw(&mut env.ctx.heap, b"x");
            let iov = iov_with_an_empty_binary(env, limit, &[one]);
            let r = env.ctx.heap.alloc_local_ref(75);
            let invalid = [atom(env, "invalid"), atom(env, "iov")];
            let got = nif!(env, cbif_prim_socket_nif_sendv_3, [s, iov, r]).unwrap();
            assert_eq!(elems(env, got), invalid);
            let msg = alloc_map_from_raw_pairs(env.ctx, &[]);
            let zero = RawWord::small(0);
            let got = nif!(env, cbif_prim_socket_nif_sendmsg_5, [s, msg, zero, r, iov]).unwrap();
            assert_eq!(elems(env, got), invalid);
            peer.set_nonblocking(true).unwrap();
            assert!(std::io::Read::read(&mut &peer, &mut [0u8; 1]).is_err());

            // Empty binaries after the window leave nothing to send, which
            // `sendmsg` sees and `sendv` does not.
            let empty = alloc_binary_raw(&mut env.ctx.heap, b"");
            let iov = iov_with_an_empty_binary(env, limit, &[empty]);
            let got = nif!(env, cbif_prim_socket_nif_sendv_3, [s, iov, r]).unwrap();
            assert_eq!(elems(env, got), invalid);
            assert_eq!(
                nif!(env, cbif_prim_socket_nif_sendmsg_5, [s, msg, zero, r, iov]),
                Ok(RawWord::atom(ATOM_OK))
            );
        });
    }

    #[test]
    fn a_competing_writer_waits_through_an_iov_continuation() {
        with_socket_env(|env, reg| {
            let (s, mut peer) = adopt_unix_pair(env, reg, libc::SOCK_STREAM);
            let res = reg
                .get_socket(extract_socket_handle(env.ctx, env.meta.atoms, s).unwrap())
                .unwrap();
            let limit = host_iov_max();
            let one = alloc_binary_raw(&mut env.ctx.heap, b"x");
            let iov = iov_with_an_empty_binary(env, limit, &[one]);
            let (first, second) = (env.meta.self_pid, RawWord::small(2));
            let (r1, r2) = (
                env.ctx.heap.alloc_local_ref(76),
                env.ctx.heap.alloc_local_ref(77),
            );
            let got = nif!(env, cbif_prim_socket_nif_sendv_3, [s, iov, r1]).unwrap();
            assert_eq!(elems(env, got)[0], atom(env, "iov"));

            // Another writer queues behind the one whose vector goes on.
            env.meta.self_pid = second;
            let rival = alloc_list_words(env.ctx, &[one]);
            assert_eq!(
                nif!(env, cbif_prim_socket_nif_sendv_3, [s, rival, r2]),
                Ok(atom(env, "select"))
            );
            env.meta.self_pid = first;
            let held_by_first = |res: &Arc<CoreSocketResource>| {
                res.control()
                    .requests
                    .held_by_other(CoreRequestKind::Writer, second)
            };
            assert!(held_by_first(&res), "the turn stays with the first writer");

            let rest = alloc_list_words(env.ctx, &[one]);
            assert_eq!(
                nif!(env, cbif_prim_socket_nif_sendv_3, [s, rest, r1]),
                Ok(RawWord::atom(ATOM_OK))
            );
            assert!(!held_by_first(&res), "the turn passed on when it was done");
            let mut sent = vec![0u8; limit];
            std::io::Read::read_exact(&mut peer, &mut sent).unwrap();
        });
    }

    #[test]
    fn a_send_reference_that_is_no_reference_is_a_bad_argument() {
        with_socket_env(|env, reg| {
            let (s, _peer) = adopt_unix_pair(env, reg, libc::SOCK_STREAM);
            let one = alloc_binary_raw(&mut env.ctx.heap, b"x");
            let iov = alloc_list_words(env.ctx, &[one]);
            let (zero, not_a_ref) = (RawWord::small(0), atom(env, "undefined"));
            let msg = alloc_map_from_raw_pairs(env.ctx, &[]);
            assert_eq!(
                nif!(env, cbif_prim_socket_nif_sendv_3, [s, iov, not_a_ref]),
                Err(BifErr::BadArg)
            );
            assert_eq!(
                nif!(
                    env,
                    cbif_prim_socket_nif_sendmsg_5,
                    [s, msg, zero, not_a_ref, iov]
                ),
                Err(BifErr::BadArg)
            );
            assert_eq!(
                nif!(env, cbif_prim_socket_nif_send_4, [s, iov, zero, not_a_ref]),
                Err(BifErr::BadArg)
            );
        });
    }

    #[test]
    fn sendmsg_takes_a_vector_of_binaries_and_nothing_else() {
        with_socket_env(|env, reg| {
            let (s, _peer) = adopt_unix_pair(env, reg, libc::SOCK_STREAM);
            let (zero, nil) = (RawWord::small(0), RawWord::NIL);
            let one = alloc_binary_raw(&mut env.ctx.heap, b"x");
            let iodata_not_iov = alloc_list_words(env.ctx, &[RawWord::small(65)]);
            let improper = env.ctx.heap.alloc_cons(one, RawWord::small(1));
            let ctrl = atom(env, "ctrl");
            let plain = alloc_map_from_raw_pairs(env.ctx, &[]);
            let controlled = alloc_map_from_raw_pairs(env.ctx, &[(ctrl, nil)]);
            for (n, msg) in [(78, plain), (79, controlled)] {
                for bad in [iodata_not_iov, improper, one] {
                    let r = env.ctx.heap.alloc_local_ref(n);
                    let got =
                        nif!(env, cbif_prim_socket_nif_sendmsg_5, [s, msg, zero, r, bad]).unwrap();
                    assert_eq!(elems(env, got), [atom(env, "invalid"), atom(env, "iov")]);
                }
            }
        });
    }

    #[test]
    fn a_stream_sendmsg_goes_on_in_windows_like_sendv() {
        with_socket_env(|env, reg| {
            let (s, mut peer) = adopt_unix_pair(env, reg, libc::SOCK_STREAM);
            let limit = host_iov_max();
            let (zero, nil) = (RawWord::small(0), RawWord::NIL);
            let one = alloc_binary_raw(&mut env.ctx.heap, b"x");
            let ctrl = atom(env, "ctrl");
            let plain = alloc_map_from_raw_pairs(env.ctx, &[]);
            let controlled = alloc_map_from_raw_pairs(env.ctx, &[(ctrl, nil)]);
            for (n, msg) in [(80, plain), (81, controlled)] {
                let iov = iov_with_an_empty_binary(env, limit, &[one]);
                let r = env.ctx.heap.alloc_local_ref(n);
                let got =
                    nif!(env, cbif_prim_socket_nif_sendmsg_5, [s, msg, zero, r, iov]).unwrap();
                assert_eq!(
                    elems(env, got),
                    [atom(env, "iov"), RawWord::small(limit as i64 - 1)]
                );
                let rest = alloc_list_words(env.ctx, &[one]);
                assert_eq!(
                    nif!(env, cbif_prim_socket_nif_sendmsg_5, [s, msg, zero, r, rest]),
                    Ok(RawWord::atom(ATOM_OK))
                );
                let mut sent = vec![0u8; limit];
                std::io::Read::read_exact(&mut peer, &mut sent).unwrap();
            }
        });
    }

    #[test]
    fn an_ioctl_request_is_any_unsigned_long() {
        with_socket_env(|env, reg| {
            let s = adopt_tcp(env, reg);
            // `GET_ULONG` takes the whole `unsigned long` range, so a number
            // this host does not serve is `enotsup`, not a bad argument.
            #[allow(clippy::useless_conversion)] // `c_ulong` is `u32` on 32-bit hosts
            let (largest, highest_bit) = (
                u64::from(libc::c_ulong::MAX),
                u64::from((libc::c_ulong::MAX >> 1) + 1),
            );
            for number in [largest, highest_bit] {
                let request = alloc_u64_word(&mut env.ctx.heap, number);
                let got = nif!(env, cbif_prim_socket_nif_ioctl_2, [s, request]).unwrap();
                assert_eq!(elems(env, got), [atom(env, "error"), atom(env, "enotsup")]);
            }
            let negative = RawWord::small(-1);
            let word = atom(env, "nread");
            for bad in [negative, word] {
                assert_eq!(
                    nif!(env, cbif_prim_socket_nif_ioctl_2, [s, bad]),
                    Err(BifErr::BadArg)
                );
            }
        });
    }
}
