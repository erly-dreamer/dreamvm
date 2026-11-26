#![forbid(unsafe_code)]

//! Next-Gen `dreamvm-core-bif` host for OTP `prim_socket`, `prim_net`, `inet`, `gen_tcp`,
//! and `gen_udp` (`#![forbid(unsafe_code)]`).
//!
//! Re-hosts the modern and classic socket/network BIF surfaces directly onto
//! `BifCtx<'call>`, `CoreBifEnv`, `BifRet<'call>`, and `SharedColdResourceTable` with:
//! - Synchronous nonblocking `socket2` fast paths writing `{ok, ...}` / `ok` / `{error, Posix}`
//!   and `<= 64 B` `HeapBin` / `> 64 B` zero-copy `RefcBin` straight into `BifCtx<'call>`,
//! - `WouldBlock` cold trap seam stashing `CoreTrapIoDescriptor` (fd, handle, interest,
//!   timeout_ms, op) and returning `BifRet::cold_outcome()` (`0x77D` in `%rax`),
//! - Two-word `HDR_COLD_HANDLE` socket handles with lock-free drop-outside-mutex cleanup and
//!   explicit per-instance [`CoreSocketCounters`] (never global `OriginAlloc::live_bytes()`),
//! - Explicit `TAG_OVERFLOW`, `HDR_BIG_INT`, and `MAX_*` `SystemLimit` guards before `Vec` allocs.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::ffi::CString;
use std::io;
use std::net::{Ipv4Addr, Ipv6Addr, Shutdown, SocketAddr, SocketAddrV4, SocketAddrV6};
use std::os::fd::{AsFd, AsRawFd};
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, RwLock, Weak};

use dreamvm_core_bif::yielding::{ExcClass, raise_cold_raw};
use dreamvm_core_bif::{
    BifCtx, BifErr, BifRet, BifVal, CoreBifEntry, CoreBifEnv, CoreBifRegistration,
    RegionOwnerBifExt,
};
use dreamvm_core_heap::bigint::{from_i64, from_u64, to_i64_in_heap};
use dreamvm_core_heap::binary::{alloc_binary_raw, read_binary};
use dreamvm_core_heap::cold_resources::{
    ColdHandleId, ColdRef, SharedColdResourceTable, alloc_cold_handle_in_heap,
    alloc_untracked_cold_handle_in_heap, read_cold_handle_in_heap,
};
use dreamvm_core_heap::flatmap::alloc_flatmap_pairs_raw;
use dreamvm_core_heap::region::{HeapMut, RegionOwner, TurnRead};
use dreamvm_core_heap::term_cmp::collect_map_pairs;
use dreamvm_core_word::{
    ATOM_DOWN, ATOM_FALSE, ATOM_OK, ATOM_TRUE, AtomTable, HDR_BIG_INT, HDR_FLATMAP, HDR_HAMT_NODE,
    HDR_LOCAL_REF, HDR_SUBTAG_MASK, HDR_TUPLE, NIL_RAW, RawWord, SMALL_MAX, SMALL_MIN, SPACE_YOUNG,
    TAG_BOXED, TAG_MASK, TAG_OVERFLOW, TAG_SMALL, TAG_TUPLE,
};
use socket2::{Domain, Protocol, SockAddr, Socket, Type};

use crate::net::net_nif::{
    AddrInfoOwned, SelectedIfNamesHost, SelectedIfaddr, SelectedIfaddrsHost, SockAddrOwned,
    eai_reason, errno_name, getaddrinfo_blocking, host_if_index2name, host_if_name2index,
    hostname_bytes, inet_drv_getservbyname, inet_drv_getservbyport, selected_getifaddrs_host,
    selected_hatype_name, selected_if_names_host, selected_pkttype_name,
};
use crate::net::raw_sockopt::{raw_getsockopt_into, raw_setsockopt, write_linger_ordinal};
use crate::net::socket_nif::capability::{
    host_protocols, host_supports_sctp_for_core, selected_nif_option_number, supported_protocols,
};
use crate::net::socket_nif::errno::{MSG_FLAG_TABLE, io_reason};
use crate::net::socket_nif::option_tables::{
    IP_MTU_DISCOVER_MODES, IP_TOS_DSCP_CODES, IP_TOS_LEGACY_CODES, IP_TOS_PRECEDENCE_CODES,
    IPV6_MTU_DISCOVER_MODES, OPTION_LEVELS, OptAccess, OptShape, STRUCTURED_OPTIONS,
    UNIMPLEMENTED_SCTP_OPTIONS, find_plain_option, find_plain_option_by_numbers, ip_tos_code,
    ip_tos_name, supported_option_names,
};

mod ancillary;
mod ioctl;
mod requests;

use requests::{CoreRequestCancel, CoreRequestKind, CoreRequestQueues, queued_request};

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

/// Readiness interest requested by a [`CoreTrapIoDescriptor`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoreIoInterest {
    /// Wait for socket readability (`EPOLLIN`).
    Read,
    /// Wait for socket writability (`EPOLLOUT`).
    Write,
    /// Wait for either readiness direction.
    ReadWrite,
}

/// Socket operation that hit `WouldBlock` and parked via `0x67D`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoreIoOp {
    /// `prim_socket:nif_accept/2` / `gen_tcp:accept`
    Accept,
    /// `prim_socket:nif_connect/3`
    Connect,
    /// `prim_socket:nif_recv/4` / `gen_tcp:recv`
    Recv,
    /// `prim_socket:nif_recvfrom/4` / `gen_udp:recv`
    RecvFrom,
    /// `prim_socket:nif_send/4` / `gen_tcp:send`
    Send,
    /// `prim_socket:nif_sendto/5` / `gen_udp:send`
    SendTo,
}

/// Compact non-boxing `TrapIo` descriptor stashed in TLS when nonblocking socket I/O
/// returns `WouldBlock` and the entrypoint returns `BifRet::cold_outcome()` (`0x77D`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CoreTrapIoDescriptor {
    /// Operation that parked.
    pub op: CoreIoOp,
    /// Raw OS file descriptor to register in the scheduler reactor.
    pub raw_fd: i32,
    /// `(slot_idx, generation)` of the [`CoreSocketResource`] in [`CoreSocketRegistry`].
    pub handle: (u32, u32),
    /// Reactor readiness interest (`Read` / `Write`).
    pub interest: CoreIoInterest,
    /// Optional timeout in milliseconds (`None` = infinity).
    pub timeout_ms: Option<u64>,
    /// Requested byte length (for `Recv`/`Send`).
    pub requested_len: usize,
    /// Optional caller-supplied select ref word payload.
    pub select_ref: Option<u64>,
}

thread_local! {
    static PENDING_TRAP_IO: RefCell<Option<CoreTrapIoDescriptor>> = const { RefCell::new(None) };
    static THREAD_SOCKET_REGISTRY: RefCell<Option<Arc<CoreSocketRegistry>>> = const { RefCell::new(None) };
}

static GLOBAL_SOCKET_REGISTRY: LazyLock<Arc<CoreSocketRegistry>> =
    LazyLock::new(|| Arc::new(CoreSocketRegistry::new()));

fn stash_pending_trap_io(desc: CoreTrapIoDescriptor) {
    PENDING_TRAP_IO.with(|cell| {
        *cell.borrow_mut() = Some(desc);
    });
}

/// Takes any pending [`CoreTrapIoDescriptor`] stashed by the last `0x77D` (`BifRet::cold_outcome()`) return.
#[must_use]
pub fn take_pending_trap_io() -> Option<CoreTrapIoDescriptor> {
    PENDING_TRAP_IO.with(|cell| cell.borrow_mut().take())
}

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

/// Returns the active [`CoreSocketRegistry`] for the current thread or fallback default.
#[must_use]
pub fn current_core_socket_registry() -> Arc<CoreSocketRegistry> {
    if let Some(tls) = THREAD_SOCKET_REGISTRY.with(|cell| cell.borrow().clone()) {
        return tls;
    }
    Arc::clone(&GLOBAL_SOCKET_REGISTRY)
}

/// Explicit per-socket I/O counters (Guardrail #11: never use `OriginAlloc::live_bytes()`).
#[derive(Debug, Default)]
pub struct CoreSocketCounters {
    /// Total bytes received.
    pub read_bytes: AtomicU64,
    /// Total recv/recvfrom completions yielding data.
    pub read_packets: AtomicU64,
    /// Total bytes transmitted.
    pub write_bytes: AtomicU64,
    /// Total send/sendto completions.
    pub write_packets: AtomicU64,
    /// Read attempts (`read_tries`).
    pub read_tries: AtomicU64,
    /// Write attempts (`write_tries`).
    pub write_tries: AtomicU64,
    /// Accept completions (`accs`).
    pub accept_count: AtomicU64,
    /// Per-socket buffered scratch byte estimate (never VM allocator global stats).
    pub buffered_bytes: AtomicU64,
}

/// Snapshot of [`CoreSocketCounters`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CoreSocketCountersSnapshot {
    /// Bytes received.
    pub read_bytes: u64,
    /// Packets/chunks received.
    pub read_packets: u64,
    /// Bytes sent.
    pub write_bytes: u64,
    /// Packets/chunks sent.
    pub write_packets: u64,
    /// Read attempts.
    pub read_tries: u64,
    /// Write attempts.
    pub write_tries: u64,
    /// Accepted connections.
    pub accept_count: u64,
    /// Per-socket buffered bytes.
    pub buffered_bytes: u64,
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
        /// Exit/close reason atom name (`"normal"`, `"noproc"`, `"closed"`).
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
        let handle_w = match table.custody(sock_id) {
            Some(cold) => alloc_cold_handle_in_heap(&mut ctx.heap, &cold),
            None => alloc_untracked_cold_handle_in_heap(&mut ctx.heap, sock_id),
        };
        let sock_tup = alloc_tuple2_raw(ctx, dollar_socket, handle_w);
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
                ctx.tuple(&elems).raw()
            }
            CoreSocketNotification::Registry { add, .. } => {
                let action_atom = RawWord::atom(atoms.intern(if add { "add" } else { "del" }));
                let elems = [
                    ctx.brand_raw(dollar_socket),
                    ctx.brand_raw(action_atom),
                    ctx.brand_raw(sock_tup),
                ];
                ctx.tuple(&elems).raw()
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

#[derive(Default)]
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

/// The sockets with a pending select, the only ones the reactor polls, as
/// OTP's `check_io` knows only selected descriptors. The reactor therefore
/// never holds an idle socket, so its lifetime does not depend on the
/// reactor's timing.
#[derive(Clone, Default)]
struct ArmedSockets(Arc<Mutex<HashSet<ColdHandleId>>>);

impl ArmedSockets {
    fn ids(&self) -> Vec<ColdHandleId> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .copied()
            .collect()
    }

    fn remove(&self, id: ColdHandleId) {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&id);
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

/// Live-socket index shared between [`CoreSocketRegistry`] and [`CoreSocketResource`] so
/// unclosed sockets swept by GC also remove their `(slot_idx, generation)` entry.
type LiveSocketMap = Arc<Mutex<HashMap<(u32, u32), (ColdHandleId, RawWord)>>>;

/// Safe nonblocking `socket2::Socket` wrapper stored in [`SharedColdResourceTable`].
pub struct CoreSocketResource {
    inner: Mutex<Option<Socket>>,
    /// Persistent duplicated descriptor polled by the reactor thread (`0` per-wakeup `dup`/`close`).
    #[cfg(unix)]
    poll_fd: Mutex<Option<Arc<std::os::fd::OwnedFd>>>,
    /// Active reactor interest mask (`INTEREST_READ | INTEREST_WRITE`); avoids `selects` mutex on poll.
    interest_bits: std::sync::atomic::AtomicU8,
    /// This socket's handle, set once the registry allocates it.
    id: std::sync::OnceLock<ColdHandleId>,
    live_ids: LiveSocketMap,
    armed: ArmedSockets,
    domain: i32,
    socktype: i32,
    protocol: i32,
    raw_fd: i32,
    owner_pid: AtomicU64,
    open_count: Arc<AtomicU64>,
    closed: AtomicBool,
    /// OTP `readState` / `writeState` bits (`prim_socket_int.h` `ESOCK_STATE_*`).
    read_state: AtomicU16,
    write_state: AtomicU16,
    selects: Mutex<Vec<CorePendingSelect>>,
    /// The current and waiting readers, writers, and acceptors.
    requests: Mutex<CoreRequestQueues>,
    monitors: Mutex<Vec<(RawWord, u64)>>,
    otp_opts: Mutex<CoreSocketOtpOpts>,
    /// Set for `socket:open(FD, Opts)`: OTP's `origFD` and `closeOnClose`.
    from_fd: std::sync::OnceLock<CoreSocketFromFd>,
    /// The selected source of an ongoing `sendfile`, kept across selects.
    sendfile_source: Mutex<Option<dreamvm_resources::SendfileSource>>,
    /// Per-socket counters.
    pub counters: CoreSocketCounters,
}

impl CoreSocketResource {
    #[allow(clippy::too_many_arguments)]
    fn new(
        sock: Socket,
        domain: i32,
        socktype: i32,
        protocol: i32,
        owner_pid: RawWord,
        open_count: Arc<AtomicU64>,
        live_ids: LiveSocketMap,
        armed: ArmedSockets,
    ) -> Self {
        let raw_fd = sock.as_raw_fd();
        let _ = sock.set_nonblocking(true);
        #[cfg(unix)]
        let poll_fd = sock
            .try_clone()
            .ok()
            .map(|s| Arc::new(std::os::fd::OwnedFd::from(s)));
        Self {
            inner: Mutex::new(Some(sock)),
            #[cfg(unix)]
            poll_fd: Mutex::new(poll_fd),
            interest_bits: std::sync::atomic::AtomicU8::new(0),
            id: std::sync::OnceLock::new(),
            live_ids,
            armed,
            domain,
            socktype,
            protocol,
            raw_fd,
            owner_pid: AtomicU64::new(owner_pid.0),
            open_count,
            closed: AtomicBool::new(false),
            read_state: AtomicU16::new(0),
            write_state: AtomicU16::new(0),
            selects: Mutex::new(Vec::new()),
            requests: Mutex::new(CoreRequestQueues::default()),
            monitors: Mutex::new(Vec::new()),
            otp_opts: Mutex::new(CoreSocketOtpOpts {
                debug: false,
                iow: false,
                rcvbuf: CoreSocketRcvBuf::Single(8192),
                rcvctrlbuf: 1024,
                sndctrlbuf: 1024,
                use_registry: true,
                select_read: false,
                meta: None,
            }),
            from_fd: std::sync::OnceLock::new(),
            sendfile_source: Mutex::new(None),
            counters: CoreSocketCounters::default(),
        }
    }

    /// Returns the OS file descriptor assigned when opened.
    #[must_use]
    pub fn raw_fd(&self) -> i32 {
        self.raw_fd
    }

    /// Returns the current controlling/owning process PID.
    #[must_use]
    pub fn owner_pid(&self) -> RawWord {
        RawWord(self.owner_pid.load(Ordering::Acquire))
    }

    /// Returns whether this socket has been closed.
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    /// Returns a consistent snapshot of this socket's counters.
    #[must_use]
    pub fn snapshot_counters(&self) -> CoreSocketCountersSnapshot {
        CoreSocketCountersSnapshot {
            read_bytes: self.counters.read_bytes.load(Ordering::Relaxed),
            read_packets: self.counters.read_packets.load(Ordering::Relaxed),
            write_bytes: self.counters.write_bytes.load(Ordering::Relaxed),
            write_packets: self.counters.write_packets.load(Ordering::Relaxed),
            read_tries: self.counters.read_tries.load(Ordering::Relaxed),
            write_tries: self.counters.write_tries.load(Ordering::Relaxed),
            accept_count: self.counters.accept_count.load(Ordering::Relaxed),
            buffered_bytes: self.counters.buffered_bytes.load(Ordering::Relaxed),
        }
    }

    fn decrement_open_once(&self) {
        if !self.closed.swap(true, Ordering::AcqRel) {
            let _ = self
                .open_count
                .try_update(Ordering::Relaxed, Ordering::Relaxed, |v| {
                    Some(v.saturating_sub(1))
                });
        }
    }

    fn set_read_state(&self, bits: u16) {
        self.read_state.fetch_or(bits, Ordering::AcqRel);
    }

    fn set_write_state(&self, bits: u16) {
        self.write_state.fetch_or(bits, Ordering::AcqRel);
    }

    fn clear_write_state(&self, bits: u16) {
        self.write_state.fetch_and(!bits, Ordering::AcqRel);
    }

    fn requests(&self) -> std::sync::MutexGuard<'_, CoreRequestQueues> {
        self.requests
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Applies `change` to the request queues and arms the select it
    /// activates before releasing them, so no cancel or close can see a turn
    /// passed without its select. Returns whether a select was armed.
    fn update_requests<R>(
        &self,
        change: impl FnOnce(&mut CoreRequestQueues) -> requests::CoreRequestChange<R>,
    ) -> (R, bool) {
        let mut requests = self.requests();
        let (result, activated) = change(&mut requests);
        let armed = activated.is_some_and(|next| self.push_select(next));
        (result, armed)
    }

    /// Marks the active request armed and pushes its select waiter under the
    /// canonical `requests -> selects -> armed` lock order. Returns `false` if
    /// the socket closed concurrently so callers do not arm a dead descriptor.
    fn register_select(&self, waiter: CorePendingSelect) -> bool {
        let mut requests = self.requests();
        if self.is_closed() {
            return false;
        }
        requests.mark_armed(waiter.select_ref);
        self.push_select(waiter)
    }

    fn push_select(&self, waiter: CorePendingSelect) -> bool {
        let mut guard = self
            .selects
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.is_closed() {
            return false;
        }
        // OTP keeps SELECTED in the descriptor state once a select was issued.
        match waiter.interest {
            CoreIoInterest::Read => self.set_read_state(ESOCK_STATE_SELECTED),
            CoreIoInterest::Write => self.set_write_state(ESOCK_STATE_SELECTED),
            CoreIoInterest::ReadWrite => {
                self.set_read_state(ESOCK_STATE_SELECTED);
                self.set_write_state(ESOCK_STATE_SELECTED);
            }
        }
        guard.retain(|w| w.select_ref != waiter.select_ref);
        guard.push(waiter);
        self.sync_armed(&guard);
        true
    }

    /// Records whether this socket has a pending select, for the reactor.
    /// Called with the `selects` lock held, after each change to `selects`.
    fn sync_armed(&self, selects: &[CorePendingSelect]) {
        let mut bits = 0u8;
        for w in selects {
            match w.interest {
                CoreIoInterest::Read => bits |= INTEREST_READ,
                CoreIoInterest::Write => bits |= INTEREST_WRITE,
                CoreIoInterest::ReadWrite => bits |= INTEREST_READ | INTEREST_WRITE,
            }
        }
        self.interest_bits.store(bits, Ordering::Release);
        let Some(&id) = self.id.get() else {
            return;
        };
        let mut armed = self
            .armed
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if selects.is_empty() {
            armed.remove(&id);
        } else {
            armed.insert(id);
        }
    }

    fn close_and_take_waiters(&self) -> (bool, Vec<CorePendingSelect>, Vec<(RawWord, u64)>) {
        // Mark closed before taking `requests` and `selects` so any concurrent
        // `register_select` / `push_select` either lands before our drain (and
        // gets aborted below) or observes `is_closed()` and refuses to arm.
        self.decrement_open_once();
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
        let mut pending_selects = {
            let mut req_guard = self.requests();
            let mut taken_selects = {
                let mut s_guard = self
                    .selects
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let taken = core::mem::take(&mut *s_guard);
                self.sync_armed(&s_guard);
                taken
            };
            // Requestors whose select already fired, or that wait their turn, are
            // aborted too.
            for requestor in req_guard.take_waiting() {
                if !taken_selects
                    .iter()
                    .any(|s| s.select_ref == requestor.select_ref)
                {
                    taken_selects.push(requestor);
                }
            }
            taken_selects
        };
        let _ = &mut pending_selects;
        let pending_monitors = {
            let mut m_guard = self
                .monitors
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            core::mem::take(&mut *m_guard)
        };
        let taken_sendfile = self
            .sendfile_source
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        let was_open = taken.is_some();
        #[cfg(unix)]
        drop(taken_poll_fd);
        drop(taken_sendfile);
        drop(taken);
        (was_open, pending_selects, pending_monitors)
    }

    /// Closes and drops the underlying `socket2::Socket` strictly outside the mutex guard (Guardrail #11).
    pub fn close_socket(&self) -> bool {
        let (was_open, _selects, _monitors) = self.close_and_take_waiters();
        was_open
    }
}

impl Drop for CoreSocketResource {
    fn drop(&mut self) {
        self.interest_bits.store(0, Ordering::Release);
        if let Some(&id) = self.id.get() {
            self.live_ids
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(&(id.slot_idx, id.generation));
            self.armed.remove(id);
        }
        self.decrement_open_once();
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
    }
}

/// Metadata for a socket opened on an existing descriptor `fd`.
/// DREAM always owns its own `fcntl(F_DUPFD_CLOEXEC, 0)` duplicate so closing
/// the socket handle never closes the caller's original descriptor; `duplicated`
/// records the caller's `dup` option for `socket:info/1`'s `ctype` field.
#[derive(Debug, Clone, Copy)]
struct CoreSocketFromFd {
    fd: i32,
    duplicated: bool,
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
}

impl ClosedCoreSocketInfo {
    fn of(res: &CoreSocketResource, use_registry: bool) -> Self {
        let closed = ESOCK_STATE_CLOSING | ESOCK_STATE_CLOSED;
        Self {
            domain: res.domain,
            socktype: res.socktype,
            protocol: res.protocol,
            use_registry,
            counters: res.snapshot_counters(),
            states: (
                res.read_state.load(Ordering::Acquire) | closed,
                res.write_state.load(Ordering::Acquire) | closed,
            ),
            from_fd: res.from_fd.get().copied(),
        }
    }
}

/// Two-state ColdRef-custodied socket entry inside [`SharedColdResourceTable`]:
/// `Open(Arc<CoreSocketResource>)` transitions in-place to `Closed(ClosedCoreSocketInfo)` on
/// `socket:close/1` or owner exit (immediately closing the OS FD and freeing `CoreSocketResource`),
/// while retaining `ClosedCoreSocketInfo` only until GC sweeps the last BEAM `$socket` handle.
enum CoreSocketSlotState {
    Open(Arc<CoreSocketResource>),
    Closed(ClosedCoreSocketInfo),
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

/// Next-Gen socket handle registry backed by [`SharedColdResourceTable`].
pub struct CoreSocketRegistry {
    table: SharedColdResourceTable,
    open_count: Arc<AtomicU64>,
    closed_count: Arc<AtomicU64>,
    total_opened: AtomicU64,
    default_use_registry: AtomicBool,
    live_ids: LiveSocketMap,
    armed: ArmedSockets,
    sink: RwLock<Option<CoreSocketSignalSink>>,
    liveness: RwLock<Option<CoreProcessLiveness>>,
    file_descriptors: RwLock<Option<CoreSendfileSourceLookup>>,
    net_policy: RwLock<CoreNetPolicy>,
    reactor_started: AtomicBool,
    reactor_stop: Arc<AtomicBool>,
    /// Dekker-ordered wakeup coalescing flag: avoids global pipe-write mutex storms under burst fanout.
    #[cfg(unix)]
    reactor_wake_pending: Arc<AtomicBool>,
    #[cfg(unix)]
    reactor_wake_tx: Mutex<Option<std::os::fd::OwnedFd>>,
}

impl CoreSocketRegistry {
    /// Creates an empty [`CoreSocketRegistry`].
    #[must_use]
    pub fn new() -> Self {
        Self {
            table: SharedColdResourceTable::new(),
            open_count: Arc::new(AtomicU64::new(0)),
            closed_count: Arc::new(AtomicU64::new(0)),
            total_opened: AtomicU64::new(0),
            default_use_registry: AtomicBool::new(true),
            live_ids: Arc::new(Mutex::new(HashMap::new())),
            armed: ArmedSockets::default(),
            sink: RwLock::new(None),
            liveness: RwLock::new(None),
            file_descriptors: RwLock::new(None),
            net_policy: RwLock::new(CoreNetPolicy::HostUnrestricted),
            reactor_started: AtomicBool::new(false),
            reactor_stop: Arc::new(AtomicBool::new(false)),
            #[cfg(unix)]
            reactor_wake_pending: Arc::new(AtomicBool::new(false)),
            #[cfg(unix)]
            reactor_wake_tx: Mutex::new(None),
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
        match &*self
            .net_policy
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
        {
            CoreNetPolicy::HostUnrestricted => true,
            CoreNetPolicy::DenyAll { audit } => {
                if let Some(cb) = audit {
                    cb("open", "socket");
                }
                false
            }
            CoreNetPolicy::EgressAllowlist { audit, .. } => {
                if !domain_is_ip || is_raw_or_fd {
                    if let Some(cb) = audit {
                        cb("open", if is_raw_or_fd { "raw_or_fd" } else { "non_ip" });
                    }
                    return false;
                }
                true
            }
        }
    }

    /// Checks whether binding an OS socket to `addr` is permitted.
    pub fn check_net_bind(&self, addr: Option<SocketAddr>) -> bool {
        match &*self
            .net_policy
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
        {
            CoreNetPolicy::HostUnrestricted => true,
            CoreNetPolicy::DenyAll { audit } => {
                if let Some(cb) = audit {
                    let desc = addr.map_or_else(|| "local".to_owned(), |a| a.to_string());
                    cb("bind", &desc);
                }
                false
            }
            CoreNetPolicy::EgressAllowlist {
                allow_loopback_bind,
                audit,
                ..
            } => {
                let ok =
                    *allow_loopback_bind && addr.is_some_and(|sa| is_strict_loopback_ip(sa.ip()));
                if !ok && let Some(cb) = audit {
                    let desc = addr.map_or_else(|| "local".to_owned(), |a| a.to_string());
                    cb("bind", &desc);
                }
                ok
            }
        }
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
        let (ok, audit_cb) = {
            let guard = self
                .net_policy
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            match &*guard {
                CoreNetPolicy::HostUnrestricted => (true, None),
                CoreNetPolicy::DenyAll { audit } => (false, audit.clone()),
                CoreNetPolicy::EgressAllowlist {
                    allow_loopback_bind,
                    audit,
                    ..
                } => {
                    let ok = *allow_loopback_bind
                        && bound_addr.is_some_and(|sa| is_strict_loopback_ip(sa.ip()));
                    (ok, if ok { None } else { audit.clone() })
                }
            }
        };
        if let Some(cb) = audit_cb {
            let desc = bound_addr.map_or_else(|| "unbound".to_owned(), |a| a.to_string());
            cb("listen", &desc);
        }
        ok
    }

    /// Checks whether connecting or sending a datagram to `addr` is permitted BEFORE the OS syscall.
    pub fn check_net_egress(&self, op: &str, addr: Option<SocketAddr>) -> bool {
        match &*self
            .net_policy
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
        {
            CoreNetPolicy::HostUnrestricted => true,
            CoreNetPolicy::DenyAll { audit } => {
                if let Some(cb) = audit {
                    let desc = addr.map_or_else(|| "local".to_owned(), |a| a.to_string());
                    cb(op, &desc);
                }
                false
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
                    if let Some(cb) = audit {
                        cb(op, "non_ip");
                    }
                    return false;
                };
                if !allow_ports.is_empty() && !allow_ports.contains(&sa.port()) {
                    if let Some(cb) = audit {
                        cb(op, &sa.to_string());
                    }
                    return false;
                }
                let ip = sa.ip();
                let blocked_range = is_default_blocked_egress_ip(ip);
                let matched = cidrs
                    .iter()
                    .any(|cidr| cidr.contains(ip) && (!blocked_range || cidr.prefix_len() > 0));
                if !matched {
                    if let Some(cb) = audit {
                        cb(op, &sa.to_string());
                    }
                    return false;
                }
                if *max_connects != u64::MAX {
                    let prev = connect_count.fetch_add(1, Ordering::AcqRel);
                    if prev >= *max_connects {
                        connect_count.fetch_sub(1, Ordering::AcqRel);
                        if let Some(cb) = audit {
                            cb(op, &sa.to_string());
                        }
                        return false;
                    }
                }
                true
            }
        }
    }

    /// Ensures the event-driven nonblocking socket `SelectRef` readiness reactor thread is running.
    ///
    /// The reactor blocks inside `poll(2)` at 0% CPU when idle and wakes only on socket fd
    /// readiness or explicit select registration / cancellation / registry drop.
    pub fn ensure_reactor(self: &Arc<Self>) {
        #[cfg(unix)]
        {
            if self.reactor_started.load(Ordering::Acquire) {
                return;
            }
            let mut guard = self
                .reactor_wake_tx
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if self.reactor_started.load(Ordering::Acquire) {
                return;
            }
            let Ok((rx_fd, tx_fd)) = rustix::pipe::pipe_with(
                rustix::pipe::PipeFlags::CLOEXEC | rustix::pipe::PipeFlags::NONBLOCK,
            ) else {
                return;
            };
            *guard = Some(tx_fd);
            self.reactor_started.store(true, Ordering::Release);
            drop(guard);

            let weak_reg = Arc::downgrade(self);
            let stop = Arc::clone(&self.reactor_stop);
            let wake_pending = Arc::clone(&self.reactor_wake_pending);
            let _ = std::thread::Builder::new()
                .name("dreamvm-core-sock-poll".to_owned())
                .spawn(move || run_core_socket_reactor(weak_reg, rx_fd, stop, wake_pending));
        }
    }

    fn wake_reactor(&self) {
        #[cfg(unix)]
        {
            if !self.reactor_started.load(Ordering::Acquire) {
                return;
            }
            if self.reactor_wake_pending.swap(true, Ordering::SeqCst) {
                return;
            }
            let guard = self
                .reactor_wake_tx
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(ref tx) = *guard {
                let _ = rustix::io::write(tx, &[1u8]);
            }
        }
    }

    /// Installs or clears the lock-free [`CoreSocketSignalSink`] callback.
    pub fn set_notification_sink(
        &self,
        sink: Option<CoreSocketSignalSink>,
    ) -> Option<CoreSocketSignalSink> {
        let mut guard = self
            .sink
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
        self.liveness
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .is_none_or(|alive| alive(pid))
    }

    fn emit_notifications(&self, notes: &[CoreSocketNotification]) {
        if notes.is_empty() {
            return;
        }
        let sink_opt = self
            .sink
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if let Some(sink) = sink_opt {
            for &note in notes {
                if match note {
                    CoreSocketNotification::Select { target_pid, .. }
                    | CoreSocketNotification::Abort { target_pid, .. }
                    | CoreSocketNotification::Down { target_pid, .. } => target_pid != RawWord::NIL,
                    CoreSocketNotification::Registry { .. } => true,
                } {
                    sink(note);
                }
            }
        }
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

    fn insert_socket(
        &self,
        sock: Socket,
        domain: i32,
        socktype: i32,
        protocol: i32,
        owner_pid: RawWord,
    ) -> ColdRef {
        self.open_count.fetch_add(1, Ordering::Relaxed);
        self.total_opened.fetch_add(1, Ordering::Relaxed);
        let res = Arc::new(CoreSocketResource::new(
            sock,
            domain,
            socktype,
            protocol,
            owner_pid,
            Arc::clone(&self.open_count),
            Arc::clone(&self.live_ids),
            self.armed.clone(),
        ));
        let slot = CoreSocketSlot {
            state: RwLock::new(CoreSocketSlotState::Open(Arc::clone(&res))),
            closed_count: Arc::clone(&self.closed_count),
        };
        let cold = self.table.alloc_resource_immediate_drop(slot);
        let id = cold.id();
        let _ = res.id.set(id);
        let mut guard = self
            .live_ids
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.insert((id.slot_idx, id.generation), (id, owner_pid));
        cold
    }

    fn get_socket(&self, id: ColdHandleId) -> Option<Arc<CoreSocketResource>> {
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
        self.table
            .with_resource::<CoreSocketSlot, _>(id.slot_idx, id.generation, |slot| {
                let guard = slot
                    .state
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                match &*guard {
                    CoreSocketSlotState::Open(_) => None,
                    CoreSocketSlotState::Closed(info) => Some(*info),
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
                        match core::mem::replace(&mut *guard, CoreSocketSlotState::Closed(info)) {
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

    fn update_owner(&self, id: ColdHandleId, new_owner: RawWord) {
        if let Some(arc) = self.get_socket(id) {
            arc.owner_pid.store(new_owner.0, Ordering::Release);
            let mut guard = self
                .live_ids
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some((_, slot)) = guard.get_mut(&(id.slot_idx, id.generation)) {
                *slot = new_owner;
            }
        }
    }

    fn retire_socket_with_reason(&self, id: ColdHandleId, down_reason: &'static str) -> bool {
        {
            let mut guard = self
                .live_ids
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.remove(&(id.slot_idx, id.generation));
        }
        let mut notes = Vec::new();
        let mut retired = false;
        if let Some(arc) = self.get_socket(id) {
            let use_reg = arc
                .otp_opts
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .use_registry;
            let (was_open, selects, monitors) = arc.close_and_take_waiters();
            let info = ClosedCoreSocketInfo::of(&arc, use_reg);
            drop(arc);
            retired = self.transition_slot_to_closed(id, info) || was_open;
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
            for (obs_pid, mon_ref) in monitors {
                notes.push(CoreSocketNotification::Down {
                    target_pid: obs_pid,
                    mon_ref,
                    sock: id,
                    reason: down_reason,
                });
            }
        }
        self.wake_reactor();
        self.emit_notifications(&notes);
        retired
    }

    fn retire_socket(&self, id: ColdHandleId) -> bool {
        self.retire_socket_with_reason(id, "closed")
    }

    /// Registers a socket monitor (`erlang:monitor(socket, Sock)`), emitting immediate `'DOWN'`
    /// with `noproc` outside all locks if `id` is already closed/retired.
    pub fn monitor_socket(&self, id: ColdHandleId, observer_pid: RawWord, mon_ref: u64) -> bool {
        if let Some(arc) = self.get_socket(id) {
            let registered = {
                let mut m_guard = arc
                    .monitors
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if arc.is_closed() {
                    false
                } else {
                    m_guard.push((observer_pid, mon_ref));
                    true
                }
            };
            if registered {
                return true;
            }
        }
        self.emit_notifications(&[CoreSocketNotification::Down {
            target_pid: observer_pid,
            mon_ref,
            sock: id,
            reason: "noproc",
        }]);
        false
    }

    /// Removes a socket monitor registration matching `mon_ref`.
    pub fn demonitor_socket(&self, id: ColdHandleId, mon_ref: u64) -> bool {
        let Some(arc) = self.get_socket(id) else {
            return false;
        };
        let mut m_guard = arc
            .monitors
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let before = m_guard.len();
        m_guard.retain(|&(_, r)| r != mon_ref);
        m_guard.len() != before
    }

    /// Fires `{'$socket', {'$socket', Sock}, select, SelectRef}` notifications for pending
    /// select waiters matching `interest` strictly outside all locks.
    pub fn notify_select_ready(&self, id: ColdHandleId, interest: CoreIoInterest) -> usize {
        let Some(arc) = self.get_socket(id) else {
            return 0;
        };
        let ready = {
            let mut s_guard = arc
                .selects
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut matched = Vec::new();
            let mut kept = Vec::new();
            for w in s_guard.drain(..) {
                let matches = matches!(
                    (interest, w.interest),
                    (CoreIoInterest::ReadWrite, _)
                        | (_, CoreIoInterest::ReadWrite)
                        | (CoreIoInterest::Read, CoreIoInterest::Read)
                        | (CoreIoInterest::Write, CoreIoInterest::Write)
                );
                if matches {
                    matched.push(w);
                } else {
                    kept.push(w);
                }
            }
            *s_guard = kept;
            arc.sync_armed(&s_guard);
            matched
        };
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

    /// Cancels a pending select registration by `select_ref`. Returns `true` if cancelled before
    /// readiness fired, or `false` if already sent / not pending.
    pub fn cancel_select(&self, id: ColdHandleId, select_ref: u64) -> bool {
        self.cancel_scoped(id, select_ref, None)
    }

    /// [`Self::cancel_select`] limited to one caller's request in one queue.
    fn cancel_scoped(
        &self,
        id: ColdHandleId,
        select_ref: u64,
        scope: Option<(CoreRequestKind, RawWord)>,
    ) -> bool {
        let Some(arc) = self.get_socket(id) else {
            return false;
        };
        // Acquire `requests` before `selects` (canonical `requests -> selects -> armed` order)
        // so no concurrent `register_select` can interleave between removing `select_ref` and
        // cancelling or promoting the next queued requestor.
        let (outcome, changed) = {
            let mut req_guard = arc.requests();
            let (outcome, activated) = req_guard.cancel(scope, select_ref);
            let mut s_guard = arc
                .selects
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let before = s_guard.len();
            s_guard.retain(|w| w.select_ref != select_ref);
            let changed = s_guard.len() != before;
            if let Some(next) = activated
                && !arc.is_closed()
            {
                match next.interest {
                    CoreIoInterest::Read => arc.set_read_state(ESOCK_STATE_SELECTED),
                    CoreIoInterest::Write => arc.set_write_state(ESOCK_STATE_SELECTED),
                    CoreIoInterest::ReadWrite => {
                        arc.set_read_state(ESOCK_STATE_SELECTED);
                        arc.set_write_state(ESOCK_STATE_SELECTED);
                    }
                }
                s_guard.retain(|w| w.select_ref != next.select_ref);
                s_guard.push(next);
            }
            arc.sync_armed(&s_guard);
            (outcome, changed)
        };
        let cancelled = match outcome {
            CoreRequestCancel::NotFound | CoreRequestCancel::Current => changed,
            CoreRequestCancel::Unqueued => true,
        };
        self.wake_reactor();
        cancelled
    }

    /// Closes all sockets owned by `dead_pid` and scrubs dead select/monitor registrations,
    /// releasing internal locks before closing OS fds or emitting notifications (`Guardrail #11`).
    pub fn on_process_exit(&self, dead_pid: RawWord) -> usize {
        if dead_pid == RawWord::NIL {
            return 0;
        }
        let (owned_ids, other_ids) = {
            let mut guard = self
                .live_ids
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut owned = Vec::new();
            let mut other = Vec::new();
            for &(id, owner) in guard.values() {
                if owner == dead_pid {
                    owned.push(id);
                } else {
                    other.push(id);
                }
            }
            for id in &owned {
                guard.remove(&(id.slot_idx, id.generation));
            }
            (owned, other)
        };

        for id in other_ids {
            if let Some(arc) = self.get_socket(id) {
                {
                    let mut requests = arc.requests();
                    let activated = requests.drop_pid(dead_pid);
                    let mut s_guard = arc
                        .selects
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    s_guard.retain(|w| w.caller_pid != dead_pid);
                    if !arc.is_closed() {
                        for next in activated {
                            match next.interest {
                                CoreIoInterest::Read => arc.set_read_state(ESOCK_STATE_SELECTED),
                                CoreIoInterest::Write => arc.set_write_state(ESOCK_STATE_SELECTED),
                                CoreIoInterest::ReadWrite => {
                                    arc.set_read_state(ESOCK_STATE_SELECTED);
                                    arc.set_write_state(ESOCK_STATE_SELECTED);
                                }
                            }
                            s_guard.retain(|w| w.select_ref != next.select_ref);
                            s_guard.push(next);
                        }
                    }
                    arc.sync_armed(&s_guard);
                }
                {
                    let mut m_guard = arc
                        .monitors
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    m_guard.retain(|&(obs, _)| obs != dead_pid);
                }
            }
        }

        let mut notes = Vec::new();
        let mut closed_count = 0usize;
        for id in owned_ids {
            if let Some(arc) = self.get_socket(id) {
                let use_reg = arc
                    .otp_opts
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .use_registry;
                let (was_open, selects, monitors) = arc.close_and_take_waiters();
                let info = ClosedCoreSocketInfo::of(&arc, use_reg);
                drop(arc);
                // Later calls on any live handle answer `{error, closed}`, and GC sweeps
                // `ClosedCoreSocketInfo` when the last `ColdRef` drops.
                if self.transition_slot_to_closed(id, info) || was_open {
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
        self.wake_reactor();
        self.emit_notifications(&notes);
        closed_count
    }
}

impl Drop for CoreSocketRegistry {
    fn drop(&mut self) {
        self.reactor_stop.store(true, Ordering::Release);
        self.wake_reactor();
        #[cfg(unix)]
        {
            if let Ok(mut guard) = self.reactor_wake_tx.lock() {
                *guard = None;
            }
        }
    }
}

#[cfg(unix)]
fn run_core_socket_reactor(
    weak_reg: Weak<CoreSocketRegistry>,
    rx_fd: std::os::fd::OwnedFd,
    stop: Arc<AtomicBool>,
    wake_pending: Arc<AtomicBool>,
) {
    use rustix::event::{PollFd, PollFlags, poll};

    let mut drain_buf = [0u8; 64];
    let mut watched: Vec<(ColdHandleId, Arc<std::os::fd::OwnedFd>, PollFlags)> = Vec::new();
    let mut ready_events: Vec<(ColdHandleId, PollFlags)> = Vec::new();
    loop {
        if stop.load(Ordering::Acquire) {
            break;
        }
        while matches!(rustix::io::read(&rx_fd, &mut drain_buf), Ok(n) if n > 0) {}
        // Dekker ordering: clear `wake_pending` with `SeqCst` AFTER draining `rx_fd` and
        // BEFORE snapshotting `reg.armed.ids()`, paired with `swap(true, SeqCst)` in
        // `wake_reactor` AFTER `armed.insert(id)`, so no newly-armed socket can be missed.
        wake_pending.store(false, Ordering::SeqCst);
        if stop.load(Ordering::Acquire) {
            break;
        }

        watched.clear();
        {
            let Some(reg) = weak_reg.upgrade() else {
                break;
            };
            for id in reg.armed.ids() {
                let Some(arc) = reg.get_socket(id) else {
                    reg.armed.remove(id);
                    continue;
                };
                let bits = arc.interest_bits.load(Ordering::Acquire);
                if bits == 0 || arc.is_closed() {
                    continue;
                }
                let mut flags = PollFlags::empty();
                if (bits & INTEREST_READ) != 0 {
                    flags |= PollFlags::IN;
                }
                if (bits & INTEREST_WRITE) != 0 {
                    flags |= PollFlags::OUT;
                }
                let poll_fd = arc
                    .poll_fd
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .clone();
                if let Some(fd) = poll_fd {
                    watched.push((id, fd, flags));
                }
            }
        }

        ready_events.clear();
        {
            let mut poll_fds = Vec::with_capacity(1 + watched.len());
            poll_fds.push(PollFd::new(&rx_fd, PollFlags::IN));
            for (_, fd, flags) in &watched {
                poll_fds.push(PollFd::new(fd.as_ref(), *flags));
            }
            let _ = poll(&mut poll_fds, None);
            for (idx, (id, _, _)) in watched.iter().enumerate() {
                if let Some(pfd) = poll_fds.get(idx + 1) {
                    let rev = pfd.revents();
                    if !rev.is_empty() {
                        ready_events.push((*id, rev));
                    }
                }
            }
        }
        watched.clear();

        if ready_events.is_empty() || stop.load(Ordering::Acquire) {
            continue;
        }
        let Some(reg) = weak_reg.upgrade() else {
            break;
        };
        for &(id, rev) in &ready_events {
            let err_or_hup = rev.intersects(PollFlags::ERR | PollFlags::HUP | PollFlags::NVAL);
            let rd = err_or_hup || rev.contains(PollFlags::IN);
            let wr = err_or_hup || rev.contains(PollFlags::OUT);
            let interest = match (rd, wr) {
                (true, true) => Some(CoreIoInterest::ReadWrite),
                (true, false) => Some(CoreIoInterest::Read),
                (false, true) => Some(CoreIoInterest::Write),
                (false, false) => None,
            };
            if let Some(i) = interest {
                let _ = reg.notify_select_ready(id, i);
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
    let w = val.raw();
    if let Some(n) = read_int_i64(&env.ctx.heap, w).and_then(|v| i32::try_from(v).ok()) {
        return Ok(n);
    }
    let wu = unwrap_object_word(&env.ctx.heap, w);
    let is_integer = w.as_small().is_some()
        || ((wu.0 & TAG_MASK) == TAG_BOXED
            && env
                .ctx
                .heap
                .object_tail(wu, TAG_BOXED)
                .and_then(|tail| tail.first())
                .is_some_and(|hdr| (hdr.0 & HDR_SUBTAG_MASK) == HDR_BIG_INT));
    if !is_integer {
        return Err(BifRet::err(BifErr::BadArg));
    }
    let range = alloc_tuple2_raw(env.ctx, RawWord::atom(env.atoms.intern("integer_range")), w);
    let invalid = alloc_tuple2_raw(env.ctx, RawWord::atom(env.atoms.intern("invalid")), range);
    Err(BifRet::ok(env.ctx.brand_raw(invalid)))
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

#[inline(always)]
fn bin_view_slice<'a>(view: &'a dreamvm_core_heap::binary::BinView<'a>) -> &'a [u8] {
    match view {
        dreamvm_core_heap::binary::BinView::Borrowed(s) => s,
        dreamvm_core_heap::binary::BinView::Inline { buf, len } => {
            buf.get(..usize::from(*len)).unwrap_or(buf)
        }
        dreamvm_core_heap::binary::BinView::Owned(v) => v.as_slice(),
    }
}

fn read_bin_bytes(heap: &HeapMut<'_>, w: RawWord) -> Option<Vec<u8>> {
    let read = turn_read_for(heap);
    let view = read_binary(&read, read.brand(w))?;
    let bytes = bin_view_slice(&view);
    if bytes.len() > MAX_INET_IO_BYTES {
        return None;
    }
    Some(bytes.to_vec())
}

fn read_iodata(ctx: &BifCtx<'_>, root: RawWord, max_bytes: usize) -> Result<Vec<u8>, BifErr> {
    let read = turn_read_for(&ctx.heap);
    if root.0 == NIL_RAW {
        return Ok(Vec::new());
    }
    if let Some(view) = read_binary(&read, read.brand(root)) {
        let s = bin_view_slice(&view);
        if s.len() > max_bytes {
            return Err(BifErr::SystemLimit);
        }
        return Ok(s.to_vec());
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
            stack.push((tl.raw(), depth + 1, true));
            stack.push((hd.raw(), depth + 1, false));
            continue;
        }
        if let Some(view) = read_binary(&read, read.brand(w)) {
            let s = bin_view_slice(&view);
            if out.len().saturating_add(s.len()) > max_bytes {
                return Err(BifErr::SystemLimit);
            }
            out.extend_from_slice(s);
            continue;
        }
        return Err(BifErr::BadArg);
    }
    Ok(out)
}

fn read_string_bytes(ctx: &BifCtx<'_>, w: RawWord, max_bytes: usize) -> Result<Vec<u8>, BifErr> {
    if let Some(b) = read_bin_bytes(&ctx.heap, w) {
        if b.len() > max_bytes {
            return Err(BifErr::SystemLimit);
        }
        return Ok(b);
    }
    read_iodata(ctx, w, max_bytes)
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
    ctx.tuple2(ab, bb).raw()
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
    ctx.tuple(&arr).raw()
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

fn decode_sockaddr(ctx: &BifCtx<'_>, atoms: &AtomTable, w: RawWord) -> Result<SockAddr, BifErr> {
    let read = turn_read_for(&ctx.heap);
    let pairs = collect_map_pairs(&read, w);
    if !pairs.is_empty() {
        let k_family = RawWord::atom(atoms.intern("family"));
        let k_addr = RawWord::atom(atoms.intern("addr"));
        let k_port = RawWord::atom(atoms.intern("port"));
        let k_flow = RawWord::atom(atoms.intern("flowinfo"));
        let k_scope = RawWord::atom(atoms.intern("scope_id"));
        let k_path = RawWord::atom(atoms.intern("path"));

        let mut family_w = None;
        let mut addr_w = None;
        let mut port: u16 = 0;
        let mut flowinfo: u32 = 0;
        let mut scope_id: u32 = 0;
        let mut path_w = None;

        for (k, v) in pairs {
            if k.0 == k_family.0 {
                family_w = Some(v);
            } else if k.0 == k_addr.0 {
                addr_w = Some(v);
            } else if k.0 == k_port.0 {
                let p = read_int_i64(&ctx.heap, v)
                    .and_then(|n| u16::try_from(n).ok())
                    .ok_or(BifErr::BadArg)?;
                port = p;
            } else if k.0 == k_flow.0 {
                flowinfo = read_int_i64(&ctx.heap, v)
                    .and_then(|n| u32::try_from(n).ok())
                    .ok_or(BifErr::BadArg)?;
            } else if k.0 == k_scope.0 {
                scope_id = read_int_i64(&ctx.heap, v)
                    .and_then(|n| u32::try_from(n).ok())
                    .ok_or(BifErr::BadArg)?;
            } else if k.0 == k_path.0 {
                path_w = Some(v);
            }
        }

        let family_w = family_w.ok_or(BifErr::BadArg)?;
        // `esock_decode_sockaddr_native`: an integer family, or `unspec`,
        // takes `addr` as the iodata after the family field.
        let native = |family: i32| {
            let bytes = read_iodata(ctx, addr_w.ok_or(BifErr::BadArg)?, 256)?;
            crate::net::raw_sockopt::native_sockaddr(family, &bytes).ok_or(BifErr::BadArg)
        };
        if let Some(family) = read_int_i64(&ctx.heap, family_w) {
            return native(i32::try_from(family).map_err(|_| BifErr::BadArg)?);
        }
        let fam = atom_name_owned(atoms, family_w).ok_or(BifErr::BadArg)?;
        match fam.as_str() {
            "unspec" => return native(libc::AF_UNSPEC),
            "inet" => {
                let ip = match addr_w {
                    None => Ipv4Addr::UNSPECIFIED,
                    Some(aw) if atom_eq(atoms, aw, "any") => Ipv4Addr::UNSPECIFIED,
                    Some(aw) if atom_eq(atoms, aw, "loopback") => Ipv4Addr::LOCALHOST,
                    Some(aw) if atom_eq(atoms, aw, "broadcast") => Ipv4Addr::BROADCAST,
                    Some(aw) => decode_ipv4_tuple(&ctx.heap, aw)?,
                };
                return Ok(SockAddr::from(SocketAddrV4::new(ip, port)));
            }
            "inet6" => {
                let ip = match addr_w {
                    None => Ipv6Addr::UNSPECIFIED,
                    Some(aw) if atom_eq(atoms, aw, "any") => Ipv6Addr::UNSPECIFIED,
                    Some(aw) if atom_eq(atoms, aw, "loopback") => Ipv6Addr::LOCALHOST,
                    Some(aw) => decode_ipv6_tuple(&ctx.heap, aw)?,
                };
                return Ok(SockAddr::from(SocketAddrV6::new(
                    ip, port, flowinfo, scope_id,
                )));
            }
            "local" | "unix" => {
                let pw = path_w.or(addr_w).ok_or(BifErr::BadArg)?;
                let bytes = read_string_bytes(ctx, pw, 256)?;
                if let Some(sa) = crate::net::raw_sockopt::sendto_local_address(&bytes) {
                    return Ok(sa);
                }
                return Err(BifErr::BadArg);
            }
            _ => return Err(BifErr::BadArg),
        }
    }
    Err(BifErr::BadArg)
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
    if let Some(SocketAddr::V6(v6)) = sa.as_socket() {
        let segs = v6.ip().segments();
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
        let ip_t = ctx.tuple(&seg_words).raw();
        let flow = alloc_u64_word(&mut ctx.heap, u64::from(v6.flowinfo()));
        let scope = alloc_u64_word(&mut ctx.heap, u64::from(v6.scope_id()));
        let pairs = [
            (RawWord::atom(atoms.intern("addr")), ip_t),
            (
                RawWord::atom(atoms.intern("family")),
                RawWord::atom(atoms.intern("inet6")),
            ),
            (RawWord::atom(atoms.intern("flowinfo")), flow),
            (
                RawWord::atom(atoms.intern("port")),
                RawWord::small(i64::from(v6.port())),
            ),
            (RawWord::atom(atoms.intern("scope_id")), scope),
        ];
        return alloc_map_from_raw_pairs(ctx, &pairs);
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

fn encode_sockaddr_owned(ctx: &mut BifCtx<'_>, atoms: &AtomTable, sa: &SockAddrOwned) -> RawWord {
    match sa {
        SockAddrOwned::V4 { port, octets } => {
            let [a, b, c, d] = *octets;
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
                    RawWord::small(i64::from(*port)),
                ),
            ];
            alloc_map_from_raw_pairs(ctx, &pairs)
        }
        SockAddrOwned::V6 {
            port,
            segs,
            flowinfo,
            scope_id,
        } => {
            let [s0, s1, s2, s3, s4, s5, s6, s7] = *segs;
            let seg_words = [
                ctx.brand_raw(RawWord::small(i64::from(s0))),
                ctx.brand_raw(RawWord::small(i64::from(s1))),
                ctx.brand_raw(RawWord::small(i64::from(s2))),
                ctx.brand_raw(RawWord::small(i64::from(s3))),
                ctx.brand_raw(RawWord::small(i64::from(s4))),
                ctx.brand_raw(RawWord::small(i64::from(s5))),
                ctx.brand_raw(RawWord::small(i64::from(s6))),
                ctx.brand_raw(RawWord::small(i64::from(s7))),
            ];
            let ip_t = ctx.tuple(&seg_words).raw();
            let flow = alloc_u64_word(&mut ctx.heap, u64::from(*flowinfo));
            let scope = alloc_u64_word(&mut ctx.heap, u64::from(*scope_id));
            let pairs = [
                (RawWord::atom(atoms.intern("addr")), ip_t),
                (
                    RawWord::atom(atoms.intern("family")),
                    RawWord::atom(atoms.intern("inet6")),
                ),
                (RawWord::atom(atoms.intern("flowinfo")), flow),
                (
                    RawWord::atom(atoms.intern("port")),
                    RawWord::small(i64::from(*port)),
                ),
                (RawWord::atom(atoms.intern("scope_id")), scope),
            ];
            alloc_map_from_raw_pairs(ctx, &pairs)
        }
        SockAddrOwned::Other => RawWord::atom(atoms.intern("undefined")),
    }
}

// ---------------------------------------------------------------------------
// prim_socket lifecycle & data plane BIFs
// ---------------------------------------------------------------------------

/// `prim_socket:on_load/0` & `prim_socket:on_load/1` & `prim_net:on_load/0,1`
pub fn cbif_prim_on_load<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    if args.len() > 1 {
        return BifRet::err(BifErr::BadArity);
    }
    BifRet::ok(env.ctx.brand_raw(RawWord::atom(ATOM_OK)))
}

/// `prim_socket:nif_command/1` & `prim_net:nif_command/1`
pub fn cbif_prim_socket_nif_command_1<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [cmd] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let read = turn_read_for(&env.ctx.heap);
    let pairs = collect_map_pairs(&read, cmd.raw());
    let k_cmd = RawWord::atom(env.atoms.intern("command"));
    let k_data = RawWord::atom(env.atoms.intern("data"));
    let mut is_use_reg = false;
    let mut data_bool = None;
    for (k, v) in pairs {
        if k.0 == k_cmd.0 && atom_eq(env.atoms, v, "use_registry") {
            is_use_reg = true;
        } else if k.0 == k_data.0 {
            data_bool = read_bool(v);
        }
    }
    if is_use_reg && let Some(b) = data_bool {
        socket_registry_from_env(env)
            .default_use_registry
            .store(b, Ordering::Release);
    }
    BifRet::ok(env.ctx.brand_raw(RawWord::atom(ATOM_OK)))
}

fn parse_domain(atoms: &AtomTable, w: RawWord) -> Option<(Domain, i32)> {
    let name = atom_name_owned(atoms, w)?;
    match name.as_str() {
        "inet" => Some((Domain::IPV4, libc::AF_INET)),
        "inet6" => Some((Domain::IPV6, libc::AF_INET6)),
        "local" | "unix" => Some((Domain::UNIX, libc::AF_UNIX)),
        _ => None,
    }
}

fn parse_type(atoms: &AtomTable, w: RawWord) -> Option<(Type, i32)> {
    let name = atom_name_owned(atoms, w)?;
    match name.as_str() {
        "stream" => Some((Type::STREAM, libc::SOCK_STREAM)),
        "dgram" => Some((Type::DGRAM, libc::SOCK_DGRAM)),
        "raw" => Some((Type::RAW, libc::SOCK_RAW)),
        "seqpacket" => Some((Type::SEQPACKET, libc::SOCK_SEQPACKET)),
        _ => None,
    }
}

fn parse_protocol(atoms: &AtomTable, w: RawWord) -> Option<(Option<Protocol>, i32)> {
    let name = atom_name_owned(atoms, w)?;
    match name.as_str() {
        "default" | "ip" => Some((None, 0)),
        "tcp" => Some((Some(Protocol::TCP), libc::IPPROTO_TCP)),
        "udp" => Some((Some(Protocol::UDP), libc::IPPROTO_UDP)),
        "icmp" => Some((Some(Protocol::ICMPV4), libc::IPPROTO_ICMP)),
        "icmpv6" => Some((Some(Protocol::ICMPV6), libc::IPPROTO_ICMPV6)),
        _ => None,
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

/// Returns `true` if the current thread's active socket registry uses `CoreNetPolicy::HostUnrestricted`.
#[must_use]
pub fn is_current_net_unrestricted() -> bool {
    current_core_socket_registry().is_net_unrestricted()
}

/// Checks `current_core_socket_registry().check_net_open(...)` for classic `inet` port drivers.
#[must_use]
pub fn check_current_net_open(domain_is_ip: bool, is_raw_or_fd: bool) -> bool {
    current_core_socket_registry().check_net_open(domain_is_ip, is_raw_or_fd)
}

/// Checks `current_core_socket_registry().check_net_bind(...)` for classic `inet` port drivers.
#[must_use]
pub fn check_current_net_bind(addr: Option<SocketAddr>) -> bool {
    current_core_socket_registry().check_net_bind(addr)
}

/// Checks `current_core_socket_registry().check_net_listen(...)` for classic `inet` port drivers.
#[must_use]
pub fn check_current_net_listen(bound_addr: Option<SocketAddr>) -> bool {
    current_core_socket_registry().check_net_listen(bound_addr)
}

/// Checks `current_core_socket_registry().check_net_egress(...)` for classic `inet` port drivers.
#[must_use]
pub fn check_current_net_egress(op: &str, addr: Option<SocketAddr>) -> bool {
    current_core_socket_registry().check_net_egress(op, addr)
}

/// `prim_socket:nif_open/4` (`(Domain, Type, Protocol, Opts) -> {ok, SRef} | {error, Reason}`)
pub fn cbif_prim_socket_nif_open_4<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [dom_v, typ_v, proto_v, opts_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let Some((domain, dom_raw)) = parse_domain(env.atoms, dom_v.raw()) else {
        return alloc_error_atom(env.ctx, env.atoms, "eafnosupport");
    };
    let Some((socktype, typ_raw)) = parse_type(env.atoms, typ_v.raw()) else {
        return alloc_error_atom(env.ctx, env.atoms, "esocktnosupport");
    };
    let (proto, proto_raw) = if let Some(n) = read_int_i64(&env.ctx.heap, proto_v.raw()) {
        let Ok(p) = i32::try_from(n) else {
            return BifRet::err(BifErr::BadArg);
        };
        ((p != 0).then(|| Protocol::from(p)), p)
    } else if let Some(pair) = parse_protocol(env.atoms, proto_v.raw()) {
        pair
    } else {
        return alloc_error_atom(env.ctx, env.atoms, "eprotonosupport");
    };
    let reg = socket_registry_from_env(env);
    if !reg.check_net_open(
        matches!(dom_raw, libc::AF_INET | libc::AF_INET6),
        typ_raw == libc::SOCK_RAW,
    ) {
        return alloc_error_atom(env.ctx, env.atoms, "eacces");
    }

    match Socket::new(domain, socktype, proto) {
        Ok(sock) => {
            let mut use_reg = reg.default_use_registry.load(Ordering::Acquire);
            let mut debug = false;
            {
                let read = turn_read_for(&env.ctx.heap);
                let k_ur = RawWord::atom(env.atoms.intern("use_registry"));
                let k_dbg = RawWord::atom(env.atoms.intern("debug"));
                for (k, v) in collect_map_pairs(&read, opts_v.raw()) {
                    if k.0 == k_ur.0
                        && let Some(b) = read_bool(v)
                    {
                        use_reg = b;
                    } else if k.0 == k_dbg.0
                        && let Some(b) = read_bool(v)
                    {
                        debug = b;
                    }
                }
            }
            let cold = reg.insert_socket(sock, dom_raw, typ_raw, proto_raw, env.self_pid);
            let id = cold.id();
            if let Some(created) = reg.get_socket(id) {
                let mut otp = created
                    .otp_opts
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                otp.use_registry = use_reg;
                otp.debug = debug;
            }
            if use_reg {
                reg.emit_notifications(&[CoreSocketNotification::Registry {
                    add: true,
                    sock: id,
                    from_pid: env.self_pid,
                }]);
            }
            let h = alloc_socket_handle_word(env.ctx, &cold);
            alloc_ok_tuple(env.ctx, h)
        }
        Err(e) => alloc_io_error(env.ctx, env.atoms, &e),
    }
}

/// `prim_socket:nif_open/2` (`(FD, Opts)`): adopt a caller descriptor via an
/// I/O-safe `fcntl(F_DUPFD_CLOEXEC, 0)` duplicate sharing its open file
/// description. Domain, type, and protocol come from the acquired descriptor,
/// falling back to the options. OTP: `nif_open` / `essio_open_with_fd`.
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
    let opts_w = opts_v.raw();
    if !is_map_word(env, opts_w) {
        return BifRet::err(BifErr::BadArg);
    }
    let reg = socket_registry_from_env(env);
    if !reg.check_net_open(true, true) {
        return alloc_error_atom(env.ctx, env.atoms, "eacces");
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
    let debug = bool_option("debug", false);

    // Acquire a uniquely owned duplicate so metadata queries only touch a valid
    // owned fd and closing this handle never closes the caller's descriptor.
    // Only defer `EBADF` behind `domain`/`type` option validation (matching OTP
    // 29.1.2 `essio_open_with_fd`); surface non-`EBADF` duplication errors
    // (such as `EMFILE` or `ENFILE`) immediately.
    let owned = dup_fd(fd);
    if let Err(ref e) = owned
        && e.raw_os_error() != Some(libc::EBADF)
    {
        return alloc_io_error(env.ctx, env.atoms, e);
    }
    let owned_raw = owned.as_ref().ok().map(std::os::fd::AsRawFd::as_raw_fd);
    let host = |opt| {
        let raw = owned_raw?;
        crate::net::raw_sockopt::raw_getsockopt_int_ordinal(raw, libc::SOL_SOCKET, opt).ok()
    };
    let option_atom =
        |name: &str| map_field(env, opts_w, name).and_then(|w| atom_name_owned(env.atoms, w));
    let domain = host(libc::SO_DOMAIN)
        .filter(|d| matches!(*d, libc::AF_INET | libc::AF_INET6 | libc::AF_UNIX))
        .or_else(|| match option_atom("domain").as_deref() {
            Some("inet") => Some(libc::AF_INET),
            Some("inet6") => Some(libc::AF_INET6),
            Some("local") => Some(libc::AF_UNIX),
            _ => None,
        });
    let Some(domain) = domain else {
        return alloc_invalid_setopt(env.ctx, env.atoms, true, "domain");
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
        return alloc_invalid_setopt(env.ctx, env.atoms, true, "type");
    };
    let protocol = host(libc::SO_PROTOCOL)
        .or_else(|| {
            map_field(env, opts_w, "protocol")
                .and_then(|w| read_int_i64(&env.ctx.heap, w))
                .and_then(|v| i32::try_from(v).ok())
        })
        .unwrap_or(0);
    let owned = match owned {
        Ok(owned) => owned,
        Err(e) => return alloc_io_error(env.ctx, env.atoms, &e),
    };
    let sock = Socket::from(owned);
    if let Err(e) = sock.set_nonblocking(true) {
        return alloc_io_error(env.ctx, env.atoms, &e);
    }
    // OTP's `essio_open_with_fd` restores CONNECTED only; BOUND and LISTENING
    // follow this handle's own bind and listen calls.
    let connected = sock.peer_addr().is_ok();
    let cold = reg.insert_socket(sock, domain, socktype, protocol, env.self_pid);
    let id = cold.id();
    if let Some(created) = reg.get_socket(id) {
        let _ = created.from_fd.set(CoreSocketFromFd {
            fd,
            duplicated: duplicate,
        });
        let mut otp = created
            .otp_opts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        otp.use_registry = use_registry;
        otp.debug = debug;
        drop(otp);
        if connected {
            created.set_write_state(ESOCK_STATE_CONNECTED);
        }
    }
    if use_registry {
        reg.emit_notifications(&[CoreSocketNotification::Registry {
            add: true,
            sock: id,
            from_pid: env.self_pid,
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
    let (_id, res) = match resolve_socket_resource(env.ctx, env.atoms, sock_v.raw()) {
        Ok(p) => p,
        Err(ret) => return ret,
    };
    // OTP answers `{invalid, sockaddr}` for any address it cannot decode.
    let Ok(sa) = decode_sockaddr(env.ctx, env.atoms, addr_v.raw()) else {
        return alloc_invalid_setopt(env.ctx, env.atoms, true, "sockaddr");
    };
    if !socket_registry_from_env(env).check_net_bind(sa.as_socket()) {
        return alloc_error_atom(env.ctx, env.atoms, "eacces");
    }
    let guard = res
        .inner
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(sock) = guard.as_ref() else {
        return alloc_error_atom(env.ctx, env.atoms, "closed");
    };
    match sock.bind(&sa) {
        Ok(()) => {
            res.set_read_state(ESOCK_STATE_BOUND);
            BifRet::ok(env.ctx.brand_raw(RawWord::atom(ATOM_OK)))
        }
        Err(e) => alloc_io_error(env.ctx, env.atoms, &e),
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
    let id = match extract_socket_handle(env.ctx, env.atoms, sock_v.raw()) {
        Ok(id) => id,
        Err(e) => return BifRet::err(e),
    };
    let reg = socket_registry_from_env(env);
    if reg.get_socket(id).is_none() && reg.get_closed_info(id).is_none() {
        return BifRet::err(BifErr::BadArg);
    }
    raise_cold_raw(ExcClass::Error, RawWord::atom(env.atoms.intern("notsup")))
}

/// `prim_socket:nif_listen/2` (`(SRef, Backlog) -> ok | {error, Reason}`)
pub fn cbif_prim_socket_nif_listen_2<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [sock_v, backlog_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let id = match extract_socket_handle(env.ctx, env.atoms, sock_v.raw()) {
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
        return alloc_error_atom(env.ctx, env.atoms, "closed");
    };
    if !reg.is_net_unrestricted() {
        let bound_sa = {
            let guard = res
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(sock) = guard.as_ref() else {
                return alloc_error_atom(env.ctx, env.atoms, "closed");
            };
            sock.local_addr().ok().and_then(|a| a.as_socket())
        };
        if !reg.check_net_listen(bound_sa) {
            return alloc_error_atom(env.ctx, env.atoms, "eacces");
        }
    }
    let guard = res
        .inner
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(sock) = guard.as_ref() else {
        return alloc_error_atom(env.ctx, env.atoms, "closed");
    };
    match sock.listen(backlog) {
        Ok(()) => {
            res.set_read_state(ESOCK_STATE_LISTENING);
            BifRet::ok(env.ctx.brand_raw(RawWord::atom(ATOM_OK)))
        }
        Err(e) => alloc_io_error(env.ctx, env.atoms, &e),
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_socket_would_block<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    res: &CoreSocketResource,
    id: ColdHandleId,
    op: CoreIoOp,
    interest: CoreIoInterest,
    requested_len: usize,
    select_ref: Option<u64>,
) -> BifRet<'call> {
    // OTP 29 `prim_socket` NIFs return bare atom `select` whenever a real `SelectRef`
    // (`HDR_LOCAL_REF`) was supplied, registering a select waiter that delivers
    // `{'$socket', {'$socket', Sock}, select, SelectRef}` on readiness.
    // Direct `nowait` micro-core callers continue receiving `0x77D` (`BifRet::cold_outcome()`),
    // and only that cold path stashes a pending `CoreTrapIoDescriptor`.
    if let Some(ref_id) = select_ref {
        if !res.register_select(CorePendingSelect {
            caller_pid: env.self_pid,
            interest,
            select_ref: ref_id,
        }) {
            return alloc_error_atom(env.ctx, env.atoms, "closed");
        }
        let reg = socket_registry_from_env(env);
        reg.ensure_reactor();
        reg.wake_reactor();
        BifRet::ok(env.ctx.brand_raw(RawWord::atom(env.atoms.intern("select"))))
    } else {
        stash_pending_trap_io(CoreTrapIoDescriptor {
            op,
            raw_fd: res.raw_fd,
            handle: (id.slot_idx, id.generation),
            interest,
            timeout_ms: None,
            requested_len,
            select_ref: None,
        });
        BifRet::cold_outcome()
    }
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
    let select_read = res
        .otp_opts
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .select_read;
    let Some(ref_id) = select_ref.filter(|_| select_read) else {
        return alloc_ok_tuple(env.ctx, value);
    };
    if !res.register_select(CorePendingSelect {
        caller_pid: env.self_pid,
        interest: CoreIoInterest::Read,
        select_ref: ref_id,
    }) {
        return alloc_ok_tuple(env.ctx, value);
    }
    let reg = socket_registry_from_env(env);
    reg.ensure_reactor();
    reg.wake_reactor();
    let tag = RawWord::atom(env.atoms.intern("select_read"));
    let tup = alloc_tuple2_raw(env.ctx, tag, value);
    BifRet::ok(env.ctx.brand_raw(tup))
}

/// `prim_socket:nif_accept/2` (`(ListenSRef, AccRef) -> {ok, ConnSRef} | select | TrapIo(0x77D) | {error, Reason}`)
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
    let (id, res) = match resolve_socket_resource(env.ctx, env.atoms, sock_v.raw()) {
        Ok(p) => p,
        Err(ret) => return ret,
    };
    let select_ref = parse_select_ref_id(&env.ctx.heap, ref_v.raw());
    let accepted = {
        let guard = res
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(sock) = guard.as_ref() else {
            return alloc_error_atom(env.ctx, env.atoms, "closed");
        };
        sock.accept()
    };
    match accepted {
        Ok((conn_sock, _peer_addr)) => {
            res.counters.accept_count.fetch_add(1, Ordering::Relaxed);
            res.read_state
                .fetch_and(!ESOCK_STATE_ACCEPTING, Ordering::AcqRel);
            let (debug, iow, rcvbuf, rcvctrlbuf, sndctrlbuf, use_reg, select_read) = {
                let p = res
                    .otp_opts
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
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
            let child = reg.insert_socket(
                conn_sock,
                res.domain,
                res.socktype,
                res.protocol,
                env.self_pid,
            );
            let child_id = child.id();
            if let Some(child_res) = reg.get_socket(child_id) {
                child_res.set_write_state(ESOCK_STATE_CONNECTED);
                let mut co = child_res
                    .otp_opts
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                co.debug = debug;
                co.iow = iow;
                co.rcvbuf = rcvbuf;
                co.rcvctrlbuf = rcvctrlbuf;
                co.sndctrlbuf = sndctrlbuf;
                co.use_registry = use_reg;
                co.select_read = select_read;
            }
            if use_reg {
                reg.emit_notifications(&[CoreSocketNotification::Registry {
                    add: true,
                    sock: child_id,
                    from_pid: env.self_pid,
                }]);
            }
            let h = alloc_socket_handle_word(env.ctx, &child);
            alloc_ok_tuple(env.ctx, h)
        }
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
            res.set_read_state(ESOCK_STATE_ACCEPTING);
            handle_socket_would_block(
                env,
                &res,
                id,
                CoreIoOp::Accept,
                CoreIoInterest::Read,
                0,
                select_ref,
            )
        }
        Err(e) => alloc_io_error(env.ctx, env.atoms, &e),
    }
}

/// `prim_socket:nif_connect/3` (`(SRef, ConnectRef, SockAddr) -> ok | select | TrapIo(0x67D) | {error, Reason}`)
pub fn cbif_prim_socket_nif_connect_3<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [sock_v, a1_v, a2_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let (id, res) = match resolve_socket_resource(env.ctx, env.atoms, sock_v.raw()) {
        Ok(p) => p,
        Err(ret) => return ret,
    };
    // Canonical OTP 29 `prim_socket:nif_connect(SockRef, ConnectRef, SockAddr)` passes `SockAddr`
    // in `args[2]`; also accept `(SockRef, SockAddr, nowait)` for direct micro-core callers.
    let (ref_raw, addr_raw) = {
        let read = turn_read_for(&env.ctx.heap);
        if !collect_map_pairs(&read, a2_v.raw()).is_empty() {
            (a1_v.raw(), a2_v.raw())
        } else if !collect_map_pairs(&read, a1_v.raw()).is_empty() {
            (a2_v.raw(), a1_v.raw())
        } else {
            (a1_v.raw(), a2_v.raw())
        }
    };
    // OTP answers `{invalid, sockaddr}` for any address it cannot decode.
    let Ok(sa) = decode_sockaddr(env.ctx, env.atoms, addr_raw) else {
        return alloc_invalid_setopt(env.ctx, env.atoms, true, "sockaddr");
    };
    if !socket_registry_from_env(env).check_net_egress("connect", sa.as_socket()) {
        return alloc_error_atom(env.ctx, env.atoms, "eacces");
    }
    let select_ref = parse_select_ref_id(&env.ctx.heap, ref_raw);
    let conn_res = {
        let guard = res
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(sock) = guard.as_ref() else {
            return alloc_error_atom(env.ctx, env.atoms, "closed");
        };
        sock.connect(&sa)
    };
    match conn_res {
        Ok(()) => {
            res.set_write_state(ESOCK_STATE_CONNECTED);
            BifRet::ok(env.ctx.brand_raw(RawWord::atom(ATOM_OK)))
        }
        Err(e)
            if e.kind() == io::ErrorKind::WouldBlock
                || e.raw_os_error() == Some(libc::EINPROGRESS) =>
        {
            res.set_write_state(ESOCK_STATE_CONNECTING);
            handle_socket_would_block(
                env,
                &res,
                id,
                CoreIoOp::Connect,
                CoreIoInterest::Write,
                0,
                select_ref,
            )
        }
        Err(e) => alloc_io_error(env.ctx, env.atoms, &e),
    }
}

/// `prim_socket:nif_connect/1` (`(SRef) -> ok | {error, Reason}` finalize nonblocking connect)
pub fn cbif_prim_socket_nif_connect_1<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [sock_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let (_id, res) = match resolve_socket_resource(env.ctx, env.atoms, sock_v.raw()) {
        Ok(p) => p,
        Err(ret) => return ret,
    };
    let guard = res
        .inner
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(sock) = guard.as_ref() else {
        return alloc_error_atom(env.ctx, env.atoms, "closed");
    };
    res.clear_write_state(ESOCK_STATE_CONNECTING);
    match sock.take_error() {
        Ok(None) => {
            res.set_write_state(ESOCK_STATE_CONNECTED);
            BifRet::ok(env.ctx.brand_raw(RawWord::atom(ATOM_OK)))
        }
        Ok(Some(e)) => alloc_io_error(env.ctx, env.atoms, &e),
        Err(e) => alloc_io_error(env.ctx, env.atoms, &e),
    }
}

fn cbif_socket_send_common<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
    public_wrapper: bool,
) -> BifRet<'call> {
    let (Some(sock_v), Some(ref_v)) = (args.first(), args.get(3)) else {
        return cbif_socket_send_common_now(env, args, public_wrapper);
    };
    queued_request(env, CoreRequestKind::Writer, *sock_v, *ref_v, |env| {
        cbif_socket_send_common_now(env, args, public_wrapper)
    })
}

/// [`cbif_socket_send_common`] once the caller holds the writer turn.
fn cbif_socket_send_common_now<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
    public_wrapper: bool,
) -> BifRet<'call> {
    let [sock_v, data_v, flags_v, ref_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let (id, res) = match resolve_socket_resource(env.ctx, env.atoms, sock_v.raw()) {
        Ok(p) => p,
        Err(ret) => return ret,
    };
    let flags = match decode_msg_flags(env, *flags_v) {
        Ok(flags) => flags,
        Err(ret) => return ret,
    };
    let select_ref = parse_select_ref_id(&env.ctx.heap, ref_v.raw());
    res.counters.write_tries.fetch_add(1, Ordering::Relaxed);
    let (send_res, data_len, partial_rest) = {
        let read = turn_read_for(&env.ctx.heap);
        if let Some(view) = read_binary(&read, read.brand(data_v.raw())) {
            let slice = bin_view_slice(&view);
            if slice.len() > MAX_INET_IO_BYTES {
                return BifRet::err(BifErr::SystemLimit);
            }
            let r = {
                let guard = res
                    .inner
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let Some(sock) = guard.as_ref() else {
                    return alloc_error_atom(env.ctx, env.atoms, "closed");
                };
                sock.send_with_flags(slice, flags)
            };
            let rest = match &r {
                Ok(n) if *n < slice.len() && public_wrapper => {
                    Some(slice.get(*n..).unwrap_or(&[]).to_vec())
                }
                _ => None,
            };
            (r, slice.len(), rest)
        } else if flags == 0
            && let Some(vectored) =
                try_send_vectored_iodata(&read, data_v.raw(), &res, public_wrapper)
        {
            match vectored {
                Ok(v) => v,
                Err(VectoredSendAbort::Closed) => {
                    return alloc_error_atom(env.ctx, env.atoms, "closed");
                }
                Err(VectoredSendAbort::SystemLimit) => {
                    return BifRet::err(BifErr::SystemLimit);
                }
            }
        } else {
            let data = match read_iodata(env.ctx, data_v.raw(), MAX_INET_IO_BYTES) {
                Ok(d) => d,
                Err(e) => return BifRet::err(e),
            };
            let r = {
                let guard = res
                    .inner
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let Some(sock) = guard.as_ref() else {
                    return alloc_error_atom(env.ctx, env.atoms, "closed");
                };
                sock.send_with_flags(&data, flags)
            };
            let rest = match &r {
                Ok(n) if *n < data.len() && public_wrapper => {
                    Some(data.get(*n..).unwrap_or(&[]).to_vec())
                }
                _ => None,
            };
            (r, data.len(), rest)
        }
    };
    match send_res {
        Ok(n) if n >= data_len => {
            res.counters
                .write_bytes
                .fetch_add(n as u64, Ordering::Relaxed);
            res.counters.write_packets.fetch_add(1, Ordering::Relaxed);
            BifRet::ok(env.ctx.brand_raw(RawWord::atom(ATOM_OK)))
        }
        Ok(n) => {
            res.counters
                .write_bytes
                .fetch_add(n as u64, Ordering::Relaxed);
            if let Some(ref_id) = select_ref
                && res.register_select(CorePendingSelect {
                    caller_pid: env.self_pid,
                    interest: CoreIoInterest::Write,
                    select_ref: ref_id,
                })
            {
                let reg = socket_registry_from_env(env);
                reg.ensure_reactor();
                reg.wake_reactor();
                if public_wrapper {
                    let rest = partial_rest.as_deref().unwrap_or(&[]);
                    let rest_bin = alloc_binary_raw(&mut env.ctx.heap, rest);
                    let eflags = if read_int_i64(&env.ctx.heap, flags_v.raw()).is_some() {
                        flags_v.raw()
                    } else {
                        RawWord::small(0)
                    };
                    let sel = RawWord::atom(env.atoms.intern("select"));
                    let elems = [
                        env.ctx.brand_raw(sel),
                        env.ctx.brand_raw(rest_bin),
                        env.ctx.brand_raw(eflags),
                    ];
                    BifRet::ok(env.ctx.tuple(&elems))
                } else {
                    // OTP 29 `prim_socket:nif_send/4` and `nif_sendv/3` arm write select and
                    // return `{select, Written :: integer()}` on partial nonblocking write!
                    let written_w = alloc_u64_word(&mut env.ctx.heap, n as u64);
                    let sel = RawWord::atom(env.atoms.intern("select"));
                    let tup = alloc_tuple2_raw(env.ctx, sel, written_w);
                    BifRet::ok(env.ctx.brand_raw(tup))
                }
            } else if public_wrapper {
                res.counters.write_packets.fetch_add(1, Ordering::Relaxed);
                let rest = partial_rest.as_deref().unwrap_or(&[]);
                let rest_bin = alloc_binary_raw(&mut env.ctx.heap, rest);
                alloc_ok_tuple(env.ctx, rest_bin)
            } else {
                res.counters.write_packets.fetch_add(1, Ordering::Relaxed);
                let written_w = alloc_u64_word(&mut env.ctx.heap, n as u64);
                alloc_ok_tuple(env.ctx, written_w)
            }
        }
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
            let ret = handle_socket_would_block(
                env,
                &res,
                id,
                CoreIoOp::Send,
                CoreIoInterest::Write,
                data_len,
                select_ref,
            );
            if public_wrapper
                && select_ref.is_some()
                && ret
                    .into_result()
                    .is_ok_and(|v| atom_eq(env.atoms, v.raw(), "select"))
            {
                let eflags = if read_int_i64(&env.ctx.heap, flags_v.raw()).is_some() {
                    flags_v.raw()
                } else {
                    RawWord::small(0)
                };
                let sel = RawWord::atom(env.atoms.intern("select"));
                let tup = alloc_tuple2_raw(env.ctx, sel, eflags);
                return BifRet::ok(env.ctx.brand_raw(tup));
            }
            ret
        }
        Err(e) => alloc_io_error(env.ctx, env.atoms, &e),
    }
}

/// `prim_socket:nif_send/4` (`(SRef, Data, Flags, Ref) -> ok | {ok, WrittenInt} | select | TrapIo(0x67D) | {error, Reason}`)
pub fn cbif_prim_socket_nif_send_4<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    cbif_socket_send_common(env, args, false)
}

/// `prim_socket:send/4` (`(SRef, Data, Flags, Ref) -> ok | {ok, RestBin} | {select, EFlags} | {error, Reason}`)
pub fn cbif_prim_socket_send_4<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    cbif_socket_send_common(env, args, true)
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
    queued_request(env, CoreRequestKind::Writer, *sock_v, *ref_v, |env| {
        cbif_prim_socket_nif_sendv_3_now(env, args)
    })
}

fn cbif_prim_socket_nif_sendv_3_now<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [sock_v, iov_v, ref_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let (id, res) = match resolve_socket_resource(env.ctx, env.atoms, sock_v.raw()) {
        Ok(p) => p,
        Err(ret) => return ret,
    };
    let select_ref = parse_select_ref_id(&env.ctx.heap, ref_v.raw());
    res.counters.write_tries.fetch_add(1, Ordering::Relaxed);

    let (send_res, total_len) = {
        let read = turn_read_for(&env.ctx.heap);
        let mut views = Vec::new();
        let mut total_len = 0usize;
        let mut cur = iov_v.raw();
        let mut invalid_iov = false;
        let mut elems = 0usize;
        while let Some((hd, tl)) = env.ctx.as_cons(env.ctx.brand_raw(cur)) {
            elems += 1;
            if elems > MAX_INET_LIST_ELEMS {
                return BifRet::err(BifErr::SystemLimit);
            }
            let Some(view) = read_binary(&read, read.brand(hd.raw())) else {
                invalid_iov = true;
                break;
            };
            let len = bin_view_slice(&view).len();
            if total_len.saturating_add(len) > MAX_INET_IO_BYTES {
                return BifRet::err(BifErr::SystemLimit);
            }
            total_len += len;
            views.push(view);
            cur = tl.raw();
        }
        if invalid_iov || cur != RawWord::NIL {
            return alloc_invalid_setopt(env.ctx, env.atoms, true, "iov");
        }
        let slices: Vec<io::IoSlice<'_>> = views
            .iter()
            .filter_map(|v| {
                let s = bin_view_slice(v);
                (!s.is_empty()).then(|| io::IoSlice::new(s))
            })
            .collect();
        let guard = res
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(sock) = guard.as_ref() else {
            return alloc_error_atom(env.ctx, env.atoms, "closed");
        };
        let r = if slices.is_empty() {
            sock.send(&[])
        } else {
            sock.send_vectored(&slices)
        };
        (r, total_len)
    };

    match send_res {
        Ok(n) if n >= total_len => {
            res.counters
                .write_bytes
                .fetch_add(n as u64, Ordering::Relaxed);
            res.counters.write_packets.fetch_add(1, Ordering::Relaxed);
            BifRet::ok(env.ctx.brand_raw(RawWord::atom(ATOM_OK)))
        }
        Ok(n) => {
            res.counters
                .write_bytes
                .fetch_add(n as u64, Ordering::Relaxed);
            if let Some(ref_id) = select_ref
                && res.register_select(CorePendingSelect {
                    caller_pid: env.self_pid,
                    interest: CoreIoInterest::Write,
                    select_ref: ref_id,
                })
            {
                let reg = socket_registry_from_env(env);
                reg.ensure_reactor();
                reg.wake_reactor();
                let written_w = alloc_u64_word(&mut env.ctx.heap, n as u64);
                let sel = RawWord::atom(env.atoms.intern("select"));
                let tup = alloc_tuple2_raw(env.ctx, sel, written_w);
                BifRet::ok(env.ctx.brand_raw(tup))
            } else {
                res.counters.write_packets.fetch_add(1, Ordering::Relaxed);
                let written_w = alloc_u64_word(&mut env.ctx.heap, n as u64);
                alloc_ok_tuple(env.ctx, written_w)
            }
        }
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => handle_socket_would_block(
            env,
            &res,
            id,
            CoreIoOp::Send,
            CoreIoInterest::Write,
            total_len,
            select_ref,
        ),
        Err(e) => alloc_io_error(env.ctx, env.atoms, &e),
    }
}

fn cbif_socket_sendto_common<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
    public_wrapper: bool,
) -> BifRet<'call> {
    let (Some(sock_v), Some(ref_v)) = (args.first(), args.get(4)) else {
        return cbif_socket_sendto_common_now(env, args, public_wrapper);
    };
    queued_request(env, CoreRequestKind::Writer, *sock_v, *ref_v, |env| {
        cbif_socket_sendto_common_now(env, args, public_wrapper)
    })
}

/// [`cbif_socket_sendto_common`] once the caller holds the writer turn.
fn cbif_socket_sendto_common_now<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
    public_wrapper: bool,
) -> BifRet<'call> {
    let [sock_v, data_v, dest_v, flags_v, ref_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let (id, res) = match resolve_socket_resource(env.ctx, env.atoms, sock_v.raw()) {
        Ok(p) => p,
        Err(ret) => return ret,
    };
    let flags = match decode_msg_flags(env, *flags_v) {
        Ok(flags) => flags,
        Err(ret) => return ret,
    };
    let data = match read_iodata(env.ctx, data_v.raw(), MAX_INET_IO_BYTES) {
        Ok(d) => d,
        Err(e) => return BifRet::err(e),
    };
    // OTP answers `{invalid, sockaddr}` for any address it cannot decode.
    let Ok(sa) = decode_sockaddr(env.ctx, env.atoms, dest_v.raw()) else {
        return alloc_invalid_setopt(env.ctx, env.atoms, true, "sockaddr");
    };
    if !socket_registry_from_env(env).check_net_egress("sendto", sa.as_socket()) {
        return alloc_error_atom(env.ctx, env.atoms, "eacces");
    }
    let select_ref = parse_select_ref_id(&env.ctx.heap, ref_v.raw());
    res.counters.write_tries.fetch_add(1, Ordering::Relaxed);
    let send_res = {
        let guard = res
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(sock) = guard.as_ref() else {
            return alloc_error_atom(env.ctx, env.atoms, "closed");
        };
        sock.send_to_with_flags(&data, &sa, flags)
    };
    match send_res {
        Ok(n) if n >= data.len() => {
            res.counters
                .write_bytes
                .fetch_add(n as u64, Ordering::Relaxed);
            res.counters.write_packets.fetch_add(1, Ordering::Relaxed);
            BifRet::ok(env.ctx.brand_raw(RawWord::atom(ATOM_OK)))
        }
        Ok(n) => {
            res.counters
                .write_bytes
                .fetch_add(n as u64, Ordering::Relaxed);
            res.counters.write_packets.fetch_add(1, Ordering::Relaxed);
            if public_wrapper {
                let rest = data.get(n..).unwrap_or(&[]);
                let rest_bin = alloc_binary_raw(&mut env.ctx.heap, rest);
                alloc_ok_tuple(env.ctx, rest_bin)
            } else {
                let written_w = alloc_u64_word(&mut env.ctx.heap, n as u64);
                alloc_ok_tuple(env.ctx, written_w)
            }
        }
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
            let ret = handle_socket_would_block(
                env,
                &res,
                id,
                CoreIoOp::SendTo,
                CoreIoInterest::Write,
                data.len(),
                select_ref,
            );
            if public_wrapper
                && select_ref.is_some()
                && ret
                    .into_result()
                    .is_ok_and(|v| atom_eq(env.atoms, v.raw(), "select"))
            {
                let eflags = if read_int_i64(&env.ctx.heap, flags_v.raw()).is_some() {
                    flags_v.raw()
                } else {
                    RawWord::small(0)
                };
                let cont = env
                    .ctx
                    .tuple(&[*dest_v, *dest_v, env.ctx.brand_raw(eflags)])
                    .raw();
                let sel = RawWord::atom(env.atoms.intern("select"));
                let tup = alloc_tuple2_raw(env.ctx, sel, cont);
                return BifRet::ok(env.ctx.brand_raw(tup));
            }
            ret
        }
        Err(e) => alloc_io_error(env.ctx, env.atoms, &e),
    }
}

/// `prim_socket:nif_sendto/5` (`(SRef, Data, DestAddr, Flags, Ref)`)
pub fn cbif_prim_socket_nif_sendto_5<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    cbif_socket_sendto_common(env, args, false)
}

/// `prim_socket:sendto/5`
pub fn cbif_prim_socket_sendto_5<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    cbif_socket_sendto_common(env, args, true)
}

/// `prim_socket:nif_sendmsg/5` (`(SRef, Msg, Flags, Ref, HasCmsgs)`)
pub fn cbif_prim_socket_nif_sendmsg_5<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [sock_v, msg_v, flags_v, ref_v, _extra_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let read = turn_read_for(&env.ctx.heap);
    let pairs = collect_map_pairs(&read, msg_v.raw());
    let k_iov = RawWord::atom(env.atoms.intern("iov"));
    let k_addr = RawWord::atom(env.atoms.intern("addr"));
    let k_ctrl = RawWord::atom(env.atoms.intern("ctrl"));
    let mut iov_w = None;
    let mut addr_w = None;
    let mut ctrl_w = None;
    for (k, v) in pairs {
        if k.0 == k_iov.0 {
            iov_w = Some(v);
        } else if k.0 == k_addr.0 {
            addr_w = Some(v);
        } else if k.0 == k_ctrl.0 {
            ctrl_w = Some(v);
        }
    }
    let Some(iov_raw) = iov_w else {
        return BifRet::err(BifErr::BadArg);
    };
    if let Some(ctrl_raw) = ctrl_w {
        return send_message_with_control(
            env, *sock_v, iov_raw, addr_w, ctrl_raw, *flags_v, *ref_v,
        );
    }
    let iov_b = env.ctx.brand_raw(iov_raw);
    if let Some(addr_raw) = addr_w {
        // `essio_sendmsg` names the message field: `{invalid, addr}`.
        if decode_sockaddr(env.ctx, env.atoms, addr_raw).is_err() {
            return alloc_invalid_setopt(env.ctx, env.atoms, true, "addr");
        }
        let addr_b = env.ctx.brand_raw(addr_raw);
        cbif_prim_socket_nif_sendto_5(env, &[*sock_v, iov_b, addr_b, *flags_v, *ref_v])
    } else {
        cbif_prim_socket_nif_send_4(env, &[*sock_v, iov_b, *flags_v, *ref_v])
    }
}

/// `sendmsg(2)` carrying a `ctrl` list encoded within `{otp, sndctrlbuf}`.
fn send_message_with_control<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    sock_v: BifVal<'call>,
    iov_w: RawWord,
    addr_w: Option<RawWord>,
    ctrl_w: RawWord,
    flags_v: BifVal<'call>,
    ref_v: BifVal<'call>,
) -> BifRet<'call> {
    queued_request(env, CoreRequestKind::Writer, sock_v, ref_v, |env| {
        send_message_with_control_now(env, sock_v, iov_w, addr_w, ctrl_w, flags_v, ref_v)
    })
}

/// [`send_message_with_control`] once the caller holds the writer turn.
fn send_message_with_control_now<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    sock_v: BifVal<'call>,
    iov_w: RawWord,
    addr_w: Option<RawWord>,
    ctrl_w: RawWord,
    flags_v: BifVal<'call>,
    ref_v: BifVal<'call>,
) -> BifRet<'call> {
    let (id, res) = match resolve_socket_resource(env.ctx, env.atoms, sock_v.raw()) {
        Ok(p) => p,
        Err(ret) => return ret,
    };
    let capacity = res
        .otp_opts
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .sndctrlbuf;
    let Some(control) =
        ancillary::encode_send_controls(env, ctrl_w, usize::try_from(capacity).unwrap_or(0))
    else {
        let inv = RawWord::atom(env.atoms.intern("invalid"));
        let cause = RawWord::atom(env.atoms.intern("ctrl"));
        let tup = alloc_tuple2_raw(env.ctx, inv, cause);
        return BifRet::ok(env.ctx.brand_raw(tup));
    };
    let data = match read_iodata(env.ctx, iov_w, MAX_INET_IO_BYTES) {
        Ok(d) => d,
        Err(e) => return BifRet::err(e),
    };
    let address = match addr_w
        .map(|w| decode_sockaddr(env.ctx, env.atoms, w))
        .transpose()
    {
        Ok(a) => a,
        Err(_) => return alloc_invalid_setopt(env.ctx, env.atoms, true, "addr"),
    };
    let flags = match decode_msg_flags(env, flags_v) {
        Ok(flags) => flags,
        Err(ret) => return ret,
    };
    let select_ref = parse_select_ref_id(&env.ctx.heap, ref_v.raw());
    res.counters.write_tries.fetch_add(1, Ordering::Relaxed);
    let sent = {
        let guard = res
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(sock) = guard.as_ref() else {
            return alloc_error_atom(env.ctx, env.atoms, "closed");
        };
        let reg = socket_registry_from_env(env);
        if !reg.is_net_unrestricted() {
            let target_sa = match &address {
                Some(sa) => sa.as_socket(),
                None => sock.peer_addr().ok().and_then(|a| a.as_socket()),
            };
            if !reg.check_net_egress("sendmsg", target_sa) {
                return alloc_error_atom(env.ctx, env.atoms, "eacces");
            }
        }
        crate::net::raw_sockopt::sendmsg_ordinal(
            sock.as_raw_fd(),
            std::slice::from_ref(&data),
            flags | libc::MSG_NOSIGNAL,
            address.as_ref(),
            &control,
        )
    };
    match sent {
        Ok(n) => {
            res.counters
                .write_bytes
                .fetch_add(n as u64, Ordering::Relaxed);
            res.counters.write_packets.fetch_add(1, Ordering::Relaxed);
            if n >= data.len() {
                BifRet::ok(env.ctx.brand_raw(RawWord::atom(ATOM_OK)))
            } else {
                let written = alloc_u64_word(&mut env.ctx.heap, n as u64);
                alloc_ok_tuple(env.ctx, written)
            }
        }
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => handle_socket_would_block(
            env,
            &res,
            id,
            CoreIoOp::SendTo,
            CoreIoInterest::Write,
            data.len(),
            select_ref,
        ),
        Err(e) => alloc_io_error(env.ctx, env.atoms, &e),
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
    let (id, res) = match resolve_socket_resource(env.ctx, env.atoms, sock_v.raw()) {
        Ok(p) => p,
        Err(ret) => return ret,
    };
    let flags = match decode_msg_flags(env, *flags_v) {
        Ok(flags) => flags,
        Err(ret) => return ret,
    };
    let capacity = usize::try_from(
        res.otp_opts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .sndctrlbuf,
    )
    .unwrap_or(0);
    let mut messages = Vec::new();
    let mut cur = msgs_v.raw();
    while let Some((hd, tl)) = env.ctx.as_cons(env.ctx.brand_raw(cur)) {
        let msg_w = hd.raw();
        let Some(iov_w) = map_field(env, msg_w, "iov") else {
            return BifRet::err(BifErr::BadArg);
        };
        let data = match read_iodata(env.ctx, iov_w, MAX_INET_IO_BYTES) {
            Ok(d) => d,
            Err(e) => return BifRet::err(e),
        };
        let address = match map_field(env, msg_w, "addr")
            .map(|w| decode_sockaddr(env.ctx, env.atoms, w))
            .transpose()
        {
            Ok(a) => a,
            Err(_) => return alloc_invalid_setopt(env.ctx, env.atoms, true, "addr"),
        };
        let control = match map_field(env, msg_w, "ctrl") {
            None => Vec::new(),
            Some(ctrl_w) => match ancillary::encode_send_controls(env, ctrl_w, capacity) {
                Some(control) => control,
                None => {
                    let inv = RawWord::atom(env.atoms.intern("invalid"));
                    let cause = RawWord::atom(env.atoms.intern("ctrl"));
                    let tup = alloc_tuple2_raw(env.ctx, inv, cause);
                    return BifRet::ok(env.ctx.brand_raw(tup));
                }
            },
        };
        messages.push((data, address, control));
        cur = tl.raw();
    }
    if cur != RawWord::NIL {
        return BifRet::err(BifErr::BadArg);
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
    let select_ref = parse_select_ref_id(&env.ctx.heap, ref_v.raw());
    res.counters.write_tries.fetch_add(1, Ordering::Relaxed);
    let sent = {
        let guard = res
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(sock) = guard.as_ref() else {
            return alloc_error_atom(env.ctx, env.atoms, "closed");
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
                    return alloc_error_atom(env.ctx, env.atoms, "eacces");
                }
            }
        }
        crate::net::raw_sockopt::sendmmsg_ordinal(
            sock.as_raw_fd(),
            &batch,
            flags | libc::MSG_NOSIGNAL,
        )
    };
    match sent {
        Ok(written) => {
            let mut partial = Vec::new();
            for (index, (length, (data, _, _))) in written.iter().zip(&messages).enumerate() {
                res.counters
                    .write_bytes
                    .fetch_add(*length as u64, Ordering::Relaxed);
                res.counters.write_packets.fetch_add(1, Ordering::Relaxed);
                if *length != data.len() {
                    let length = alloc_u64_word(&mut env.ctx.heap, *length as u64);
                    partial.push(alloc_tuple2_raw(
                        env.ctx,
                        RawWord::small(index as i64),
                        length,
                    ));
                }
            }
            if partial.is_empty() {
                return BifRet::ok(env.ctx.brand_raw(RawWord::atom(ATOM_OK)));
            }
            let list = alloc_list_words(env.ctx, &partial);
            alloc_ok_tuple(env.ctx, list)
        }
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
            let total = messages.iter().map(|(data, _, _)| data.len()).sum();
            handle_socket_would_block(
                env,
                &res,
                id,
                CoreIoOp::SendTo,
                CoreIoInterest::Write,
                total,
                select_ref,
            )
        }
        Err(e) => alloc_io_error(env.ctx, env.atoms, &e),
    }
}

/// `prim_socket:nif_recv/4` (`(SRef, Length, Flags, Ref) -> {ok, Bin} | TrapIo(0x67D) | {error, Reason}`)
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
    let (id, res) = match resolve_socket_resource(env.ctx, env.atoms, sock_v.raw()) {
        Ok(p) => p,
        Err(ret) => return ret,
    };
    let req_len = match read_int_usize_nonneg(&env.ctx.heap, len_v.raw(), MAX_INET_IO_BYTES) {
        Ok(l) => l,
        Err(e) => return BifRet::err(e),
    };
    let rcvbuf_cfg = res
        .otp_opts
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .rcvbuf;
    let zero_plan = match rcvbuf_cfg {
        CoreSocketRcvBuf::Single(size) => (1, size),
        CoreSocketRcvBuf::Multi { count, size } => (count, size),
    };
    let zero_plan = (
        usize::try_from(zero_plan.0).unwrap_or(1).clamp(1, 1024),
        usize::try_from(zero_plan.1)
            .unwrap_or(DEFAULT_RECV_CHUNK_BYTES)
            .clamp(1, MAX_INET_IO_BYTES),
    );
    let flags_i32 = match decode_msg_flags(env, *flags_v) {
        Ok(flags) => flags,
        Err(ret) => return ret,
    };
    let msg_flags = nix::sys::socket::MsgFlags::from_bits_truncate(flags_i32);
    // OTP's `zero` handle polls: a would-block answers at once with `timeout`.
    let poll = atom_eq(env.atoms, ref_v.raw(), "zero");
    let select_ref = parse_select_ref_id(&env.ctx.heap, ref_v.raw());
    res.counters.read_tries.fetch_add(1, Ordering::Relaxed);

    TLS_RECV_BUF.with(|cell| {
        let mut scratch = cell.borrow_mut();
        let attempt = {
            let guard = res
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(sock) = guard.as_ref() else {
                return alloc_error_atom(env.ctx, env.atoms, "closed");
            };
            if res.socktype == libc::SOCK_STREAM {
                read_stream_now(
                    sock.as_raw_fd(),
                    req_len,
                    zero_plan,
                    msg_flags,
                    scratch.as_mut_slice(),
                )
            } else {
                read_message_now(
                    sock.as_raw_fd(),
                    req_len,
                    zero_plan.1,
                    msg_flags,
                    scratch.as_mut_slice(),
                )
            }
        };
        match attempt {
            ReadNow::InScratch(n) => {
                res.counters
                    .read_bytes
                    .fetch_add(n as u64, Ordering::Relaxed);
                res.counters.read_packets.fetch_add(1, Ordering::Relaxed);
                let bin = alloc_binary_raw(&mut env.ctx.heap, &scratch[..n]);
                alloc_received(env, &res, select_ref, bin)
            }
            ReadNow::Data(bytes) => {
                res.counters
                    .read_bytes
                    .fetch_add(bytes.len() as u64, Ordering::Relaxed);
                res.counters.read_packets.fetch_add(1, Ordering::Relaxed);
                let bin = if bytes.len() <= dreamvm_core_heap::binary::ON_HEAP_BIN_LIMIT {
                    alloc_binary_raw(&mut env.ctx.heap, &bytes)
                } else {
                    let shared = Arc::new(dreamvm_core_heap::region::TrackedBinBox::from(bytes));
                    dreamvm_core_heap::binary::alloc_shared_refc_bin_raw(&mut env.ctx.heap, shared)
                };
                alloc_received(env, &res, select_ref, bin)
            }
            ReadNow::Error(reason, bytes) => alloc_recv_error(env, reason, &bytes),
            ReadNow::WouldBlock(bytes) if poll => alloc_recv_partial(env, "timeout", &bytes),
            ReadNow::WouldBlock(bytes) if select_ref.is_some() && !bytes.is_empty() => {
                res.counters
                    .read_bytes
                    .fetch_add(bytes.len() as u64, Ordering::Relaxed);
                let ret = handle_socket_would_block(
                    env,
                    &res,
                    id,
                    CoreIoOp::Recv,
                    CoreIoInterest::Read,
                    req_len - bytes.len(),
                    select_ref,
                );
                if !ret
                    .into_result()
                    .is_ok_and(|v| atom_eq(env.atoms, v.raw(), "select"))
                {
                    return ret;
                }
                alloc_recv_partial(env, "select", &bytes)
            }
            ReadNow::WouldBlock(bytes) if !bytes.is_empty() => {
                let bin = alloc_binary_raw(&mut env.ctx.heap, &bytes);
                alloc_ok_tuple(env.ctx, bin)
            }
            ReadNow::WouldBlock(_) => handle_socket_would_block(
                env,
                &res,
                id,
                CoreIoOp::Recv,
                CoreIoInterest::Read,
                req_len,
                select_ref,
            ),
        }
    })
}

enum VectoredSendAbort {
    Closed,
    SystemLimit,
}

type VectoredSendResult = Result<(io::Result<usize>, usize, Option<Vec<u8>>), VectoredSendAbort>;

/// Zero-copy `writev` (`send_vectored`) fast path for nested binary iodata lists (such as TLS
/// `[Header5B, Ciphertext16KiB]`) containing up to `16` aligned binaries (`0` `Vec<u8>` copies).
fn try_send_vectored_iodata(
    read: &TurnRead<'_, '_>,
    root: RawWord,
    res: &CoreSocketResource,
    public_wrapper: bool,
) -> Option<VectoredSendResult> {
    use dreamvm_core_heap::binary::BinView;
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
            if let Some(v) = read_binary(read, read.brand(cur)) {
                let sl = bin_view_slice(&v);
                if !sl.is_empty() {
                    total_len = total_len.saturating_add(sl.len());
                    if total_len > MAX_INET_IO_BYTES {
                        return Some(Err(VectoredSendAbort::SystemLimit));
                    }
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
            if let Some(v) = read_binary(read, head_bw) {
                let sl = bin_view_slice(&v);
                if !sl.is_empty() {
                    total_len = total_len.saturating_add(sl.len());
                    if total_len > MAX_INET_IO_BYTES {
                        return Some(Err(VectoredSendAbort::SystemLimit));
                    }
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
            iov[i] = io::IoSlice::new(bin_view_slice(v));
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
    let rest = match &r {
        Ok(n) if *n < total_len && public_wrapper => {
            let mut rem = Vec::with_capacity(total_len - *n);
            let mut skip = *n;
            for slice in &iov[..view_cnt] {
                if skip >= slice.len() {
                    skip -= slice.len();
                } else {
                    rem.extend_from_slice(&slice[skip..]);
                    skip = 0;
                }
            }
            Some(rem)
        }
        _ => None,
    };
    Some(Ok((r, total_len, rest)))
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
/// `reads` buffers of `size` bytes, ending at the first short read (OTP's
/// `recv_check_full_maybe_done`); `Length > 0` collects exactly that many bytes
/// or stops when the socket would block.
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
    let tag_w = RawWord::atom(env.atoms.intern(tag));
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
        return alloc_error_atom(env.ctx, env.atoms, reason);
    }
    let reason_w = RawWord::atom(env.atoms.intern(reason));
    let bin = alloc_binary_raw(&mut env.ctx.heap, bytes);
    let detail = alloc_tuple2_raw(env.ctx, reason_w, bin);
    let err = RawWord::atom(env.atoms.intern("error"));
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
    let (id, res) = match resolve_socket_resource(env.ctx, env.atoms, sock_v.raw()) {
        Ok(p) => p,
        Err(ret) => return ret,
    };
    let req_len = match read_int_usize_nonneg(&env.ctx.heap, len_v.raw(), MAX_INET_IO_BYTES) {
        Ok(l) => l,
        Err(e) => return BifRet::err(e),
    };
    let flags = match decode_msg_flags(env, *flags_v) {
        Ok(flags) => flags,
        Err(ret) => return ret,
    };
    // A zero length reads one `{otp, rcvbuf}` buffer, as OTP does.
    let cap = if req_len == 0 {
        match res
            .otp_opts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .rcvbuf
        {
            CoreSocketRcvBuf::Single(size) | CoreSocketRcvBuf::Multi { size, .. } => {
                usize::try_from(size).unwrap_or(DEFAULT_RECV_CHUNK_BYTES)
            }
        }
    } else {
        req_len
    };
    let select_ref = parse_select_ref_id(&env.ctx.heap, ref_v.raw());
    res.counters.read_tries.fetch_add(1, Ordering::Relaxed);

    let mut finish_recvfrom =
        |recv_res: Option<io::Result<crate::net::raw_sockopt::ReceivedMessage>>,
         buf: &[u8]|
         -> BifRet<'call> {
            let Some(recv_res) = recv_res else {
                return alloc_error_atom(env.ctx, env.atoms, "closed");
            };
            match recv_res {
                Ok(message) => {
                    // MSG_TRUNC may report the original length; keep initialized bytes.
                    let n = message.count.min(buf.len());
                    res.counters
                        .read_bytes
                        .fetch_add(n as u64, Ordering::Relaxed);
                    res.counters.read_packets.fetch_add(1, Ordering::Relaxed);
                    let bin = alloc_binary_raw(&mut env.ctx.heap, &buf[..n]);
                    let src_w = ancillary::alloc_native_sockaddr(env, &message.address);
                    let pair = alloc_tuple2_raw(env.ctx, src_w, bin);
                    alloc_received(env, &res, select_ref, pair)
                }
                Err(e)
                    if e.kind() == io::ErrorKind::WouldBlock
                        && atom_eq(env.atoms, ref_v.raw(), "zero") =>
                {
                    BifRet::ok(
                        env.ctx
                            .brand_raw(RawWord::atom(env.atoms.intern("timeout"))),
                    )
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => handle_socket_would_block(
                    env,
                    &res,
                    id,
                    CoreIoOp::RecvFrom,
                    CoreIoInterest::Read,
                    req_len,
                    select_ref,
                ),
                Err(e) => alloc_io_error(env.ctx, env.atoms, &e),
            }
        };

    if cap <= TLS_RECV_BUF_LEN {
        TLS_RECV_BUF.with(|cell| {
            let mut scratch = cell.borrow_mut();
            let recv_res = {
                let guard = res
                    .inner
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                guard.as_ref().map(|sock| {
                    crate::net::raw_sockopt::recvmsg_ordinal(
                        sock.as_raw_fd(),
                        &mut scratch[..cap],
                        0,
                        flags,
                    )
                })
            };
            finish_recvfrom(recv_res, &scratch[..cap])
        })
    } else {
        let mut buf = vec![0u8; cap];
        let recv_res = {
            let guard = res
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.as_ref().map(|sock| {
                crate::net::raw_sockopt::recvmsg_ordinal(sock.as_raw_fd(), &mut buf, 0, flags)
            })
        };
        finish_recvfrom(recv_res, &buf)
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
    let vlen = match read_int_usize_nonneg(&env.ctx.heap, vlen_v.raw(), 1024) {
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
    let (id, res) = match resolve_socket_resource(env.ctx, env.atoms, sock_v.raw()) {
        Ok(p) => p,
        Err(ret) => return ret,
    };
    let (buf_sz, ctrl_sz) = match (
        read_int_usize_nonneg(&env.ctx.heap, buf_sz_v.raw(), MAX_INET_IO_BYTES),
        read_int_usize_nonneg(&env.ctx.heap, ctrl_sz_v.raw(), MAX_INET_IO_BYTES),
    ) {
        (Ok(b), Ok(c)) => (b, c),
        (Err(e), _) | (_, Err(e)) => return BifRet::err(e),
    };
    let flags = match decode_msg_flags(env, flags_v) {
        Ok(flags) => flags,
        Err(ret) => return ret,
    };
    let (buf_sz, ctrl_sz) = {
        let opts = res
            .otp_opts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let default_size = match opts.rcvbuf {
            CoreSocketRcvBuf::Single(size) | CoreSocketRcvBuf::Multi { size, .. } => size,
        };
        (
            if buf_sz == 0 {
                usize::try_from(default_size).unwrap_or(DEFAULT_RECV_CHUNK_BYTES)
            } else {
                buf_sz
            },
            if ctrl_sz == 0 {
                usize::try_from(opts.rcvctrlbuf).unwrap_or(1024)
            } else {
                ctrl_sz
            },
        )
    };
    let poll = atom_eq(env.atoms, ref_v.raw(), "zero");
    let select_ref = parse_select_ref_id(&env.ctx.heap, ref_v.raw());
    res.counters.read_tries.fetch_add(1, Ordering::Relaxed);
    if batch.is_none() && buf_sz <= TLS_RECV_BUF_LEN {
        return TLS_RECV_BUF.with(|cell| {
            let mut scratch = cell.borrow_mut();
            let single = {
                let guard = res
                    .inner
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let Some(sock) = guard.as_ref() else {
                    return alloc_error_atom(env.ctx, env.atoms, "closed");
                };
                crate::net::raw_sockopt::recvmsg_ordinal(
                    sock.as_raw_fd(),
                    &mut scratch[..buf_sz],
                    ctrl_sz,
                    flags,
                )
            };
            match single {
                Ok(message) if res.socktype == libc::SOCK_STREAM && message.count == 0 => {
                    alloc_error_atom(env.ctx, env.atoms, "closed")
                }
                Ok(message) => {
                    let n = message.count.min(buf_sz);
                    res.counters
                        .read_bytes
                        .fetch_add(n as u64, Ordering::Relaxed);
                    res.counters.read_packets.fetch_add(1, Ordering::Relaxed);
                    let value = ancillary::alloc_received_message(env, &scratch[..n], &message);
                    alloc_received(env, &res, select_ref, value)
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock && poll => BifRet::ok(
                    env.ctx
                        .brand_raw(RawWord::atom(env.atoms.intern("timeout"))),
                ),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => handle_socket_would_block(
                    env,
                    &res,
                    id,
                    CoreIoOp::RecvFrom,
                    CoreIoInterest::Read,
                    buf_sz,
                    select_ref,
                ),
                Err(e) => alloc_io_error(env.ctx, env.atoms, &e),
            }
        });
    }

    let received = {
        let guard = res
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(sock) = guard.as_ref() else {
            return alloc_error_atom(env.ctx, env.atoms, "closed");
        };
        let fd = sock.as_raw_fd();
        match batch {
            Some(count) => {
                crate::net::raw_sockopt::recvmmsg_ordinal(fd, count, buf_sz, ctrl_sz, flags)
            }
            None => {
                let mut bytes = vec![0u8; buf_sz];
                crate::net::raw_sockopt::recvmsg_ordinal(fd, &mut bytes, ctrl_sz, flags).map(
                    |message| {
                        bytes.truncate(message.count.min(buf_sz));
                        vec![crate::net::raw_sockopt::ReceivedBatchMessage { bytes, message }]
                    },
                )
            }
        }
    };
    match received {
        Ok(messages)
            if res.socktype == libc::SOCK_STREAM
                && messages.first().is_none_or(|m| m.message.count == 0) =>
        {
            alloc_error_atom(env.ctx, env.atoms, "closed")
        }
        Ok(messages) => {
            let mut terms = Vec::with_capacity(messages.len());
            for received in &messages {
                res.counters
                    .read_bytes
                    .fetch_add(received.bytes.len() as u64, Ordering::Relaxed);
                res.counters.read_packets.fetch_add(1, Ordering::Relaxed);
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
                .brand_raw(RawWord::atom(env.atoms.intern("timeout"))),
        ),
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => handle_socket_would_block(
            env,
            &res,
            id,
            CoreIoOp::RecvFrom,
            CoreIoInterest::Read,
            buf_sz,
            select_ref,
        ),
        Err(e) => alloc_io_error(env.ctx, env.atoms, &e),
    }
}

/// `prim_socket:nif_close/1` & `prim_socket:nif_finalize_close/1`
pub fn cbif_prim_socket_nif_close_1<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [sock_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let Ok(id) = extract_socket_handle(env.ctx, env.atoms, sock_v.raw()) else {
        return BifRet::err(BifErr::BadArg);
    };
    let reg = socket_registry_from_env(env);
    let _ = reg.retire_socket(id);
    BifRet::ok(env.ctx.brand_raw(RawWord::atom(ATOM_OK)))
}

/// `prim_socket:nif_shutdown/2` (`(SRef, read | write | read_write) -> ok | {error, Reason}`)
pub fn cbif_prim_socket_nif_shutdown_2<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [sock_v, how_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let id = match extract_socket_handle(env.ctx, env.atoms, sock_v.raw()) {
        Ok(id) => id,
        Err(e) => return BifRet::err(e),
    };
    // A bare reference is not a socket; a closed socket keeps its identity.
    let reg = socket_registry_from_env(env);
    let res = reg.get_socket(id);
    if res.is_none() && reg.get_closed_info(id).is_none() {
        return BifRet::err(BifErr::BadArg);
    }
    let how = match atom_name_owned(env.atoms, how_v.raw()).as_deref() {
        Some("read") => Shutdown::Read,
        Some("write") => Shutdown::Write,
        Some("read_write") => Shutdown::Both,
        // esock_decode_shutdown_how: error:{invalid, {how, How}}.
        _ => {
            let invalid = RawWord::atom(env.atoms.intern("invalid"));
            let how_tag = RawWord::atom(env.atoms.intern("how"));
            let detail = alloc_tuple2_raw(env.ctx, how_tag, how_v.raw());
            let reason = alloc_tuple2_raw(env.ctx, invalid, detail);
            return raise_cold_raw(ExcClass::Error, reason);
        }
    };
    let Some(res) = res else {
        return alloc_error_atom(env.ctx, env.atoms, "closed");
    };
    let guard = res
        .inner
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(sock) = guard.as_ref() else {
        return alloc_error_atom(env.ctx, env.atoms, "closed");
    };
    match sock.shutdown(how) {
        Ok(()) => BifRet::ok(env.ctx.brand_raw(RawWord::atom(ATOM_OK))),
        Err(e) => alloc_io_error(env.ctx, env.atoms, &e),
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
    let (_id, res) = match resolve_socket_resource(env.ctx, env.atoms, sock_v.raw()) {
        Ok(p) => p,
        Err(ret) => return ret,
    };
    let addr_res = {
        let guard = res
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(sock) = guard.as_ref() else {
            return alloc_error_atom(env.ctx, env.atoms, "closed");
        };
        sock.local_addr()
    };
    match addr_res {
        Ok(sa) => {
            let m = encode_sockaddr(env.ctx, env.atoms, &sa);
            alloc_ok_tuple(env.ctx, m)
        }
        Err(e) => alloc_io_error(env.ctx, env.atoms, &e),
    }
}

/// `prim_socket:nif_socknames/2`
pub fn cbif_prim_socket_nif_socknames_2<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [sock_v, _assoc] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let r = cbif_prim_socket_nif_sockname_1(env, &[*sock_v]);
    let Ok(val) = r.into_result() else {
        return r;
    };
    if let Some(tup) = read_tuple(&env.ctx.heap, val.raw())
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
    let (_id, res) = match resolve_socket_resource(env.ctx, env.atoms, sock_v.raw()) {
        Ok(p) => p,
        Err(ret) => return ret,
    };
    let addr_res = {
        let guard = res
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(sock) = guard.as_ref() else {
            return alloc_error_atom(env.ctx, env.atoms, "closed");
        };
        sock.peer_addr()
    };
    match addr_res {
        Ok(sa) => {
            let m = encode_sockaddr(env.ctx, env.atoms, &sa);
            alloc_ok_tuple(env.ctx, m)
        }
        Err(e) => alloc_io_error(env.ctx, env.atoms, &e),
    }
}

/// `prim_socket:nif_peernames/2`
pub fn cbif_prim_socket_nif_peernames_2<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [sock_v, _assoc] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let r = cbif_prim_socket_nif_peername_1(env, &[*sock_v]);
    let Ok(val) = r.into_result() else {
        return r;
    };
    if let Some(tup) = read_tuple(&env.ctx.heap, val.raw())
        && let [tag, sa] = tup
        && tag.0 == RawWord::atom(ATOM_OK).0
    {
        let list = alloc_list_words(env.ctx, &[*sa]);
        return alloc_ok_tuple(env.ctx, list);
    }
    BifRet::ok(val)
}

#[derive(Clone, Copy)]
enum ResolvedOptTarget {
    Plain(&'static crate::net::socket_nif::option_tables::PlainOpt),
    SocketLinger,
    SocketDomain,
    SocketType,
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

fn structured_target_by_name(level: &str, name: &str) -> Option<ResolvedOptTarget> {
    let level_num = structured_level(level)?;
    let (level, options) = STRUCTURED_OPTIONS.iter().find(|(l, _)| *l == level)?;
    let name = options.iter().find(|o| **o == name)?;
    Some(ResolvedOptTarget::Structured {
        kind: (level, name),
        level: level_num,
        opt: selected_nif_option_number(level, name)?,
    })
}

fn structured_target_by_numbers(level_num: i32, opt: i32) -> Option<ResolvedOptTarget> {
    STRUCTURED_OPTIONS.iter().find_map(|(level, options)| {
        if structured_level(level)? != level_num {
            return None;
        }
        let name = options
            .iter()
            .find(|name| selected_nif_option_number(level, name) == Some(opt))?;
        Some(ResolvedOptTarget::Structured {
            kind: (level, name),
            level: level_num,
            opt,
        })
    })
}

fn otp_opt_name_to_code(name: &str) -> Option<i32> {
    match name {
        "debug" => Some(1001),
        "iow" => Some(1002),
        "controlling_process" => Some(1003),
        "rcvbuf" => Some(1004),
        "rcvctrlbuf" => Some(1006),
        "sndctrlbuf" => Some(1007),
        "fd" => Some(1008),
        "meta" => Some(1009),
        "use_registry" => Some(1010),
        "select_read" => Some(1011),
        "domain" => Some(1999),
        _ => None,
    }
}

fn resolve_opt_spec_tuple(
    heap: &HeapMut<'_>,
    atoms: &AtomTable,
    spec_w: RawWord,
    native_value: bool,
) -> Option<ResolvedOptTarget> {
    if native_value && let Some([lvl_w, opt_w]) = read_tuple(heap, spec_w) {
        let sys_lvl =
            if let Some(n) = read_int_i64(heap, *lvl_w).and_then(|v| i32::try_from(v).ok()) {
                n
            } else {
                let lname = atom_name_owned(atoms, *lvl_w)?;
                match lname.as_str() {
                    "socket" => libc::SOL_SOCKET,
                    "ip" => libc::IPPROTO_IP,
                    "ipv6" => libc::IPPROTO_IPV6,
                    "tcp" => libc::IPPROTO_TCP,
                    "udp" => libc::IPPROTO_UDP,
                    _ => return None,
                }
            };
        let sys_opt = read_int_i64(heap, *opt_w).and_then(|v| i32::try_from(v).ok())?;
        return Some(ResolvedOptTarget::Raw {
            level: sys_lvl,
            opt: sys_opt,
        });
    }
    let spec = read_tuple(heap, spec_w)?;
    if let [raw_tag, proto_w, optnum_w] = spec
        && atom_eq(atoms, *raw_tag, "raw")
    {
        let level = read_int_i64(heap, *proto_w).and_then(|v| i32::try_from(v).ok())?;
        let opt = read_int_i64(heap, *optnum_w).and_then(|v| i32::try_from(v).ok())?;
        return Some(ResolvedOptTarget::Raw { level, opt });
    }
    let [lvl_w, name_w] = spec else {
        return None;
    };
    let lvl_name = atom_name_owned(atoms, *lvl_w)?;
    let opt_name = atom_name_owned(atoms, *name_w)?;
    if lvl_name == "otp" {
        return otp_opt_name_to_code(&opt_name).map(ResolvedOptTarget::Otp);
    }
    if lvl_name == "socket" {
        match opt_name.as_str() {
            "linger" => return Some(ResolvedOptTarget::SocketLinger),
            "domain" => return Some(ResolvedOptTarget::SocketDomain),
            "type" => return Some(ResolvedOptTarget::SocketType),
            "protocol" => return Some(ResolvedOptTarget::SocketProtocol),
            _ => {}
        }
    }
    find_plain_option(&lvl_name, &opt_name)
        .map(ResolvedOptTarget::Plain)
        .or_else(|| structured_target_by_name(&lvl_name, &opt_name))
}

fn resolve_nif_num_level_opt(
    heap: &HeapMut<'_>,
    atoms: &AtomTable,
    num_level_w: RawWord,
    num_opt_w: RawWord,
    native_value: bool,
) -> Option<ResolvedOptTarget> {
    let opt_num = read_int_i64(heap, num_opt_w).and_then(|v| i32::try_from(v).ok())?;
    if atom_eq(atoms, num_level_w, "otp") {
        return Some(ResolvedOptTarget::Otp(opt_num));
    }
    let sys_level = if atom_eq(atoms, num_level_w, "socket") {
        libc::SOL_SOCKET
    } else {
        read_int_i64(heap, num_level_w).and_then(|v| i32::try_from(v).ok())?
    };
    if native_value {
        return Some(ResolvedOptTarget::Raw {
            level: sys_level,
            opt: opt_num,
        });
    }
    if sys_level == libc::SOL_SOCKET {
        match opt_num {
            libc::SO_LINGER => return Some(ResolvedOptTarget::SocketLinger),
            libc::SO_DOMAIN => return Some(ResolvedOptTarget::SocketDomain),
            libc::SO_TYPE => return Some(ResolvedOptTarget::SocketType),
            libc::SO_PROTOCOL => return Some(ResolvedOptTarget::SocketProtocol),
            _ => {}
        }
    }
    find_plain_option_by_numbers(sys_level, opt_num)
        .map(ResolvedOptTarget::Plain)
        .or_else(|| structured_target_by_numbers(sys_level, opt_num))
}

fn alloc_invalid_setopt<'call>(
    ctx: &mut BifCtx<'call>,
    atoms: &AtomTable,
    from_nif: bool,
    reason: &str,
) -> BifRet<'call> {
    if from_nif {
        let inv = RawWord::atom(atoms.intern("invalid"));
        let r = RawWord::atom(atoms.intern(reason));
        let tup = alloc_tuple2_raw(ctx, inv, r);
        BifRet::ok(ctx.brand_raw(tup))
    } else {
        alloc_error_atom(ctx, atoms, "einval")
    }
}

fn map_field(env: &CoreBifEnv<'_, '_, '_>, map_w: RawWord, key: &str) -> Option<RawWord> {
    let key_w = RawWord::atom(env.atoms.intern(key));
    let read = turn_read_for(&env.ctx.heap);
    collect_map_pairs(&read, map_w)
        .into_iter()
        .find_map(|(k, v)| (k.0 == key_w.0).then_some(v))
}

fn decode_ipv4_option_address(env: &CoreBifEnv<'_, '_, '_>, w: RawWord) -> Option<[u8; 4]> {
    if let Some(name) = atom_name_owned(env.atoms, w) {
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
    if atom_eq(env.atoms, multiaddr, "loopback") {
        payload[15] = 1;
    } else if !atom_eq(env.atoms, multiaddr, "any") {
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
    if atom_eq(env.atoms, w, "null") {
        return Some(Vec::new());
    }
    let mut payload = decode_ipv4_membership(env, w, false)?;
    let mode = map_field(env, w, "mode")?;
    let mode: u32 = if atom_eq(env.atoms, mode, "include") {
        1
    } else if atom_eq(env.atoms, mode, "exclude") {
        0
    } else {
        return None;
    };
    let mut sources = Vec::new();
    let mut cur = map_field(env, w, "slist")?;
    while let Some((hd, tl)) = env.ctx.as_cons(env.ctx.brand_raw(cur)) {
        sources.push(decode_ipv4_option_address(env, hd.raw())?);
        cur = tl.raw();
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
    if let Some(name) = atom_name_owned(env.atoms, w) {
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
        match atom_name_owned(env.atoms, v) {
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
    from_nif: bool,
) -> BifRet<'call> {
    match target {
        ResolvedOptTarget::SocketDomain
        | ResolvedOptTarget::SocketType
        | ResolvedOptTarget::SocketProtocol => {
            alloc_invalid_setopt(env.ctx, env.atoms, from_nif, "socket_option")
        }
        ResolvedOptTarget::SocketLinger => {
            // OTP: `prim_socket_nif.c::esock_setopt_linger`. Only `abort` or a
            // map carrying both keys with a non-negative linger is accepted.
            let (onoff, sec) = if atom_eq(env.atoms, val_w, "abort") {
                (true, 0)
            } else {
                let read = turn_read_for(&env.ctx.heap);
                let pairs = collect_map_pairs(&read, val_w);
                let k_on = RawWord::atom(env.atoms.intern("onoff"));
                let k_linger = RawWord::atom(env.atoms.intern("linger"));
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
                    return alloc_invalid_setopt(env.ctx, env.atoms, from_nif, "value");
                };
                decoded
            };
            let guard = res
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(sock) = guard.as_ref() else {
                return alloc_error_atom(env.ctx, env.atoms, "closed");
            };
            match write_linger_ordinal(sock.as_raw_fd(), onoff, sec) {
                Ok(()) => BifRet::ok(env.ctx.brand_raw(RawWord::atom(ATOM_OK))),
                Err(e) => alloc_io_error(env.ctx, env.atoms, &e),
            }
        }
        ResolvedOptTarget::Plain(opt) => {
            if opt.access == OptAccess::ReadOnly {
                return alloc_invalid_setopt(env.ctx, env.atoms, from_nif, "socket_option");
            }
            let payload: Vec<u8> = match opt.shape {
                OptShape::Bool => {
                    let Some(b) = read_bool(val_w) else {
                        return alloc_invalid_setopt(env.ctx, env.atoms, from_nif, "value");
                    };
                    let v: i32 = if b { 1 } else { 0 };
                    v.to_ne_bytes().to_vec()
                }
                OptShape::Int => {
                    let Some(n) =
                        read_int_i64(&env.ctx.heap, val_w).and_then(|x| i32::try_from(x).ok())
                    else {
                        return alloc_invalid_setopt(env.ctx, env.atoms, from_nif, "value");
                    };
                    n.to_ne_bytes().to_vec()
                }
                OptShape::Uint => {
                    let Some(n) =
                        read_int_i64(&env.ctx.heap, val_w).and_then(|x| u32::try_from(x).ok())
                    else {
                        return alloc_invalid_setopt(env.ctx, env.atoms, from_nif, "value");
                    };
                    n.to_ne_bytes().to_vec()
                }
                OptShape::Str { max, .. } => {
                    let Ok(mut s) = read_string_bytes(env.ctx, val_w, max) else {
                        return alloc_invalid_setopt(env.ctx, env.atoms, from_nif, "value");
                    };
                    if s.len() >= max {
                        return alloc_invalid_setopt(env.ctx, env.atoms, from_nif, "value");
                    }
                    s.push(0);
                    s
                }
            };
            let guard = res
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(sock) = guard.as_ref() else {
                return alloc_error_atom(env.ctx, env.atoms, "closed");
            };
            match raw_setsockopt(sock.as_fd(), opt.sys_level, opt.sys_opt, &payload) {
                Ok(()) => BifRet::ok(env.ctx.brand_raw(RawWord::atom(ATOM_OK))),
                Err(e) => alloc_io_error(env.ctx, env.atoms, &e),
            }
        }
        ResolvedOptTarget::Structured { kind, level, opt } => {
            let payload = match structured_set_payload(env, kind, val_w) {
                Ok(Some(payload)) => payload,
                Ok(None) => return alloc_invalid_setopt(env.ctx, env.atoms, from_nif, "value"),
                Err(()) => {
                    return alloc_invalid_setopt(env.ctx, env.atoms, from_nif, "socket_option");
                }
            };
            let guard = res
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(sock) = guard.as_ref() else {
                return alloc_error_atom(env.ctx, env.atoms, "closed");
            };
            match raw_setsockopt(sock.as_fd(), level, opt, &payload) {
                Ok(()) => BifRet::ok(env.ctx.brand_raw(RawWord::atom(ATOM_OK))),
                Err(e) => alloc_io_error(env.ctx, env.atoms, &e),
            }
        }
        ResolvedOptTarget::Raw { level, opt } => {
            // OTP `esock_setopt_native` takes iodata first (`GET_BIN`).
            let iodata = (val_w.is_nil() || env.ctx.as_cons(env.ctx.brand_raw(val_w)).is_some())
                .then(|| read_iodata(env.ctx, val_w, MAX_INET_IO_BYTES).ok())
                .flatten();
            let bytes = if let Some(b) = read_bin_bytes(&env.ctx.heap, val_w).or(iodata) {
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
                return if from_nif {
                    alloc_error_invalid(env, "value")
                } else {
                    alloc_error_atom(env.ctx, env.atoms, "einval")
                };
            };
            let guard = res
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(sock) = guard.as_ref() else {
                return alloc_error_atom(env.ctx, env.atoms, "closed");
            };
            match raw_setsockopt(sock.as_fd(), level, opt, &bytes) {
                Ok(()) => BifRet::ok(env.ctx.brand_raw(RawWord::atom(ATOM_OK))),
                Err(e) => alloc_io_error(env.ctx, env.atoms, &e),
            }
        }
        ResolvedOptTarget::Otp(code) => {
            match code {
                1001 => {
                    let Some(b) = read_bool(val_w) else {
                        return alloc_invalid_setopt(env.ctx, env.atoms, from_nif, "value");
                    };
                    res.otp_opts
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .debug = b;
                }
                1002 => {
                    let Some(b) = read_bool(val_w) else {
                        return alloc_invalid_setopt(env.ctx, env.atoms, from_nif, "value");
                    };
                    res.otp_opts
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .iow = b;
                }
                1003 => {
                    // OTP `esock_setopt_otp_ctrl_proc` checks the caller first.
                    if res.owner_pid() != RawWord::NIL && env.self_pid != res.owner_pid() {
                        return alloc_error_invalid(env, "not_owner");
                    }
                    if val_w.as_pid().is_none() {
                        return alloc_invalid_setopt(env.ctx, env.atoms, from_nif, "value");
                    }
                    let reg = socket_registry_from_env(env);
                    if reg.is_process_alive(val_w) {
                        reg.update_owner(id, val_w);
                    } else {
                        // OTP: `esock_setopt_otp_ctrl_proc` fails to monitor a dead
                        // controller and closes the descriptor, as on controller exit.
                        reg.retire_socket(id);
                    }
                }
                1004 => {
                    let parsed = if atom_eq(env.atoms, val_w, "default") {
                        Some(CoreSocketRcvBuf::Single(8192))
                    } else if let Some(n) = read_int_i64(&env.ctx.heap, val_w).filter(|&v| v > 0) {
                        Some(CoreSocketRcvBuf::Single(n))
                    } else if let Some([cnt_w, sz_w]) = read_tuple(&env.ctx.heap, val_w)
                        && let Some(count) = read_int_i64(&env.ctx.heap, *cnt_w).filter(|&v| v > 0)
                        && let Some(size) = (if atom_eq(env.atoms, *sz_w, "default") {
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
                        return alloc_invalid_setopt(env.ctx, env.atoms, from_nif, "value");
                    };
                    res.otp_opts
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .rcvbuf = cfg;
                }
                1006 => {
                    let parsed = if atom_eq(env.atoms, val_w, "default") {
                        Some(1024)
                    } else {
                        read_int_i64(&env.ctx.heap, val_w).filter(|&v| v > 0)
                    };
                    let Some(n) = parsed else {
                        return alloc_invalid_setopt(env.ctx, env.atoms, from_nif, "value");
                    };
                    res.otp_opts
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .rcvctrlbuf = n;
                }
                1007 => {
                    let parsed = if atom_eq(env.atoms, val_w, "default") {
                        Some(1024)
                    } else {
                        read_int_i64(&env.ctx.heap, val_w).filter(|&v| v > 0)
                    };
                    let Some(n) = parsed else {
                        return alloc_invalid_setopt(env.ctx, env.atoms, from_nif, "value");
                    };
                    res.otp_opts
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .sndctrlbuf = n;
                }
                1010 => {
                    let Some(b) = read_bool(val_w) else {
                        return alloc_invalid_setopt(env.ctx, env.atoms, from_nif, "value");
                    };
                    let notify_add = {
                        let mut guard = res
                            .otp_opts
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        let prev = guard.use_registry;
                        guard.use_registry = prev || b;
                        b && !prev
                    };
                    if notify_add {
                        socket_registry_from_env(env).emit_notifications(&[
                            CoreSocketNotification::Registry {
                                add: true,
                                sock: id,
                                from_pid: env.self_pid,
                            },
                        ]);
                    }
                }
                1011 => {
                    let Some(b) = read_bool(val_w) else {
                        return alloc_invalid_setopt(env.ctx, env.atoms, from_nif, "value");
                    };
                    res.otp_opts
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .select_read = b;
                }
                1009 => {
                    // OTP `esock_setopt_otp_meta`: only the controller sets meta.
                    if res.owner_pid() != RawWord::NIL && env.self_pid != res.owner_pid() {
                        return alloc_error_invalid(env, "not_owner");
                    }
                    let Ok(row) = dreamvm_core_heap::ets_full::DetachedRow::from_heap_mut(
                        &mut env.ctx.heap,
                        val_w,
                    ) else {
                        return alloc_invalid_setopt(env.ctx, env.atoms, from_nif, "value");
                    };
                    res.otp_opts
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .meta = Some(row);
                }
                _ => {
                    if from_nif {
                        let inv = RawWord::atom(env.atoms.intern("invalid"));
                        let otp_so = RawWord::atom(env.atoms.intern("otp_socket_option"));
                        let inner =
                            alloc_tuple2_raw(env.ctx, otp_so, RawWord::small(i64::from(code)));
                        let reason = alloc_tuple2_raw(env.ctx, inv, inner);
                        // OTP esock_setopt_otp raises error:{invalid, {otp_socket_option, Opt}}.
                        return raise_cold_raw(ExcClass::Error, reason);
                    }
                    return alloc_error_atom(env.ctx, env.atoms, "einval");
                }
            }
            BifRet::ok(env.ctx.brand_raw(RawWord::atom(ATOM_OK)))
        }
    }
}

fn execute_getopt_target<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    res: &CoreSocketResource,
    target: ResolvedOptTarget,
    native_spec_w: Option<RawWord>,
) -> BifRet<'call> {
    match target {
        ResolvedOptTarget::SocketDomain => {
            let d = match res.domain {
                libc::AF_INET => "inet",
                libc::AF_INET6 => "inet6",
                libc::AF_UNIX => "local",
                _ => "unspec",
            };
            alloc_ok_tuple(env.ctx, RawWord::atom(env.atoms.intern(d)))
        }
        ResolvedOptTarget::SocketType => {
            let t = match res.socktype {
                libc::SOCK_STREAM => "stream",
                libc::SOCK_DGRAM => "dgram",
                libc::SOCK_RAW => "raw",
                libc::SOCK_SEQPACKET => "seqpacket",
                _ => "stream",
            };
            alloc_ok_tuple(env.ctx, RawWord::atom(env.atoms.intern(t)))
        }
        ResolvedOptTarget::SocketProtocol => {
            // OTP: `esock_getopt_sock_protocol` names AF_LOCAL's zero `default`.
            let p = match res.protocol {
                0 if res.domain == libc::AF_UNIX => "default",
                libc::IPPROTO_TCP => "tcp",
                libc::IPPROTO_UDP => "udp",
                libc::IPPROTO_ICMP => "icmp",
                libc::IPPROTO_ICMPV6 => "icmpv6",
                _ => "ip",
            };
            alloc_ok_tuple(env.ctx, RawWord::atom(env.atoms.intern(p)))
        }
        ResolvedOptTarget::SocketLinger => {
            let mut buf = [0u8; 8];
            let got = {
                let guard = res
                    .inner
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let Some(sock) = guard.as_ref() else {
                    return alloc_error_atom(env.ctx, env.atoms, "closed");
                };
                match raw_getsockopt_into(sock.as_fd(), libc::SOL_SOCKET, libc::SO_LINGER, &mut buf)
                {
                    Ok(n) => n,
                    Err(e) => return alloc_io_error(env.ctx, env.atoms, &e),
                }
            };
            if got < 8 {
                return alloc_error_atom(env.ctx, env.atoms, "einval");
            }
            let onoff = i32::from_ne_bytes([buf[0], buf[1], buf[2], buf[3]]) != 0;
            let linger = i32::from_ne_bytes([buf[4], buf[5], buf[6], buf[7]]);
            let pairs = [
                (
                    RawWord::atom(env.atoms.intern("linger")),
                    RawWord::small(i64::from(linger)),
                ),
                (
                    RawWord::atom(env.atoms.intern("onoff")),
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
            let size = res
                .otp_opts
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .rcvctrlbuf;
            let mut buf = vec![0u8; usize::try_from(size).unwrap_or(1024)];
            let got = {
                let guard = res
                    .inner
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let Some(sock) = guard.as_ref() else {
                    return alloc_error_atom(env.ctx, env.atoms, "closed");
                };
                match raw_getsockopt_into(sock.as_fd(), level, opt, &mut buf) {
                    Ok(n) => n,
                    Err(e) => return alloc_io_error(env.ctx, env.atoms, &e),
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
                return alloc_invalid_setopt(env.ctx, env.atoms, true, "socket_option");
            }
            let mut buf = [0u8; 4];
            {
                let guard = res
                    .inner
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let Some(sock) = guard.as_ref() else {
                    return alloc_error_atom(env.ctx, env.atoms, "closed");
                };
                if let Err(e) = raw_getsockopt_into(sock.as_fd(), level, opt, &mut buf) {
                    return alloc_io_error(env.ctx, env.atoms, &e);
                }
            }
            let value = i32::from_ne_bytes(buf);
            let val_w = match kind {
                ("ip", "multicast_if") => {
                    let [a, b, c, d] = buf.map(|byte| RawWord::small(i64::from(byte)));
                    alloc_tuple4_raw(env.ctx, a, b, c, d)
                }
                ("ip", "tos") => alloc_ip_tos_map(env.ctx, env.atoms, value),
                ("ip", "mtu_discover") => ip_tos_name(IP_MTU_DISCOVER_MODES, value)
                    .map_or(RawWord::small(i64::from(value)), |name| {
                        RawWord::atom(env.atoms.intern(name))
                    }),
                ("ipv6", "mtu_discover") => ip_tos_name(IPV6_MTU_DISCOVER_MODES, value)
                    .map_or(RawWord::small(i64::from(value)), |name| {
                        RawWord::atom(env.atoms.intern(name))
                    }),
                _ => RawWord::small(i64::from(value)),
            };
            alloc_ok_tuple(env.ctx, val_w)
        }
        ResolvedOptTarget::Plain(opt) => {
            if opt.access == OptAccess::WriteOnly {
                return alloc_error_atom(env.ctx, env.atoms, "einval");
            }
            let max_len = match opt.shape {
                OptShape::Bool | OptShape::Int | OptShape::Uint => 4,
                OptShape::Str { max, .. } => max,
            };
            let mut buf = vec![0u8; max_len];
            let got_len = {
                let guard = res
                    .inner
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let Some(sock) = guard.as_ref() else {
                    return alloc_error_atom(env.ctx, env.atoms, "closed");
                };
                match raw_getsockopt_into(sock.as_fd(), opt.sys_level, opt.sys_opt, &mut buf) {
                    Ok(len) => len,
                    Err(e) => return alloc_io_error(env.ctx, env.atoms, &e),
                }
            };
            let val_w = match opt.shape {
                OptShape::Bool => {
                    let [b0, b1, b2, b3] = *buf.get(..4).unwrap_or(&[0, 0, 0, 0]) else {
                        return BifRet::err(BifErr::BadArg);
                    };
                    let v = i32::from_ne_bytes([b0, b1, b2, b3]);
                    RawWord::atom(if v != 0 { ATOM_TRUE } else { ATOM_FALSE })
                }
                OptShape::Int => {
                    let [b0, b1, b2, b3] = *buf.get(..4).unwrap_or(&[0, 0, 0, 0]) else {
                        return BifRet::err(BifErr::BadArg);
                    };
                    let v = i32::from_ne_bytes([b0, b1, b2, b3]);
                    alloc_i64_word(&mut env.ctx.heap, i64::from(v))
                }
                OptShape::Uint => {
                    let [b0, b1, b2, b3] = *buf.get(..4).unwrap_or(&[0, 0, 0, 0]) else {
                        return BifRet::err(BifErr::BadArg);
                    };
                    let v = u32::from_ne_bytes([b0, b1, b2, b3]);
                    alloc_u64_word(&mut env.ctx.heap, u64::from(v))
                }
                OptShape::Str { strip_nul, .. } => {
                    let mut slice = buf.get(..got_len).unwrap_or(&[]);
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
            let spec_w = native_spec_w.unwrap_or(RawWord::atom(env.atoms.intern("integer")));
            // OTP `esock_getopt_native`: a size, `integer`, `boolean`, or a
            // binary that is both the input value and the buffer size.
            let spec_bin = read_bin_bytes(&env.ctx.heap, spec_w);
            let mut buf = if let Some(n) = read_int_i64(&env.ctx.heap, spec_w) {
                vec![0u8; usize::try_from(n).unwrap_or(4).clamp(1, 4096)]
            } else if let Some(bin) = spec_bin {
                bin
            } else if atom_eq(env.atoms, spec_w, "integer") || atom_eq(env.atoms, spec_w, "boolean")
            {
                vec![0u8; 4]
            } else {
                return alloc_invalid_setopt(env.ctx, env.atoms, true, "value");
            };
            let got_len = {
                let guard = res
                    .inner
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let Some(sock) = guard.as_ref() else {
                    return alloc_error_atom(env.ctx, env.atoms, "closed");
                };
                match raw_getsockopt_into(sock.as_fd(), level, opt, &mut buf) {
                    Ok(len) => len,
                    Err(e) => return alloc_io_error(env.ctx, env.atoms, &e),
                }
            };
            if atom_eq(env.atoms, spec_w, "boolean") {
                let [b0, b1, b2, b3] = *buf.get(..4).unwrap_or(&[0, 0, 0, 0]) else {
                    return BifRet::err(BifErr::BadArg);
                };
                let b = i32::from_ne_bytes([b0, b1, b2, b3]) != 0;
                return alloc_ok_tuple(
                    env.ctx,
                    RawWord::atom(if b { ATOM_TRUE } else { ATOM_FALSE }),
                );
            }
            if atom_eq(env.atoms, spec_w, "integer") && got_len >= 4 {
                let [b0, b1, b2, b3] = *buf.get(..4).unwrap_or(&[0, 0, 0, 0]) else {
                    return BifRet::err(BifErr::BadArg);
                };
                let n = i32::from_ne_bytes([b0, b1, b2, b3]);
                let iw = alloc_i64_word(&mut env.ctx.heap, i64::from(n));
                return alloc_ok_tuple(env.ctx, iw);
            }
            let slice = buf.get(..got_len).unwrap_or(&[]);
            let bin = alloc_binary_raw(&mut env.ctx.heap, slice);
            alloc_ok_tuple(env.ctx, bin)
        }
        ResolvedOptTarget::Otp(code) => {
            let opts = res
                .otp_opts
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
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
                    None => RawWord::atom(env.atoms.intern("undefined")),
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
                1999 => {
                    let d = match res.domain {
                        libc::AF_INET => "inet",
                        libc::AF_INET6 => "inet6",
                        libc::AF_UNIX => "local",
                        _ => "unspec",
                    };
                    RawWord::atom(env.atoms.intern(d))
                }
                _ => return alloc_error_atom(env.ctx, env.atoms, "einval"),
            };
            drop(opts);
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
    let (id, res) = match resolve_socket_resource(env.ctx, env.atoms, sock_v.raw()) {
        Ok(p) => p,
        Err(ret) => return ret,
    };
    // Support both canonical OTP 29 `(SRef, NumLevel, NumOpt, Value, NativeValue)` AND
    // direct `(SRef, 0, 0, {Level, Opt}, Value)` callers!
    if let Some([raw_tag, proto_w, optnum_w, bin_w]) = read_tuple(&env.ctx.heap, a3_v.raw())
        && atom_eq(env.atoms, *raw_tag, "raw")
        && let Some(level) =
            read_int_i64(&env.ctx.heap, *proto_w).and_then(|v| i32::try_from(v).ok())
        && let Some(opt) =
            read_int_i64(&env.ctx.heap, *optnum_w).and_then(|v| i32::try_from(v).ok())
    {
        return execute_setopt_target(
            env,
            id,
            &res,
            ResolvedOptTarget::Raw { level, opt },
            *bin_w,
            false,
        );
    }
    let native_flag = read_int_i64(&env.ctx.heap, a4_v.raw()) == Some(1);
    if let Some(target) = resolve_nif_num_level_opt(
        &env.ctx.heap,
        env.atoms,
        a1_v.raw(),
        a2_v.raw(),
        native_flag,
    ) {
        return execute_setopt_target(env, id, &res, target, a3_v.raw(), true);
    }
    if let Some(target) = resolve_opt_spec_tuple(&env.ctx.heap, env.atoms, a3_v.raw(), false) {
        return execute_setopt_target(env, id, &res, target, a4_v.raw(), false);
    }
    alloc_invalid_setopt(env.ctx, env.atoms, true, "socket_option")
}

/// `prim_socket:setopt/3` (`(SRef, {Level, Opt}, Value) -> ok | {error, Reason}`)
pub fn cbif_prim_socket_setopt_3<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [sock_v, opt_v, val_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let (id, res) = match resolve_socket_resource(env.ctx, env.atoms, sock_v.raw()) {
        Ok(p) => p,
        Err(ret) => return ret,
    };
    let Some(target) = resolve_opt_spec_tuple(&env.ctx.heap, env.atoms, opt_v.raw(), false) else {
        return alloc_error_atom(env.ctx, env.atoms, "enoprotoopt");
    };
    execute_setopt_target(env, id, &res, target, val_v.raw(), false)
}

/// `prim_socket:setopt_native/3` (`(SRef, {Level, OptNum}, Value) -> ok | {error, Reason}`)
pub fn cbif_prim_socket_setopt_native_3<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [sock_v, opt_v, val_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let (id, res) = match resolve_socket_resource(env.ctx, env.atoms, sock_v.raw()) {
        Ok(p) => p,
        Err(ret) => return ret,
    };
    let Some(target) = resolve_opt_spec_tuple(&env.ctx.heap, env.atoms, opt_v.raw(), true) else {
        return alloc_error_atom(env.ctx, env.atoms, "enoprotoopt");
    };
    execute_setopt_target(env, id, &res, target, val_v.raw(), false)
}

/// `prim_socket:nif_getopt/5` (`(SRef, NumLevel, NumOpt, Kind, ValueOrSpec)`)
pub fn cbif_prim_socket_nif_getopt_5<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [sock_v, a1_v, a2_v, a3_v, a4_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let (_id, res) = match resolve_socket_resource(env.ctx, env.atoms, sock_v.raw()) {
        Ok(p) => p,
        Err(ret) => return ret,
    };
    let is_native = atom_eq(env.atoms, a3_v.raw(), "native");
    if let Some(target) =
        resolve_nif_num_level_opt(&env.ctx.heap, env.atoms, a1_v.raw(), a2_v.raw(), is_native)
    {
        let spec_opt = is_native.then_some(a4_v.raw());
        return execute_getopt_target(env, &res, target, spec_opt);
    }
    if let Some(target) = resolve_opt_spec_tuple(&env.ctx.heap, env.atoms, a3_v.raw(), false) {
        return execute_getopt_target(env, &res, target, None);
    }
    alloc_error_atom(env.ctx, env.atoms, "enoprotoopt")
}

/// `prim_socket:nif_getopt/3` (`(SRef, NumLevel, NumOpt)`)
pub fn cbif_prim_socket_nif_getopt_3<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [sock_v, a1_v, a2_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let target_opt =
        resolve_nif_num_level_opt(&env.ctx.heap, env.atoms, a1_v.raw(), a2_v.raw(), false)
            .or_else(|| resolve_opt_spec_tuple(&env.ctx.heap, env.atoms, a1_v.raw(), false));
    if matches!(target_opt, Some(ResolvedOptTarget::Otp(1010)))
        && let Ok(id) = extract_socket_handle(env.ctx, env.atoms, sock_v.raw())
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
    let (_id, res) = match resolve_socket_resource(env.ctx, env.atoms, sock_v.raw()) {
        Ok(p) => p,
        Err(ret) => return ret,
    };
    if let Some(target) = target_opt {
        return execute_getopt_target(env, &res, target, None);
    }
    alloc_error_atom(env.ctx, env.atoms, "enoprotoopt")
}

/// `prim_socket:getopt/2` & `prim_socket:getopt/3`
pub fn cbif_prim_socket_getopt<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let (sock_v, opt_v) = match args {
        [s, o] | [s, o, _] => (*s, *o),
        _ => return BifRet::err(BifErr::BadArity),
    };
    let target_opt = resolve_opt_spec_tuple(&env.ctx.heap, env.atoms, opt_v.raw(), false);
    if matches!(target_opt, Some(ResolvedOptTarget::Otp(1010)))
        && let Ok(id) = extract_socket_handle(env.ctx, env.atoms, sock_v.raw())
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
    let (_id, res) = match resolve_socket_resource(env.ctx, env.atoms, sock_v.raw()) {
        Ok(p) => p,
        Err(ret) => return ret,
    };
    let Some(target) = target_opt else {
        return alloc_error_atom(env.ctx, env.atoms, "enoprotoopt");
    };
    execute_getopt_target(env, &res, target, None)
}

/// `prim_socket:getopt_native/3`
pub fn cbif_prim_socket_getopt_native_3<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [sock_v, opt_v, spec_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let (_id, res) = match resolve_socket_resource(env.ctx, env.atoms, sock_v.raw()) {
        Ok(p) => p,
        Err(ret) => return ret,
    };
    let Some(target) = resolve_opt_spec_tuple(&env.ctx.heap, env.atoms, opt_v.raw(), true) else {
        return alloc_error_atom(env.ctx, env.atoms, "enoprotoopt");
    };
    execute_getopt_target(env, &res, target, Some(spec_v.raw()))
}

/// `prim_socket:nif_info/0` & `prim_socket:info/0`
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
            .live_ids
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.values().map(|&(id, _)| id).collect()
    };
    let mut num_sockets = 0u64;
    let mut num_dinet = 0u64;
    let mut num_dinet6 = 0u64;
    let num_dlocal = 0u64;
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
                // so `num_dlocal` stays zero (OTP 29 `prim_socket_nif.c` bug).
                libc::AF_INET6 | libc::AF_UNIX => num_dinet6 += 1,
                _ => {}
            }
            match res.socktype {
                libc::SOCK_STREAM => num_tstreams += 1,
                libc::SOCK_DGRAM => num_tdgrams += 1,
                libc::SOCK_SEQPACKET => num_tseqpkgs += 1,
                _ => {}
            }
            match res.protocol {
                libc::IPPROTO_TCP => num_ptcp += 1,
                libc::IPPROTO_UDP => num_pudp += 1,
                crate::net::sctp_sys::IPPROTO_SCTP => num_psctp += 1,
                libc::IPPROTO_IP if res.domain != libc::AF_UNIX => num_pip += 1,
                _ => {}
            }
        }
    }
    if num_sockets == 0 {
        num_sockets = reg.open_socket_count();
    }
    let counter_pairs = [
        (
            RawWord::atom(env.atoms.intern("num_cnt_bits")),
            RawWord::small(64),
        ),
        (
            RawWord::atom(env.atoms.intern("num_dinet")),
            alloc_u64_word(&mut env.ctx.heap, num_dinet),
        ),
        (
            RawWord::atom(env.atoms.intern("num_dinet6")),
            alloc_u64_word(&mut env.ctx.heap, num_dinet6),
        ),
        (
            RawWord::atom(env.atoms.intern("num_dlocal")),
            alloc_u64_word(&mut env.ctx.heap, num_dlocal),
        ),
        (
            RawWord::atom(env.atoms.intern("num_pip")),
            alloc_u64_word(&mut env.ctx.heap, num_pip),
        ),
        (
            RawWord::atom(env.atoms.intern("num_psctp")),
            alloc_u64_word(&mut env.ctx.heap, num_psctp),
        ),
        (
            RawWord::atom(env.atoms.intern("num_ptcp")),
            alloc_u64_word(&mut env.ctx.heap, num_ptcp),
        ),
        (
            RawWord::atom(env.atoms.intern("num_pudp")),
            alloc_u64_word(&mut env.ctx.heap, num_pudp),
        ),
        (
            RawWord::atom(env.atoms.intern("num_sockets")),
            alloc_u64_word(&mut env.ctx.heap, num_sockets),
        ),
        (
            RawWord::atom(env.atoms.intern("num_tdgrams")),
            alloc_u64_word(&mut env.ctx.heap, num_tdgrams),
        ),
        (
            RawWord::atom(env.atoms.intern("num_tseqpkgs")),
            alloc_u64_word(&mut env.ctx.heap, num_tseqpkgs),
        ),
        (
            RawWord::atom(env.atoms.intern("num_tstreams")),
            alloc_u64_word(&mut env.ctx.heap, num_tstreams),
        ),
    ];
    let counters_w = alloc_map_from_raw_pairs(env.ctx, &counter_pairs);
    let io_backend_pairs = [
        (
            RawWord::atom(env.atoms.intern("name")),
            RawWord::atom(env.atoms.intern("tokio")),
        ),
        (
            RawWord::atom(env.atoms.intern("sctp")),
            RawWord::atom(env.atoms.intern("undefined")),
        ),
    ];
    let io_backend_w = alloc_map_from_raw_pairs(env.ctx, &io_backend_pairs);
    let iov_max = nix::unistd::sysconf(nix::unistd::SysconfVar::IOV_MAX)
        .ok()
        .flatten()
        .filter(|limit| *limit > 0)
        .unwrap_or(1024);
    let false_w = RawWord::atom(env.atoms.intern("false"));
    // The default `use_registry/1` set for sockets opened from now on.
    let use_registry = reg.default_use_registry.load(Ordering::Acquire);
    let use_registry_w =
        RawWord::atom(
            env.atoms
                .intern(if use_registry { "true" } else { "false" }),
        );
    let pairs = [
        (RawWord::atom(env.atoms.intern("counters")), counters_w),
        (RawWord::atom(env.atoms.intern("debug")), false_w),
        (RawWord::atom(env.atoms.intern("eei")), false_w),
        (RawWord::atom(env.atoms.intern("io_backend")), io_backend_w),
        (
            RawWord::atom(env.atoms.intern("iov_max")),
            RawWord::small(iov_max),
        ),
        (RawWord::atom(env.atoms.intern("iow")), false_w),
        (RawWord::atom(env.atoms.intern("socket_debug")), false_w),
        (
            RawWord::atom(env.atoms.intern("use_registry")),
            use_registry_w,
        ),
    ];
    let map_w = alloc_map_from_raw_pairs(env.ctx, &pairs);
    BifRet::ok(env.ctx.brand_raw(map_w))
}

fn cbif_socket_info_common<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
    public_wrapper: bool,
) -> BifRet<'call> {
    let [sock_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let Ok(id) = extract_socket_handle(env.ctx, env.atoms, sock_v.raw()) else {
        return BifRet::err(BifErr::BadArg);
    };
    let reg = socket_registry_from_env(env);
    let (domain, socktype, protocol, owner_p, snap, readers, writers, acceptors, states, from_fd) =
        if let Some(res) = reg.get_socket(id) {
            let snap = res.snapshot_counters();
            let (readers, writers, acceptors) = res.requests().counts();
            let closed = res.is_closed();
            let owner = if closed {
                RawWord::NIL
            } else {
                res.owner_pid()
            };
            let closing = if closed {
                ESOCK_STATE_CLOSING | ESOCK_STATE_CLOSED
            } else {
                0
            };
            let states = (
                res.read_state.load(Ordering::Acquire) | closing,
                res.write_state.load(Ordering::Acquire) | closing,
            );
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
                res.from_fd.get().copied(),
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
    let ctr_pairs = [
        (
            RawWord::atom(env.atoms.intern("acc_fails")),
            RawWord::small(0),
        ),
        (
            RawWord::atom(env.atoms.intern("acc_success")),
            alloc_u64_word(&mut env.ctx.heap, snap.accept_count),
        ),
        (
            RawWord::atom(env.atoms.intern("acc_tries")),
            alloc_u64_word(
                &mut env.ctx.heap,
                snap.accept_count.saturating_add(acceptors),
            ),
        ),
        (
            RawWord::atom(env.atoms.intern("acc_waits")),
            alloc_u64_word(&mut env.ctx.heap, acceptors),
        ),
        (
            RawWord::atom(env.atoms.intern("read_byte")),
            alloc_u64_word(&mut env.ctx.heap, snap.read_bytes),
        ),
        (
            RawWord::atom(env.atoms.intern("read_fails")),
            RawWord::small(0),
        ),
        (
            RawWord::atom(env.atoms.intern("read_pkg")),
            alloc_u64_word(&mut env.ctx.heap, snap.read_packets),
        ),
        (
            RawWord::atom(env.atoms.intern("read_pkg_max")),
            alloc_u64_word(&mut env.ctx.heap, snap.read_bytes),
        ),
        (
            RawWord::atom(env.atoms.intern("read_tries")),
            alloc_u64_word(&mut env.ctx.heap, snap.read_tries),
        ),
        (
            RawWord::atom(env.atoms.intern("read_waits")),
            alloc_u64_word(&mut env.ctx.heap, readers),
        ),
        (
            RawWord::atom(env.atoms.intern("write_byte")),
            alloc_u64_word(&mut env.ctx.heap, snap.write_bytes),
        ),
        (
            RawWord::atom(env.atoms.intern("write_fails")),
            RawWord::small(0),
        ),
        (
            RawWord::atom(env.atoms.intern("write_pkg")),
            alloc_u64_word(&mut env.ctx.heap, snap.write_packets),
        ),
        (
            RawWord::atom(env.atoms.intern("write_pkg_max")),
            alloc_u64_word(&mut env.ctx.heap, snap.write_bytes),
        ),
        (
            RawWord::atom(env.atoms.intern("write_tries")),
            alloc_u64_word(&mut env.ctx.heap, snap.write_tries),
        ),
        (
            RawWord::atom(env.atoms.intern("write_waits")),
            alloc_u64_word(&mut env.ctx.heap, writers),
        ),
    ];
    let ctrs_w = alloc_map_from_raw_pairs(env.ctx, &ctr_pairs);
    let domain_str = match domain {
        libc::AF_INET => "inet",
        libc::AF_INET6 => "inet6",
        libc::AF_UNIX => "local",
        _ => "unspec",
    };
    let type_str = match socktype {
        libc::SOCK_STREAM => "stream",
        libc::SOCK_DGRAM => "dgram",
        libc::SOCK_RAW => "raw",
        libc::SOCK_SEQPACKET => "seqpacket",
        _ => "stream",
    };
    let proto_w = if public_wrapper {
        let pname = match protocol {
            libc::IPPROTO_TCP => Some("tcp"),
            libc::IPPROTO_UDP => Some("udp"),
            libc::IPPROTO_IP => Some(if domain == libc::AF_UNIX {
                "default"
            } else {
                "ip"
            }),
            libc::IPPROTO_IPV6 => Some("ipv6"),
            crate::net::sctp_sys::IPPROTO_SCTP => Some("sctp"),
            other => host_protocols()
                .iter()
                .find(|(_, num)| *num == other)
                .and_then(|(names, _)| names.first().map(String::as_str)),
        };
        match pname {
            Some(s) => RawWord::atom(env.atoms.intern(s)),
            None => RawWord::small(i64::from(protocol)),
        }
    } else {
        // OTP 29 `prim_socket.erl:266`: `#{protocol := NumProtocol} = nif_info(SockRef)`
        RawWord::small(i64::from(protocol))
    };
    let owner_w = if owner_p == RawWord::NIL {
        RawWord::atom(env.atoms.intern("undefined"))
    } else {
        owner_p
    };
    // `esock_socket_info_ctype`.
    let ctype_w = match from_fd {
        None => RawWord::atom(env.atoms.intern("normal")),
        Some(CoreSocketFromFd {
            fd,
            duplicated: true,
        }) => alloc_tuple2_raw(
            env.ctx,
            RawWord::atom(env.atoms.intern("fromfd")),
            RawWord::small(i64::from(fd)),
        ),
        Some(_) => RawWord::atom(env.atoms.intern("fromfd")),
    };
    let mut state_list = |bits: u16| -> RawWord {
        let names: Vec<RawWord> = ESOCK_STATE_NAMES
            .iter()
            .filter(|(bit, _)| bits & bit != 0)
            .map(|(_, name)| RawWord::atom(env.atoms.intern(name)))
            .collect();
        alloc_list_words(env.ctx, &names)
    };
    let rstates_w = state_list(states.0);
    let wstates_w = state_list(states.1);
    let pairs = [
        (RawWord::atom(env.atoms.intern("counters")), ctrs_w),
        (RawWord::atom(env.atoms.intern("ctype")), ctype_w),
        (
            RawWord::atom(env.atoms.intern("domain")),
            RawWord::atom(env.atoms.intern(domain_str)),
        ),
        (
            RawWord::atom(env.atoms.intern("num_acceptors")),
            alloc_u64_word(&mut env.ctx.heap, acceptors),
        ),
        (
            RawWord::atom(env.atoms.intern("num_readers")),
            alloc_u64_word(&mut env.ctx.heap, readers),
        ),
        (
            RawWord::atom(env.atoms.intern("num_writers")),
            alloc_u64_word(&mut env.ctx.heap, writers),
        ),
        (RawWord::atom(env.atoms.intern("owner")), owner_w),
        (RawWord::atom(env.atoms.intern("protocol")), proto_w),
        (RawWord::atom(env.atoms.intern("rstates")), rstates_w),
        (
            RawWord::atom(env.atoms.intern("type")),
            RawWord::atom(env.atoms.intern(type_str)),
        ),
        (RawWord::atom(env.atoms.intern("wstates")), wstates_w),
    ];
    let info_w = alloc_map_from_raw_pairs(env.ctx, &pairs);
    BifRet::ok(env.ctx.brand_raw(info_w))
}

/// `prim_socket:nif_info/1` -> per-instance counters & metadata with numeric `protocol`
/// (never global `OriginAlloc::live_bytes()`)
pub fn cbif_prim_socket_nif_info_1<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    cbif_socket_info_common(env, args, false)
}

/// `prim_socket:info/1` -> per-instance counters & metadata with atom `protocol`
pub fn cbif_prim_socket_info_1<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    cbif_socket_info_common(env, args, true)
}

/// `prim_socket:nif_cancel/3` (`(SRef, Op, SelectRef) -> ok | select_sent | {error, Reason}`)
pub fn cbif_prim_socket_nif_cancel_3<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [sock_v, op_v, ref_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let (id, res) = match resolve_socket_resource(env.ctx, env.atoms, sock_v.raw()) {
        Ok(p) => p,
        Err(ret) => return ret,
    };
    // OTP: `esock_cancel_connect_select` leaves the descriptor unconnected.
    if atom_eq(env.atoms, op_v.raw(), "connect") {
        res.clear_write_state(ESOCK_STATE_CONNECTING);
    }
    if let Some(ref_id) = parse_select_ref_id(&env.ctx.heap, ref_v.raw()) {
        let reg = socket_registry_from_env(env);
        let kind = match atom_name_owned(env.atoms, op_v.raw()).as_deref() {
            Some("recv" | "recvfrom" | "recvmsg" | "recvmmsg") => Some(CoreRequestKind::Reader),
            Some("send" | "sendto" | "sendmsg" | "sendmmsg" | "sendv" | "sendfile") => {
                Some(CoreRequestKind::Writer)
            }
            Some("accept") => Some(CoreRequestKind::Acceptor),
            _ => None,
        };
        let scope = kind.map(|kind| (kind, env.self_pid));
        if reg.cancel_scoped(id, ref_id, scope) {
            return BifRet::ok(env.ctx.brand_raw(RawWord::atom(ATOM_OK)));
        }
        return BifRet::ok(
            env.ctx
                .brand_raw(RawWord::atom(env.atoms.intern("select_sent"))),
        );
    }
    BifRet::ok(env.ctx.brand_raw(RawWord::atom(ATOM_OK)))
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
        ("netns", false),
        ("sendfile", true),
    ];
    let mut pairs = Vec::with_capacity(feats.len());
    for (f, supported) in feats {
        pairs.push(alloc_tuple2_raw(
            env.ctx,
            RawWord::atom(env.atoms.intern(f)),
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
    let Some(cat) = atom_name_owned(env.atoms, key_v.raw()) else {
        return BifRet::err(BifErr::BadArg);
    };
    match cat.as_str() {
        "ioctl_requests" => {
            let mut out = Vec::with_capacity(crate::net::socket_ioctl::IOCTL_REQUESTS.len());
            for (name, code, _) in crate::net::socket_ioctl::IOCTL_REQUESTS {
                let code_w = alloc_i64_word(&mut env.ctx.heap, *code as i64);
                out.push(alloc_tuple2_raw(
                    env.ctx,
                    RawWord::atom(env.atoms.intern(name)),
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
                    RawWord::atom(env.atoms.intern(name)),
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
                    RawWord::atom(env.atoms.intern(name)),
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
                    name_words.push(RawWord::atom(env.atoms.intern(n)));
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
                let mut names: Vec<&str> = plain
                    .iter()
                    .filter(|opt| opt.hosted)
                    .map(|opt| opt.name)
                    .collect();
                if let Some((_, structured)) =
                    STRUCTURED_OPTIONS.iter().find(|(cand, _)| cand == level)
                {
                    names.extend_from_slice(structured);
                }
                if *level == "sctp" {
                    names.extend_from_slice(UNIMPLEMENTED_SCTP_OPTIONS);
                }
                names.sort_unstable();
                let mut opt_words = Vec::with_capacity(names.len());
                for name in names {
                    let name_w = RawWord::atom(env.atoms.intern(name));
                    let entry_w = if let Some(num) = selected_nif_option_number(level, name) {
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
                let lvl_atom = RawWord::atom(env.atoms.intern(level));
                let lvl_num_w = alloc_i64_word(&mut env.ctx.heap, i64::from(level_num));
                let tup = env
                    .ctx
                    .tuple(&[
                        env.ctx.brand_raw(lvl_atom),
                        env.ctx.brand_raw(lvl_num_w),
                        env.ctx.brand_raw(opts_list),
                    ])
                    .raw();
                out.push(tup);
            }
            let list_w = alloc_list_words(env.ctx, &out);
            BifRet::ok(env.ctx.brand_raw(list_w))
        }
        _ => BifRet::ok(env.ctx.brand_raw(RawWord::NIL)),
    }
}

/// `prim_socket:supports/1` -> public `[{Capability, boolean()}]`
pub fn cbif_prim_socket_supports_1<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [key_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let Some(cat) = atom_name_owned(env.atoms, key_v.raw()) else {
        return BifRet::err(BifErr::BadArg);
    };
    match cat.as_str() {
        "protocols" => {
            let protos = supported_protocols();
            let mut pairs = Vec::with_capacity(protos.len());
            for p in protos {
                pairs.push(alloc_tuple2_raw(
                    env.ctx,
                    RawWord::atom(env.atoms.intern(&p)),
                    RawWord::atom(ATOM_TRUE),
                ));
            }
            let list_w = alloc_list_words(env.ctx, &pairs);
            BifRet::ok(env.ctx.brand_raw(list_w))
        }
        "options" => {
            let mut out = Vec::new();
            for (lvl, _) in OPTION_LEVELS {
                for name in supported_option_names(lvl) {
                    let opt_t = alloc_tuple2_raw(
                        env.ctx,
                        RawWord::atom(env.atoms.intern(lvl)),
                        RawWord::atom(env.atoms.intern(name)),
                    );
                    out.push(alloc_tuple2_raw(env.ctx, opt_t, RawWord::atom(ATOM_TRUE)));
                }
                if *lvl == "sctp" {
                    let pap = alloc_tuple2_raw(
                        env.ctx,
                        RawWord::atom(env.atoms.intern(lvl)),
                        RawWord::atom(env.atoms.intern("peer_addr_params")),
                    );
                    out.push(alloc_tuple2_raw(env.ctx, pap, RawWord::atom(ATOM_FALSE)));
                    for name in UNIMPLEMENTED_SCTP_OPTIONS {
                        let opt_t = alloc_tuple2_raw(
                            env.ctx,
                            RawWord::atom(env.atoms.intern(lvl)),
                            RawWord::atom(env.atoms.intern(name)),
                        );
                        out.push(alloc_tuple2_raw(env.ctx, opt_t, RawWord::atom(ATOM_FALSE)));
                    }
                }
            }
            let list_w = alloc_list_words(env.ctx, &out);
            BifRet::ok(env.ctx.brand_raw(list_w))
        }
        "msg_flags" => {
            let mut out = Vec::with_capacity(MSG_FLAG_TABLE.len());
            for (name, val) in MSG_FLAG_TABLE {
                out.push(alloc_tuple2_raw(
                    env.ctx,
                    RawWord::atom(env.atoms.intern(name)),
                    RawWord::atom(if *val != 0 { ATOM_TRUE } else { ATOM_FALSE }),
                ));
            }
            let list_w = alloc_list_words(env.ctx, &out);
            BifRet::ok(env.ctx.brand_raw(list_w))
        }
        "ioctl_requests" => {
            let mut out = Vec::with_capacity(crate::net::socket_ioctl::IOCTL_REQUESTS.len());
            for (name, _, _) in crate::net::socket_ioctl::IOCTL_REQUESTS {
                out.push(alloc_tuple2_raw(
                    env.ctx,
                    RawWord::atom(env.atoms.intern(name)),
                    RawWord::atom(ATOM_TRUE),
                ));
            }
            let list_w = alloc_list_words(env.ctx, &out);
            BifRet::ok(env.ctx.brand_raw(list_w))
        }
        "ioctl_flags" => {
            let mut out = Vec::with_capacity(crate::net::socket_ioctl::IOCTL_FLAGS.len());
            for (name, bit) in crate::net::socket_ioctl::IOCTL_FLAGS {
                out.push(alloc_tuple2_raw(
                    env.ctx,
                    RawWord::atom(env.atoms.intern(name)),
                    RawWord::atom(if *bit != 0 { ATOM_TRUE } else { ATOM_FALSE }),
                ));
            }
            let list_w = alloc_list_words(env.ctx, &out);
            BifRet::ok(env.ctx.brand_raw(list_w))
        }
        _ => BifRet::ok(env.ctx.brand_raw(RawWord::NIL)),
    }
}

/// `prim_socket:supports/2` -> `supports(options, Level) -> [{Option, boolean()}]`
pub fn cbif_prim_socket_supports_2<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [key_v, lvl_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let Some(cat) = atom_name_owned(env.atoms, key_v.raw()) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(lvl) = atom_name_owned(env.atoms, lvl_v.raw()) else {
        return BifRet::err(BifErr::BadArg);
    };
    if cat == "options" && OPTION_LEVELS.iter().any(|(cand, _)| *cand == lvl) {
        let mut out = Vec::new();
        for name in supported_option_names(&lvl) {
            out.push(alloc_tuple2_raw(
                env.ctx,
                RawWord::atom(env.atoms.intern(name)),
                RawWord::atom(ATOM_TRUE),
            ));
        }
        if lvl == "sctp" {
            out.push(alloc_tuple2_raw(
                env.ctx,
                RawWord::atom(env.atoms.intern("peer_addr_params")),
                RawWord::atom(ATOM_FALSE),
            ));
            for name in UNIMPLEMENTED_SCTP_OPTIONS {
                out.push(alloc_tuple2_raw(
                    env.ctx,
                    RawWord::atom(env.atoms.intern(name)),
                    RawWord::atom(ATOM_FALSE),
                ));
            }
        }
        let list_w = alloc_list_words(env.ctx, &out);
        return BifRet::ok(env.ctx.brand_raw(list_w));
    }
    BifRet::ok(env.ctx.brand_raw(RawWord::NIL))
}

/// `prim_socket:nif_sendfile/5` (`(SRef, SendRef, Offset, Count, FileRef)`):
/// start a transfer from a raw file. OTP: `essio_sendfile_start`.
pub fn cbif_prim_socket_nif_sendfile_5<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let (Some(sock_v), Some(ref_v)) = (args.first(), args.get(1)) else {
        return cbif_prim_socket_nif_sendfile_5_now(env, args);
    };
    queued_request(env, CoreRequestKind::Writer, *sock_v, *ref_v, |env| {
        cbif_prim_socket_nif_sendfile_5_now(env, args)
    })
}

/// [`cbif_prim_socket_nif_sendfile_5`] once the caller holds the writer turn.
fn cbif_prim_socket_nif_sendfile_5_now<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [sock_v, ref_v, offset_v, count_v, file_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let (id, res) = match resolve_socket_resource(env.ctx, env.atoms, sock_v.raw()) {
        Ok(p) => p,
        Err(ret) => return ret,
    };
    let Some((offset, count)) = sendfile_range(env, *offset_v, *count_v) else {
        return BifRet::err(BifErr::BadArg);
    };
    if res.is_closed() {
        return alloc_error_atom(env.ctx, env.atoms, "closed");
    }
    let busy = res.write_state.load(Ordering::Acquire) & ESOCK_STATE_CONNECTING != 0
        || res
            .sendfile_source
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_some();
    if busy {
        return alloc_error_invalid(env, "state");
    }
    let Some(file_id) = read_cold_handle_in_heap(&env.ctx.heap, file_v.raw()) else {
        return alloc_error_invalid(env, "efile");
    };
    let Some(source) = socket_registry_from_env(env).duplicate_sendfile_source(file_id) else {
        return alloc_error_atom(env.ctx, env.atoms, "einval");
    };
    if offset < 0 {
        drop(source);
        return alloc_error_atom(env.ctx, env.atoms, "einval");
    }
    *res.sendfile_source
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(source);
    send_file_now(env, id, &res, *ref_v, offset as u64, count)
}

/// `prim_socket:nif_sendfile/4` (`(SRef, SendRef, Offset, Count)`): continue
/// after a select. OTP: `essio_sendfile_cont`.
pub fn cbif_prim_socket_nif_sendfile_4<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let (Some(sock_v), Some(ref_v)) = (args.first(), args.get(1)) else {
        return cbif_prim_socket_nif_sendfile_4_now(env, args);
    };
    queued_request(env, CoreRequestKind::Writer, *sock_v, *ref_v, |env| {
        cbif_prim_socket_nif_sendfile_4_now(env, args)
    })
}

/// [`cbif_prim_socket_nif_sendfile_4`] once the caller holds the writer turn.
fn cbif_prim_socket_nif_sendfile_4_now<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [sock_v, ref_v, offset_v, count_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let (id, res) = match resolve_socket_resource(env.ctx, env.atoms, sock_v.raw()) {
        Ok(p) => p,
        Err(ret) => return ret,
    };
    let Some((offset, count)) = sendfile_range(env, *offset_v, *count_v) else {
        return BifRet::err(BifErr::BadArg);
    };
    if res.is_closed() {
        return alloc_error_atom(env.ctx, env.atoms, "closed");
    }
    let active = res
        .sendfile_source
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .is_some();
    if !active {
        let inv = RawWord::atom(env.atoms.intern("invalid"));
        let state = RawWord::atom(env.atoms.intern("state"));
        return raise_cold_raw(ExcClass::Error, alloc_tuple2_raw(env.ctx, inv, state));
    }
    if offset < 0 {
        let _ = res
            .sendfile_source
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        return alloc_error_atom(env.ctx, env.atoms, "einval");
    }
    send_file_now(env, id, &res, *ref_v, offset as u64, count)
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
    let (_id, res) = match resolve_socket_resource(env.ctx, env.atoms, sock_v.raw()) {
        Ok(p) => p,
        Err(ret) => return ret,
    };
    let source = res
        .sendfile_source
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take();
    match source {
        Some(source) => {
            drop(source);
            BifRet::ok(env.ctx.brand_raw(RawWord::atom(ATOM_OK)))
        }
        None => alloc_error_invalid(env, "state"),
    }
}

fn sendfile_range(
    env: &CoreBifEnv<'_, '_, '_>,
    offset_v: BifVal<'_>,
    count_v: BifVal<'_>,
) -> Option<(i64, usize)> {
    let offset = read_int_i64(&env.ctx.heap, offset_v.raw())?;
    let count = read_int_i64(&env.ctx.heap, count_v.raw()).and_then(|v| usize::try_from(v).ok())?;
    Some((offset, count))
}

/// `{error, {invalid, What}}`.
fn alloc_error_invalid<'call>(env: &mut CoreBifEnv<'_, 'call, '_>, what: &str) -> BifRet<'call> {
    let inv = RawWord::atom(env.atoms.intern("invalid"));
    let what = RawWord::atom(env.atoms.intern(what));
    let detail = alloc_tuple2_raw(env.ctx, inv, what);
    let err = RawWord::atom(env.atoms.intern("error"));
    let tup = alloc_tuple2_raw(env.ctx, err, detail);
    BifRet::ok(env.ctx.brand_raw(tup))
}

/// Transfer until `count` bytes (or end of file when `count` is 0), stopping
/// with `{select, Sent}` when the socket would block or when an immutable
/// source exhausts its per-slot quantum. A finished or failed transfer closes
/// the selected source. OTP: `essio_sendfile`.
fn send_file_now<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    id: ColdHandleId,
    res: &CoreSocketResource,
    ref_v: BifVal<'call>,
    mut offset: u64,
    mut remaining: usize,
) -> BifRet<'call> {
    const CHUNK: usize = 0x2000_0000;
    const IMMUTABLE_QUANTUM: usize = 64 * 1024;
    const IMMUTABLE_ATTEMPTS: usize = 4;
    let whole_file = remaining == 0;
    let mut sent = 0usize;
    let outcome = {
        let guard = res
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(sock) = guard.as_ref() else {
            return alloc_error_atom(env.ctx, env.atoms, "closed");
        };
        let source = res
            .sendfile_source
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(input) = source.as_ref() else {
            return alloc_error_atom(env.ctx, env.atoms, "closed");
        };
        match input {
            dreamvm_resources::SendfileSource::OsFd(fd) => loop {
                let chunk = if whole_file {
                    CHUNK
                } else {
                    remaining.min(CHUNK)
                };
                match sendfile_chunk(sock.as_fd(), fd.as_fd(), &mut offset, chunk) {
                    Ok(0) => break Ok(()),
                    Ok(n) => {
                        sent += n;
                        res.counters
                            .write_bytes
                            .fetch_add(n as u64, Ordering::Relaxed);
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
            },
            dreamvm_resources::SendfileSource::ImmutableBytes(bytes) => {
                let available = usize::try_from(offset)
                    .ok()
                    .and_then(|start| bytes.len().checked_sub(start))
                    .unwrap_or(0);
                let target_total = if whole_file {
                    available
                } else {
                    remaining.min(available)
                };
                let mut attempts = 0usize;
                loop {
                    if sent >= target_total {
                        break Ok(());
                    }
                    if sent >= IMMUTABLE_QUANTUM || attempts >= IMMUTABLE_ATTEMPTS {
                        break Err(io::Error::from(io::ErrorKind::WouldBlock));
                    }
                    let step = (target_total - sent).min(IMMUTABLE_QUANTUM - sent);
                    let start = offset as usize;
                    match rustix::net::send(
                        sock.as_fd(),
                        &bytes[start..start + step],
                        rustix::net::SendFlags::NOSIGNAL,
                    ) {
                        Ok(0) => break Ok(()),
                        Ok(n) => {
                            attempts += 1;
                            offset += n as u64;
                            sent += n;
                            res.counters
                                .write_bytes
                                .fetch_add(n as u64, Ordering::Relaxed);
                            if !whole_file {
                                remaining -= n;
                            }
                        }
                        Err(rustix::io::Errno::INTR) => {}
                        Err(e) => break Err(io::Error::from(e)),
                    }
                }
            }
        }
    };
    match outcome {
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
            let select_ref = parse_select_ref_id(&env.ctx.heap, ref_v.raw());
            let ret = handle_socket_would_block(
                env,
                res,
                id,
                CoreIoOp::Send,
                CoreIoInterest::Write,
                remaining,
                select_ref,
            );
            if !ret
                .into_result()
                .is_ok_and(|v| atom_eq(env.atoms, v.raw(), "select"))
            {
                return ret;
            }
            let sel = RawWord::atom(env.atoms.intern("select"));
            let sent_w = alloc_u64_word(&mut env.ctx.heap, sent as u64);
            let tup = alloc_tuple2_raw(env.ctx, sel, sent_w);
            BifRet::ok(env.ctx.brand_raw(tup))
        }
        result => {
            res.sendfile_source
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take();
            match result {
                Ok(()) => {
                    res.counters.write_packets.fetch_add(1, Ordering::Relaxed);
                    let sent_w = alloc_u64_word(&mut env.ctx.heap, sent as u64);
                    alloc_ok_tuple(env.ctx, sent_w)
                }
                Err(e) => alloc_io_error(env.ctx, env.atoms, &e),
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

/// `prim_socket:nif_peeloff/2`
pub fn cbif_prim_socket_enotsup<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    _args: &[BifVal<'call>],
) -> BifRet<'call> {
    alloc_error_atom(env.ctx, env.atoms, "enotsup")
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
    let pairs = [
        (
            RawWord::atom(env.atoms.intern("debug")),
            RawWord::atom(dreamvm_core_word::ATOM_FALSE),
        ),
        (
            RawWord::atom(env.atoms.intern("netns")),
            RawWord::atom(dreamvm_core_word::ATOM_FALSE),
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
        Err(reason) => alloc_error_atom(env.ctx, env.atoms, reason),
    }
}

/// `prim_net:nif_getaddrinfo/3` & `prim_net:getaddrinfo/2`
pub fn cbif_prim_net_getaddrinfo_common<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    host_w: RawWord,
    service_w: RawWord,
) -> BifRet<'call> {
    let undef = RawWord::atom(env.atoms.intern("undefined"));
    let host_c = if host_w.0 == undef.0 {
        None
    } else {
        let Ok(bytes) = read_string_bytes(env.ctx, host_w, 4096) else {
            return BifRet::err(BifErr::BadArg);
        };
        let Ok(cs) = CString::new(bytes) else {
            return BifRet::err(BifErr::BadArg);
        };
        Some(cs)
    };
    let serv_c = if service_w.0 == undef.0 {
        None
    } else {
        let Ok(bytes) = read_string_bytes(env.ctx, service_w, 1024) else {
            return BifRet::err(BifErr::BadArg);
        };
        let Ok(cs) = CString::new(bytes) else {
            return BifRet::err(BifErr::BadArg);
        };
        Some(cs)
    };
    match getaddrinfo_blocking(host_c, serv_c) {
        Ok(nodes) => {
            let mut list_items = Vec::with_capacity(nodes.len());
            for AddrInfoOwned {
                family,
                socktype,
                protocol,
                addr,
            } in nodes
            {
                let addr_w = encode_sockaddr_owned(env.ctx, env.atoms, &addr);
                let fam_w = match family {
                    libc::AF_INET => RawWord::atom(env.atoms.intern("inet")),
                    libc::AF_INET6 => RawWord::atom(env.atoms.intern("inet6")),
                    libc::AF_UNSPEC => RawWord::atom(env.atoms.intern("unspec")),
                    other => RawWord::small(i64::from(other)),
                };
                let st_w = match socktype {
                    0 => RawWord::atom(env.atoms.intern("any")),
                    libc::SOCK_STREAM => RawWord::atom(env.atoms.intern("stream")),
                    libc::SOCK_DGRAM => RawWord::atom(env.atoms.intern("dgram")),
                    libc::SOCK_RAW => RawWord::atom(env.atoms.intern("raw")),
                    libc::SOCK_SEQPACKET => RawWord::atom(env.atoms.intern("seqpacket")),
                    other => RawWord::small(i64::from(other)),
                };
                let p_w = match protocol {
                    0 => RawWord::atom(env.atoms.intern("ip")),
                    6 => RawWord::atom(env.atoms.intern("tcp")),
                    17 => RawWord::atom(env.atoms.intern("udp")),
                    132 => RawWord::atom(env.atoms.intern("sctp")),
                    other => RawWord::small(i64::from(other)),
                };
                let pairs = [
                    (RawWord::atom(env.atoms.intern("addr")), addr_w),
                    (RawWord::atom(env.atoms.intern("family")), fam_w),
                    (RawWord::atom(env.atoms.intern("protocol")), p_w),
                    (RawWord::atom(env.atoms.intern("socktype")), st_w),
                ];
                list_items.push(alloc_map_from_raw_pairs(env.ctx, &pairs));
            }
            let list_w = alloc_list_words(env.ctx, &list_items);
            alloc_ok_tuple(env.ctx, list_w)
        }
        Err(rc) => alloc_error_atom(env.ctx, env.atoms, eai_reason(rc)),
    }
}

/// `prim_net:nif_getaddrinfo/3`
pub fn cbif_prim_net_nif_getaddrinfo_3<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [host_v, serv_v, _hints_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    cbif_prim_net_getaddrinfo_common(env, host_v.raw(), serv_v.raw())
}

/// `prim_net:getaddrinfo/2`
pub fn cbif_prim_net_getaddrinfo_2<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [host_v, serv_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    cbif_prim_net_getaddrinfo_common(env, host_v.raw(), serv_v.raw())
}

/// `prim_net:nif_getnameinfo/2` & `prim_net:getnameinfo/2`
pub fn cbif_prim_net_getnameinfo_2<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [sa_v, _flags_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let sa = match decode_sockaddr(env.ctx, env.atoms, sa_v.raw()) {
        Ok(s) => s,
        Err(e) => return BifRet::err(e),
    };
    let (host_str, serv_str) = match sa.as_socket() {
        Some(SocketAddr::V4(v4)) => (v4.ip().to_string(), v4.port().to_string()),
        Some(SocketAddr::V6(v6)) => (v6.ip().to_string(), v6.port().to_string()),
        None => return alloc_error_atom(env.ctx, env.atoms, "einval"),
    };
    let h_cl = match alloc_charlist(env.ctx, host_str.as_bytes()) {
        Ok(w) => w,
        Err(e) => return BifRet::err(e),
    };
    let s_cl = match alloc_charlist(env.ctx, serv_str.as_bytes()) {
        Ok(w) => w,
        Err(e) => return BifRet::err(e),
    };
    let pairs = [
        (RawWord::atom(env.atoms.intern("host")), h_cl),
        (RawWord::atom(env.atoms.intern("service")), s_cl),
    ];
    let map_w = alloc_map_from_raw_pairs(env.ctx, &pairs);
    alloc_ok_tuple(env.ctx, map_w)
}

/// `prim_net:getservbyname/2` & `nif_getservbyname/2`
pub fn cbif_prim_net_getservbyname_2<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [name_v, proto_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let Ok(name_b) = read_string_bytes(env.ctx, name_v.raw(), 256) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Ok(proto_b) = read_string_bytes(env.ctx, proto_v.raw(), 64) else {
        return BifRet::err(BifErr::BadArg);
    };
    match inet_drv_getservbyname(&name_b, &proto_b) {
        Some(port) => alloc_ok_tuple(env.ctx, RawWord::small(i64::from(port))),
        None => alloc_error_atom(env.ctx, env.atoms, "einval"),
    }
}

/// `prim_net:getservbyport/2` & `nif_getservbyport/2`
pub fn cbif_prim_net_getservbyport_2<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [port_v, proto_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    // `enet_getservbyport`: a port that is not an unsigned int is `einval`, and
    // `htons` keeps its low 16 bits.
    let Some(port) = read_int_i64(&env.ctx.heap, port_v.raw()).and_then(|v| u32::try_from(v).ok())
    else {
        return alloc_error_atom(env.ctx, env.atoms, "einval");
    };
    let Ok(proto_b) = read_string_bytes(env.ctx, proto_v.raw(), 64) else {
        return BifRet::err(BifErr::BadArg);
    };
    match inet_drv_getservbyport(port as u16, &proto_b) {
        Some(bytes) => match alloc_charlist(env.ctx, &bytes) {
            Ok(w) => alloc_ok_tuple(env.ctx, w),
            Err(e) => BifRet::err(e),
        },
        None => alloc_error_atom(env.ctx, env.atoms, "einval"),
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
    let Ok(bytes) = read_string_bytes(env.ctx, name_v.raw(), libc::IF_NAMESIZE) else {
        return alloc_error_atom(env.ctx, env.atoms, "einval");
    };
    let Ok(cs) = CString::new(bytes) else {
        return alloc_error_atom(env.ctx, env.atoms, "einval");
    };
    match host_if_name2index(&cs) {
        Ok(idx) => {
            let iw = alloc_u64_word(&mut env.ctx.heap, u64::from(idx));
            alloc_ok_tuple(env.ctx, iw)
        }
        Err(reason) => alloc_error_atom(env.ctx, env.atoms, reason),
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
    let Some(idx) = read_int_i64(&env.ctx.heap, idx_v.raw()).and_then(|v| u32::try_from(v).ok())
    else {
        return BifRet::err(BifErr::BadArg);
    };
    match host_if_index2name(idx) {
        Ok((buf, len)) => match alloc_charlist(env.ctx, buf.get(..len).unwrap_or(&[])) {
            Ok(w) => alloc_ok_tuple(env.ctx, w),
            Err(e) => BifRet::err(e),
        },
        Err(reason) => alloc_error_atom(env.ctx, env.atoms, reason),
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
    match selected_if_names_host() {
        SelectedIfNamesHost::Names(entries) => {
            let mut items = Vec::with_capacity(entries.len());
            for (idx, name) in entries {
                let iw = alloc_u64_word(&mut env.ctx.heap, u64::from(idx));
                let nw = match alloc_charlist(env.ctx, &name) {
                    Ok(w) => w,
                    Err(e) => return BifRet::err(e),
                };
                items.push(alloc_tuple2_raw(env.ctx, iw, nw));
            }
            let list_w = alloc_list_words(env.ctx, &items);
            alloc_ok_tuple(env.ctx, list_w)
        }
        SelectedIfNamesHost::Error(reason) => alloc_error_atom(env.ctx, env.atoms, reason),
        SelectedIfNamesHost::SystemLimit | SelectedIfNamesHost::Corrupt => {
            BifRet::err(BifErr::SystemLimit)
        }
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
        (libc::IFF_MASTER, "master"),
        (libc::IFF_SLAVE, "slave"),
        (libc::IFF_MULTICAST, "multicast"),
        (libc::IFF_PORTSEL, "portsel"),
        (libc::IFF_AUTOMEDIA, "automedia"),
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

/// `prim_net:getifaddrs/1` & `nif_getifaddrs/1`
pub fn cbif_prim_net_getifaddrs_1<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    if args.len() > 1 {
        return BifRet::err(BifErr::BadArity);
    }
    match selected_getifaddrs_host() {
        SelectedIfaddrsHost::Entries(entries) => {
            let mut items = Vec::with_capacity(entries.len());
            for entry in entries {
                let name_w = match alloc_charlist(env.ctx, &entry.name) {
                    Ok(w) => w,
                    Err(e) => return BifRet::err(e),
                };
                let flags_w = encode_ifaddr_flags(env.ctx, env.atoms, entry.flags);
                let mut pairs = Vec::with_capacity(5);
                pairs.push((RawWord::atom(env.atoms.intern("flags")), flags_w));
                pairs.push((RawWord::atom(env.atoms.intern("name")), name_w));
                if let Some(a) = entry.addr {
                    let aw = encode_selected_ifaddr(env.ctx, env.atoms, a);
                    pairs.push((RawWord::atom(env.atoms.intern("addr")), aw));
                }
                if let Some(nm) = entry.netmask {
                    let nw = encode_selected_ifaddr(env.ctx, env.atoms, nm);
                    pairs.push((RawWord::atom(env.atoms.intern("netmask")), nw));
                }
                if let Some((tag, pa)) = entry.peer {
                    let pw = encode_selected_ifaddr(env.ctx, env.atoms, pa);
                    pairs.push((RawWord::atom(env.atoms.intern(tag)), pw));
                }
                items.push(alloc_map_from_raw_pairs(env.ctx, &pairs));
            }
            let list_w = alloc_list_words(env.ctx, &items);
            alloc_ok_tuple(env.ctx, list_w)
        }
        SelectedIfaddrsHost::Error(error) => alloc_error_atom(
            env.ctx,
            env.atoms,
            errno_name(error.raw_os_error().unwrap_or(libc::EINVAL)),
        ),
        SelectedIfaddrsHost::SystemLimit => BifRet::err(BifErr::SystemLimit),
    }
}

/// `inet:getstat/1` & `inet:getstat/2`
pub fn cbif_inet_getstat<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let sock_v = match args {
        [s] | [s, _] => s,
        _ => return BifRet::err(BifErr::BadArity),
    };
    let (_id, res) = match resolve_socket_resource(env.ctx, env.atoms, sock_v.raw()) {
        Ok(p) => p,
        Err(ret) => return ret,
    };
    let snap = res.snapshot_counters();
    let ro = alloc_u64_word(&mut env.ctx.heap, snap.read_bytes);
    let rc = alloc_u64_word(&mut env.ctx.heap, snap.read_packets);
    let so = alloc_u64_word(&mut env.ctx.heap, snap.write_bytes);
    let sc = alloc_u64_word(&mut env.ctx.heap, snap.write_packets);
    let recv_oct = alloc_tuple2_raw(env.ctx, RawWord::atom(env.atoms.intern("recv_oct")), ro);
    let recv_cnt = alloc_tuple2_raw(env.ctx, RawWord::atom(env.atoms.intern("recv_cnt")), rc);
    let send_oct = alloc_tuple2_raw(env.ctx, RawWord::atom(env.atoms.intern("send_oct")), so);
    let send_cnt = alloc_tuple2_raw(env.ctx, RawWord::atom(env.atoms.intern("send_cnt")), sc);
    let list_w = alloc_list_words(env.ctx, &[recv_oct, recv_cnt, send_oct, send_cnt]);
    alloc_ok_tuple(env.ctx, list_w)
}

/// `gen_tcp:send/2` fast path over [`CoreSocketResource`]
pub fn cbif_gen_tcp_send_2<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [sock_v, data_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let fl = env.ctx.brand_raw(RawWord::small(0));
    let nowait = env.ctx.brand_raw(RawWord::atom(env.atoms.intern("nowait")));
    cbif_prim_socket_nif_send_4(env, &[*sock_v, *data_v, fl, nowait])
}

/// `gen_tcp:recv/2` & `gen_tcp:recv/3` fast path over [`CoreSocketResource`]
pub fn cbif_gen_tcp_recv<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let (sock_v, len_v) = match args {
        [s, l] | [s, l, _] => (*s, *l),
        _ => return BifRet::err(BifErr::BadArity),
    };
    let fl = env.ctx.brand_raw(RawWord::small(0));
    let nowait = env.ctx.brand_raw(RawWord::atom(env.atoms.intern("nowait")));
    cbif_prim_socket_nif_recv_4(env, &[sock_v, len_v, fl, nowait])
}

// ---------------------------------------------------------------------------
// Static CoreBifEntry table, CoreInetBifRegistry & CoreBifRegistration
// ---------------------------------------------------------------------------

/// Retains `dreamvm-bif-inet`'s `CoreBifRegistration` inventory slice across static linking.
#[doc(hidden)]
#[must_use]
pub const fn core_bif_link_anchor() -> usize {
    CORE_INET_BIF_TABLE.len()
}

macro_rules! declare_core_inet_bifs {
    (
        inventory: [$(($mod:expr, $name:expr, $arity:expr, $cost:expr, $pub:expr, $func:ident)),* $(,)?],
        table_only: [$(($tmod:expr, $tname:expr, $tarity:expr, $tcost:expr, $tpub:expr, $tfunc:ident)),* $(,)?]
    ) => {
        /// Static zero-`dyn` table of Next-Gen `prim_socket`, `prim_net`, `inet`, `gen_tcp`, and `gen_udp` entrypoints.
        pub static CORE_INET_BIF_TABLE: &[CoreBifEntry] = &[
            $(
                CoreBifEntry {
                    module: $mod,
                    name: $name,
                    arity: $arity,
                    func: $func,
                },
            )*
            $(
                CoreBifEntry {
                    module: $tmod,
                    name: $tname,
                    arity: $tarity,
                    func: $tfunc,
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
                    native_impl: env!("CARGO_PKG_NAME"),
                    origin: module_path!(),
                }
            }
        )*
    };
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
        cbif_prim_socket_nif_close_1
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
        cbif_prim_socket_enotsup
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
        cbif_prim_socket_nif_command_1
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
        cbif_prim_socket_enotsup
    ),
    (
        "prim_net",
        "nif_get_if_entry",
        1,
        2,
        false,
        cbif_prim_socket_enotsup
    ),
    (
        "prim_net",
        "nif_get_interface_info",
        1,
        2,
        false,
        cbif_prim_socket_enotsup
    ),
    (
        "prim_net",
        "nif_get_ip_address_table",
        1,
        2,
        false,
        cbif_prim_socket_enotsup
    ),
    ],
    table_only: [
    ("prim_socket", "on_load", 0, 1, false, cbif_prim_on_load),
    ("prim_socket", "on_load", 1, 1, false, cbif_prim_on_load),
    ("prim_socket", "open", 2, 5, true, cbif_prim_socket_nif_open_2),
    ("prim_socket", "open", 4, 5, true, cbif_prim_socket_nif_open_4),
    ("prim_socket", "bind", 2, 4, true, cbif_prim_socket_nif_bind_2),
    ("prim_socket", "bind", 3, 4, true, cbif_prim_socket_nif_bind_3),
    ("prim_socket", "listen", 2, 3, true, cbif_prim_socket_nif_listen_2),
    ("prim_socket", "accept", 2, 4, true, cbif_prim_socket_nif_accept_2),
    ("prim_socket", "connect", 1, 3, true, cbif_prim_socket_nif_connect_1),
    ("prim_socket", "connect", 3, 5, true, cbif_prim_socket_nif_connect_3),
    ("prim_socket", "send", 4, 4, true, cbif_prim_socket_send_4),
    ("prim_socket", "sendto", 5, 4, true, cbif_prim_socket_sendto_5),
    ("prim_socket", "sendmsg", 5, 4, true, cbif_prim_socket_nif_sendmsg_5),
    ("prim_socket", "recv", 4, 4, true, cbif_prim_socket_nif_recv_4),
    ("prim_socket", "recvfrom", 4, 4, true, cbif_prim_socket_nif_recvfrom_safe_4),
    ("prim_socket", "recvmsg", 5, 4, true, cbif_prim_socket_nif_recvmsg_5),
    ("prim_socket", "close", 1, 2, true, cbif_prim_socket_nif_close_1),
    ("prim_socket", "finalize_close", 1, 2, true, cbif_prim_socket_nif_close_1),
    ("prim_socket", "shutdown", 2, 2, true, cbif_prim_socket_nif_shutdown_2),
    ("prim_socket", "setopt", 3, 2, true, cbif_prim_socket_setopt_3),
    ("prim_socket", "setopt_native", 3, 2, true, cbif_prim_socket_setopt_native_3),
    ("prim_socket", "getopt", 2, 2, true, cbif_prim_socket_getopt),
    ("prim_socket", "getopt", 3, 2, true, cbif_prim_socket_getopt),
    ("prim_socket", "getopt_native", 3, 2, true, cbif_prim_socket_getopt_native_3),
    ("prim_socket", "sockname", 1, 2, true, cbif_prim_socket_nif_sockname_1),
    ("prim_socket", "peername", 1, 2, true, cbif_prim_socket_nif_peername_1),
    ("prim_socket", "info", 0, 2, true, cbif_prim_socket_nif_info_0),
    ("prim_socket", "info", 1, 2, true, cbif_prim_socket_info_1),
    ("prim_socket", "cancel", 3, 2, true, cbif_prim_socket_nif_cancel_3),
    ("prim_socket", "supports", 0, 1, true, cbif_prim_socket_nif_supports_0),
    ("prim_socket", "supports", 1, 1, true, cbif_prim_socket_supports_1),
    ("prim_socket", "supports", 2, 1, true, cbif_prim_socket_supports_2),
    ("prim_net", "on_load", 0, 1, false, cbif_prim_on_load),
    ("prim_net", "on_load", 1, 1, false, cbif_prim_on_load),
    ("prim_net", "info", 0, 1, true, cbif_prim_net_nif_info_0),
    ("prim_net", "gethostname", 0, 2, true, cbif_prim_net_gethostname_0),
    ("prim_net", "getaddrinfo", 2, 10, true, cbif_prim_net_getaddrinfo_2),
    ("prim_net", "getnameinfo", 2, 5, true, cbif_prim_net_getnameinfo_2),
    ("prim_net", "getservbyname", 2, 3, true, cbif_prim_net_getservbyname_2),
    ("prim_net", "getservbyport", 2, 3, true, cbif_prim_net_getservbyport_2),
    ("prim_net", "if_name2index", 1, 2, true, cbif_prim_net_if_name2index_1),
    ("prim_net", "if_index2name", 1, 2, true, cbif_prim_net_if_index2name_1),
    ("prim_net", "if_names", 0, 3, true, cbif_prim_net_if_names_0),
    ("prim_net", "getifaddrs", 1, 4, true, cbif_prim_net_getifaddrs_1),
    ("inet", "getstat", 1, 2, true, cbif_inet_getstat),
    ("inet", "getstat", 2, 2, true, cbif_inet_getstat),
    (
        "inet",
        "sockname",
        1,
        2,
        true,
        cbif_prim_socket_nif_sockname_1
    ),
    (
        "inet",
        "peername",
        1,
        2,
        true,
        cbif_prim_socket_nif_peername_1
    ),
    ("inet", "close", 1, 2, true, cbif_prim_socket_nif_close_1),
    ("gen_tcp", "send", 2, 4, true, cbif_gen_tcp_send_2),
    ("gen_tcp", "recv", 2, 4, true, cbif_gen_tcp_recv),
    ("gen_tcp", "recv", 3, 4, true, cbif_gen_tcp_recv),
    ("gen_tcp", "close", 1, 2, true, cbif_prim_socket_nif_close_1),
    (
        "gen_tcp",
        "shutdown",
        2,
        2,
        true,
        cbif_prim_socket_nif_shutdown_2
    ),
    ("gen_udp", "close", 1, 2, true, cbif_prim_socket_nif_close_1),
    ]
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
    use dreamvm_core_heap::ets::EtsRegistry;
    use dreamvm_core_heap::region::RegionOwner;
    use dreamvm_core_word::{HDR_HEAP_BIN, HDR_REFC_BIN};
    use std::time::Duration;

    #[test]
    fn core_inet_loopback_tcp_bind_listen_accept_send_recv_trap_io_and_setopt() {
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
                            (false, ret.into_result().unwrap().raw())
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
            let (cold, l_open) = call_sock(&mut owner, "prim_socket", "nif_open", 4, &|_| {
                vec![
                    RawWord::atom(atoms.intern("inet")),
                    RawWord::atom(atoms.intern("stream")),
                    RawWord::atom(atoms.intern("tcp")),
                    RawWord::NIL,
                ]
            });
            assert!(!cold);
            let l_sock = owner.young[l_open.ptr_index() + 2];

            // setopt nodelay -> true & getopt
            let (cold, so_res) = call_sock(&mut owner, "prim_socket", "nif_setopt", 5, &|ctx| {
                let spec = alloc_tuple2_raw(
                    ctx,
                    RawWord::atom(atoms.intern("tcp")),
                    RawWord::atom(atoms.intern("nodelay")),
                );
                vec![
                    l_sock,
                    RawWord::small(0),
                    RawWord::small(0),
                    spec,
                    RawWord::atom(ATOM_TRUE),
                ]
            });
            assert!(!cold);
            assert_eq!(so_res, RawWord::atom(ATOM_OK));

            let (cold, go_res) = call_sock(&mut owner, "prim_socket", "nif_getopt", 5, &|ctx| {
                let spec = alloc_tuple2_raw(
                    ctx,
                    RawWord::atom(atoms.intern("tcp")),
                    RawWord::atom(atoms.intern("nodelay")),
                );
                vec![
                    l_sock,
                    RawWord::small(0),
                    RawWord::small(0),
                    spec,
                    RawWord::NIL,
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

            // 3. Accept before client connects -> WouldBlock -> TrapIo(0x67D)!
            let (cold, _) = call_sock(&mut owner, "prim_socket", "nif_accept", 2, &|_| {
                vec![l_sock, RawWord::atom(atoms.intern("nowait"))]
            });
            assert!(cold);
            let trap = take_pending_trap_io().expect("expected TrapIo on empty accept");
            assert_eq!(trap.op, CoreIoOp::Accept);
            assert_eq!(trap.interest, CoreIoInterest::Read);

            // 4. Open client & connect to loopback port
            let (cold, c_open) = call_sock(&mut owner, "prim_socket", "nif_open", 4, &|_| {
                vec![
                    RawWord::atom(atoms.intern("inet")),
                    RawWord::atom(atoms.intern("stream")),
                    RawWord::atom(atoms.intern("tcp")),
                    RawWord::NIL,
                ]
            });
            assert!(!cold);
            let c_sock = owner.young[c_open.ptr_index() + 2];

            let (cold, c_res) = call_sock(&mut owner, "prim_socket", "nif_connect", 3, &|ctx| {
                vec![
                    c_sock,
                    make_loopback_map(ctx, port_num),
                    RawWord::atom(atoms.intern("nowait")),
                ]
            });
            if cold {
                let trap_c = take_pending_trap_io().expect("expected Connect TrapIo");
                assert_eq!(trap_c.op, CoreIoOp::Connect);
                assert_eq!(trap_c.interest, CoreIoInterest::Write);
            } else {
                assert_eq!(c_res, RawWord::atom(ATOM_OK));
            }

            // 5. Retry accept until connection completes inline
            let mut acc_sock = RawWord::NIL;
            for _ in 0..50 {
                let (c, r) = call_sock(&mut owner, "prim_socket", "nif_accept", 2, &|_| {
                    vec![l_sock, RawWord::atom(atoms.intern("nowait"))]
                });
                if c {
                    let _ = take_pending_trap_io();
                    std::thread::sleep(Duration::from_millis(2));
                    continue;
                }
                acc_sock = owner.young[r.ptr_index() + 2];
                break;
            }
            assert_ne!(acc_sock, RawWord::NIL);

            // 6. Recv on empty accepted socket -> WouldBlock -> TrapIo(0x67D)
            let (cold, _) = call_sock(&mut owner, "prim_socket", "nif_recv", 4, &|_| {
                vec![
                    acc_sock,
                    RawWord::small(0),
                    RawWord::small(0),
                    RawWord::atom(atoms.intern("nowait")),
                ]
            });
            assert!(cold);
            let trap_r = take_pending_trap_io().expect("expected Recv TrapIo");
            assert_eq!(trap_r.op, CoreIoOp::Recv);
            assert_eq!(trap_r.interest, CoreIoInterest::Read);

            // 7. Send <= 64B (HeapBin) and > 64B (RefcBin)
            let small_msg = b"hello-heap";
            let (cold, sr1) = call_sock(&mut owner, "prim_socket", "nif_send", 4, &|ctx| {
                let d = alloc_binary_raw(&mut ctx.heap, small_msg);
                vec![
                    c_sock,
                    d,
                    RawWord::small(0),
                    RawWord::atom(atoms.intern("nowait")),
                ]
            });
            assert!(!cold);
            assert_eq!(sr1, RawWord::atom(ATOM_OK));

            let mut got_small = RawWord::NIL;
            for _ in 0..50 {
                let (c, r) = call_sock(&mut owner, "prim_socket", "nif_recv", 4, &|_| {
                    vec![
                        acc_sock,
                        RawWord::small(10),
                        RawWord::small(0),
                        RawWord::atom(atoms.intern("nowait")),
                    ]
                });
                if c {
                    let _ = take_pending_trap_io();
                    std::thread::sleep(Duration::from_millis(2));
                    continue;
                }
                got_small = owner.young[r.ptr_index() + 2];
                break;
            }
            assert_eq!(
                owner.young[got_small.ptr_index()].0 & HDR_SUBTAG_MASK,
                HDR_HEAP_BIN
            );

            let big_msg = vec![0x5A_u8; 160];
            let (cold, sr2) = call_sock(&mut owner, "prim_socket", "nif_send", 4, &|ctx| {
                let d = alloc_binary_raw(&mut ctx.heap, &big_msg);
                vec![
                    c_sock,
                    d,
                    RawWord::small(0),
                    RawWord::atom(atoms.intern("nowait")),
                ]
            });
            assert!(!cold);
            assert_eq!(sr2, RawWord::atom(ATOM_OK));

            let mut got_big = RawWord::NIL;
            for _ in 0..50 {
                let (c, r) = call_sock(&mut owner, "prim_socket", "nif_recv", 4, &|_| {
                    vec![
                        acc_sock,
                        RawWord::small(160),
                        RawWord::small(0),
                        RawWord::atom(atoms.intern("nowait")),
                    ]
                });
                if c {
                    let _ = take_pending_trap_io();
                    std::thread::sleep(Duration::from_millis(2));
                    continue;
                }
                got_big = owner.young[r.ptr_index() + 2];
                break;
            }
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
                let proto = env.ctx.brand_raw(RawWord::atom(atoms.intern("udp")));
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
                let proto = env.ctx.brand_raw(RawWord::atom(atoms.intern("udp")));
                let opts = alloc_map_from_raw_pairs(env.ctx, &[]);
                let opts_v = env.ctx.brand_raw(opts);
                let val = cbif_prim_socket_nif_open_4(&mut env, &[dom, typ, proto, opts_v])
                    .into_result()
                    .unwrap()
                    .raw();
                let tup = read_tuple(&env.ctx.heap, val).unwrap();
                tup[0] == RawWord::atom(atoms.intern("error"))
                    && tup[1] == RawWord::atom(atoms.intern("eacces"))
            })
            .unwrap();
        assert!(denied_b);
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
                let proto = env.ctx.brand_raw(RawWord::atom(atoms.intern("tcp")));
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
                let tup = read_tuple(&env.ctx.heap, opened.raw()).unwrap();
                assert_eq!(tup[0], RawWord::atom(ATOM_OK));
                let id = extract_socket_handle(env.ctx, &atoms, tup[1]).expect("handle");
                let res = reg.get_socket(id).expect("socket");
                assert!(
                    res.otp_opts.lock().unwrap().debug,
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
                let outer = read_tuple(&env.ctx.heap, range_ret.raw()).unwrap();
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
                let missing_dom_tup = read_tuple(&env.ctx.heap, missing_dom.raw()).unwrap();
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
                let missing_type_tup = read_tuple(&env.ctx.heap, missing_type.raw()).unwrap();
                assert_eq!(missing_type_tup[0], RawWord::atom(atoms.intern("invalid")));
                assert_eq!(missing_type_tup[1], RawWord::atom(atoms.intern("type")));

                // open_2(-1, #{domain => inet, type => stream, dup => false, debug => true})
                // rejects -1 with {error, ebadf} (never UB).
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
                    .expect("ebadf tuple");
                let neg_tup = read_tuple(&env.ctx.heap, neg_ret.raw()).unwrap();
                assert_eq!(neg_tup[0], RawWord::atom(atoms.intern("error")));
                assert_eq!(neg_tup[1], RawWord::atom(atoms.intern("ebadf")));

                // Non-EBADF duplication errors (such as EMFILE or ENFILE) must be
                // returned immediately rather than masked behind missing domain/type.
                for (errno, expected_atom) in [(libc::EMFILE, "emfile"), (libc::ENFILE, "enfile")] {
                    let dup_err = nif_open_2_with_dup(&mut env, &[neg_v, empty_opts], |_| {
                        Err(std::io::Error::from_raw_os_error(errno))
                    })
                    .into_result()
                    .expect("non-ebadf duplication error tuple");
                    let dup_tup = read_tuple(&env.ctx.heap, dup_err.raw()).unwrap();
                    assert_eq!(dup_tup[0], RawWord::atom(atoms.intern("error")));
                    assert_eq!(dup_tup[1], RawWord::atom(atoms.intern(expected_atom)));
                }

                // open_2 with dup => false on a live socket queries SO_DOMAIN/SO_TYPE
                // from the owned duplicate (no domain/type opts needed), stores debug => true,
                // and closing it leaves the caller's socket open.
                let nodup_opts = alloc_map_from_raw_pairs(
                    env.ctx,
                    &[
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
                let nodup_v = env.ctx.brand_raw(nodup_opts);
                let orig_fd = res.raw_fd();
                let fd_v = env.ctx.brand_raw(RawWord::small(i64::from(orig_fd)));
                let adopted = cbif_prim_socket_nif_open_2(&mut env, &[fd_v, nodup_v])
                    .into_result()
                    .expect("adopt open fd");
                let adopted_tup = read_tuple(&env.ctx.heap, adopted.raw()).unwrap();
                assert_eq!(adopted_tup[0], RawWord::atom(ATOM_OK));
                let adopted_id =
                    extract_socket_handle(env.ctx, &atoms, adopted_tup[1]).expect("adopted handle");
                let adopted_res = reg.get_socket(adopted_id).expect("adopted res");
                assert_ne!(
                    adopted_res.raw_fd(),
                    orig_fd,
                    "adopted socket must own a distinct F_DUPFD_CLOEXEC duplicate"
                );
                assert!(
                    adopted_res.otp_opts.lock().unwrap().debug,
                    "open_2 must store debug => true"
                );
                assert!(adopted_res.close_socket());
                // Original socket fd must remain valid after closing the adopted handle.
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
                let proto = env.ctx.brand_raw(RawWord::atom(atoms.intern("tcp")));
                let empty_map = alloc_map_from_raw_pairs(env.ctx, &[]);
                let empty_opts = env.ctx.brand_raw(empty_map);
                let opened = cbif_prim_socket_nif_open_4(&mut env, &[dom, typ, proto, empty_opts])
                    .into_result()
                    .expect("open");
                let sock_w = read_tuple(&env.ctx.heap, opened.raw()).unwrap()[1];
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
                    reg.get_socket(id)
                        .unwrap()
                        .read_state
                        .load(Ordering::Acquire)
                        & ESOCK_STATE_BOUND,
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
                let closed_w = read_tuple(&env.ctx.heap, closed_opened.raw()).unwrap()[1];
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
                assert_eq!(b2.raw(), RawWord::atom(ATOM_OK));

                let big = RawWord::small(1i64 << 40);
                let big_v = env.ctx.brand_raw(big);
                let l_big = cbif_prim_socket_nif_listen_2(&mut env, &[sock_v, big_v])
                    .into_result()
                    .expect("integer_range");
                let l_outer = read_tuple(&env.ctx.heap, l_big.raw()).unwrap();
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
                let ld_tup = read_tuple(&env.ctx.heap, l_denied.raw()).unwrap();
                assert_eq!(ld_tup[0], RawWord::atom(atoms.intern("error")));
                assert_eq!(ld_tup[1], RawWord::atom(atoms.intern("eacces")));

                // Under HostUnrestricted, backlog 0 succeeds cleanly.
                reg.set_net_policy(CoreNetPolicy::HostUnrestricted);
                let l_zero = cbif_prim_socket_nif_listen_2(&mut env, &[sock_v, zero_v])
                    .into_result()
                    .expect("listen(0)");
                assert_eq!(l_zero.raw(), RawWord::atom(ATOM_OK));

                // Closed sockets still validate the socket handle and backlog
                // integer range before projecting `{error, closed}` (matching OTP).
                let l_closed_big = cbif_prim_socket_nif_listen_2(&mut env, &[closed_v, big_v])
                    .into_result()
                    .expect("closed socket integer_range");
                let lc_outer = read_tuple(&env.ctx.heap, l_closed_big.raw()).unwrap();
                assert_eq!(lc_outer[0], RawWord::atom(atoms.intern("invalid")));
                let lc_inner = read_tuple(&env.ctx.heap, lc_outer[1]).unwrap();
                assert_eq!(lc_inner[0], RawWord::atom(atoms.intern("integer_range")));
                assert_eq!(lc_inner[1], big);

                let l_closed_ok = cbif_prim_socket_nif_listen_2(&mut env, &[closed_v, zero_v])
                    .into_result()
                    .expect("closed socket valid backlog");
                let lco_tup = read_tuple(&env.ctx.heap, l_closed_ok.raw()).unwrap();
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
    fn handle_socket_would_block_stashes_trap_io_only_on_cold_outcome() {
        let atoms = AtomTable::with_bootstrap();
        let ets = EtsRegistry::new();
        let reg = Arc::new(CoreSocketRegistry::new());
        let sub: Arc<dyn core::any::Any + Send + Sync> = reg.clone();
        let sock = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP)).unwrap();
        let cold = reg.insert_socket(sock, libc::AF_INET, libc::SOCK_STREAM, 0, RawWord::small(1));
        let id = cold.id();
        let res = reg.get_socket(id).unwrap();

        let _ = take_pending_trap_io();
        let mut owner = RegionOwner::with_capacity(1024, 128);
        owner
            .with_bif_ctx(|ctx| {
                ctx.set_subsystems(None, Some(Arc::clone(&sub)));
                let mut env = CoreBifEnv::with_defaults(ctx, RawWord::small(1), &atoms, &ets);

                // Select-ref path returns `select` and must NOT stash a cold TrapIo descriptor.
                let sel_ret = handle_socket_would_block(
                    &mut env,
                    &res,
                    id,
                    CoreIoOp::Recv,
                    CoreIoInterest::Read,
                    16,
                    Some(42),
                );
                assert!(!sel_ret.is_cold_outcome());
                assert!(
                    take_pending_trap_io().is_none(),
                    "select return must not leave a stale CoreTrapIoDescriptor in TLS"
                );

                // Cold path (`select_ref == None`) returns `cold_outcome` and stashes descriptor.
                let cold_ret = handle_socket_would_block(
                    &mut env,
                    &res,
                    id,
                    CoreIoOp::Recv,
                    CoreIoInterest::Read,
                    16,
                    None,
                );
                assert!(cold_ret.is_cold_outcome());
                let trap = take_pending_trap_io().expect("cold return must stash descriptor");
                assert_eq!(trap.op, CoreIoOp::Recv);
                assert_eq!(trap.select_ref, None);

                // Closed socket select path returns `{error, closed}` and must NOT stash descriptor.
                res.close_socket();
                let closed_ret = handle_socket_would_block(
                    &mut env,
                    &res,
                    id,
                    CoreIoOp::Recv,
                    CoreIoInterest::Read,
                    16,
                    Some(99),
                );
                assert!(!closed_ret.is_cold_outcome());
                assert!(take_pending_trap_io().is_none());
            })
            .unwrap();
    }
}
