#![forbid(unsafe_code)]

//! Next-Gen `dreamvm-core-bif` host for OTP `prim_socket`, `prim_net`, `inet`, `gen_tcp`,
//! and `gen_udp` (`#![forbid(unsafe_code)]`).
//!
//! Re-hosts the modern and classic socket/network BIF surfaces directly onto
//! [`BifCtx<'call>`], [`CoreBifEnv`], [`BifRet<'call>`], and [`SharedColdResourceTable`] with:
//! - Synchronous nonblocking `socket2` fast paths writing `{ok, ...}` / `ok` / `{error, Posix}`
//!   and `<= 64 B` `HeapBin` / `> 64 B` zero-copy `RefcBin` straight into `BifCtx<'call>`,
//! - `WouldBlock` cold trap seam stashing [`CoreTrapIoDescriptor`] (fd, handle, interest,
//!   timeout_ms, op) and returning [`CompatOutcome::cold_bif_ret()`] (`0x67D` in `%rax`),
//! - Two-word `HDR_COLD_HANDLE` socket handles with lock-free drop-outside-mutex cleanup and
//!   explicit per-instance [`CoreSocketCounters`] (never global `OriginAlloc::live_bytes()`),
//! - Explicit `TAG_OVERFLOW`, `HDR_BIG_INT`, and `MAX_*` `SystemLimit` guards before `Vec` allocs.

use std::cell::RefCell;
use std::ffi::CString;
use std::io::{self, Read};
use std::net::{Ipv4Addr, Ipv6Addr, Shutdown, SocketAddr, SocketAddrV4, SocketAddrV6};
use std::os::fd::{AsFd, AsRawFd};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, RwLock};

use dreamvm_core_bif::compat_v1_shim::CompatOutcome;
use dreamvm_core_bif::{
    BifCtx, BifErr, BifRet, BifVal, CoreBifEntry, CoreBifEnv, CoreBifRegistration,
};
use dreamvm_core_heap::bigint::{from_i64, from_u64, to_i64_in_heap};
use dreamvm_core_heap::binary::{alloc_binary_raw, read_binary};
use dreamvm_core_heap::cold_resources::{
    ColdHandleId, SharedColdResourceTable, alloc_cold_handle_in_heap, read_cold_handle_in_heap,
};
use dreamvm_core_heap::flatmap::alloc_flatmap_pairs_raw;
use dreamvm_core_heap::region::{HeapMut, TurnRead};
use dreamvm_core_heap::term_cmp::collect_map_pairs;
use dreamvm_core_word::{
    ATOM_FALSE, ATOM_OK, ATOM_TRUE, AtomTable, HDR_BIG_INT, HDR_LOCAL_REF, HDR_SUBTAG_MASK,
    HDR_TUPLE, NIL_RAW, RawWord, SMALL_MAX, SMALL_MIN, TAG_BOXED, TAG_CONS, TAG_MASK, TAG_OVERFLOW,
    TAG_SMALL, TAG_TUPLE,
};
use socket2::{Domain, Protocol, SockAddr, Socket, Type};

use crate::net_nif::{
    AddrInfoOwned, SelectedIfNamesHost, SelectedIfaddr, SelectedIfaddrsHost, SockAddrOwned,
    eai_reason, getaddrinfo_blocking, host_if_index2name, host_if_name2index, hostname_bytes,
    inet_drv_getservbyname, inet_drv_getservbyport, selected_getifaddrs_host,
    selected_if_names_host,
};
use crate::raw_sockopt::{raw_getsockopt_into, raw_setsockopt, write_linger_ordinal};
use crate::socket_nif::capability::supported_protocols;
use crate::socket_nif::errno::{errno_name, io_reason};
use crate::socket_nif::option_tables::{
    OptAccess, OptShape, find_plain_option, supported_option_names,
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
/// returns `WouldBlock` and the entrypoint returns `CompatOutcome::cold_bif_ret()` (`0x67D`).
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
static CUSTOM_SOCKET_REGISTRY: RwLock<Option<Arc<CoreSocketRegistry>>> = RwLock::new(None);

fn stash_pending_trap_io(desc: CoreTrapIoDescriptor) {
    PENDING_TRAP_IO.with(|cell| {
        *cell.borrow_mut() = Some(desc);
    });
}

/// Takes any pending [`CoreTrapIoDescriptor`] stashed by the last `0x67D` cold return.
#[must_use]
pub fn take_pending_trap_io() -> Option<CoreTrapIoDescriptor> {
    PENDING_TRAP_IO.with(|cell| cell.borrow_mut().take())
}

/// Installs or clears the thread-local and process-wide custom [`CoreSocketRegistry`].
pub fn set_current_core_socket_registry(
    registry: Option<Arc<CoreSocketRegistry>>,
) -> Option<Arc<CoreSocketRegistry>> {
    let prev_tls = THREAD_SOCKET_REGISTRY
        .with(|cell| core::mem::replace(&mut *cell.borrow_mut(), registry.clone()));
    let prev_global = {
        let mut guard = CUSTOM_SOCKET_REGISTRY
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        core::mem::replace(&mut *guard, registry)
    };
    prev_tls.or(prev_global)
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

/// Returns the active [`CoreSocketRegistry`] for the current thread or process.
#[must_use]
pub fn current_core_socket_registry() -> Arc<CoreSocketRegistry> {
    if let Some(tls) = THREAD_SOCKET_REGISTRY.with(|cell| cell.borrow().clone()) {
        return tls;
    }
    if let Some(custom) = CUSTOM_SOCKET_REGISTRY
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
    {
        return custom;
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

/// Safe nonblocking `socket2::Socket` wrapper stored in [`SharedColdResourceTable`].
pub struct CoreSocketResource {
    inner: Mutex<Option<Socket>>,
    domain: i32,
    socktype: i32,
    protocol: i32,
    raw_fd: i32,
    closed: AtomicBool,
    listening: AtomicBool,
    /// Per-socket counters.
    pub counters: CoreSocketCounters,
}

impl CoreSocketResource {
    fn new(sock: Socket, domain: i32, socktype: i32, protocol: i32) -> Self {
        let raw_fd = sock.as_raw_fd();
        let _ = sock.set_nonblocking(true);
        Self {
            inner: Mutex::new(Some(sock)),
            domain,
            socktype,
            protocol,
            raw_fd,
            closed: AtomicBool::new(false),
            listening: AtomicBool::new(false),
            counters: CoreSocketCounters::default(),
        }
    }

    /// Returns the OS file descriptor assigned when opened.
    #[must_use]
    pub fn raw_fd(&self) -> i32 {
        self.raw_fd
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

    /// Closes and drops the underlying `socket2::Socket` strictly outside the mutex guard (Guardrail #11).
    pub fn close_socket(&self) -> bool {
        let taken = {
            let mut guard = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            self.closed.store(true, Ordering::Release);
            guard.take()
        };
        let was_open = taken.is_some();
        drop(taken);
        was_open
    }
}

impl Drop for CoreSocketResource {
    fn drop(&mut self) {
        let taken = self
            .inner
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        drop(taken);
    }
}

/// Next-Gen socket handle registry backed by [`SharedColdResourceTable`].
pub struct CoreSocketRegistry {
    table: SharedColdResourceTable,
    open_count: AtomicU64,
    total_opened: AtomicU64,
}

impl CoreSocketRegistry {
    /// Creates an empty [`CoreSocketRegistry`].
    #[must_use]
    pub fn new() -> Self {
        Self {
            table: SharedColdResourceTable::new(),
            open_count: AtomicU64::new(0),
            total_opened: AtomicU64::new(0),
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
    ) -> ColdHandleId {
        let res = Arc::new(CoreSocketResource::new(sock, domain, socktype, protocol));
        let (id, _arc) = self.table.alloc_resource_arc(res, None);
        self.open_count.fetch_add(1, Ordering::Relaxed);
        self.total_opened.fetch_add(1, Ordering::Relaxed);
        id
    }

    fn get_socket(&self, id: ColdHandleId) -> Option<Arc<CoreSocketResource>> {
        self.table
            .get_resource_arc::<CoreSocketResource>(id.slot_idx, id.generation)
            .map(|r| Arc::clone(r.as_arc()))
    }

    fn retire_socket(&self, id: ColdHandleId) -> bool {
        if let Some(arc) = self.get_socket(id) {
            arc.close_socket();
        }
        let retired = self.table.retire_handle(id);
        if retired {
            let _ = self
                .open_count
                .try_update(Ordering::Relaxed, Ordering::Relaxed, |v| {
                    Some(v.saturating_sub(1))
                });
        }
        self.table.drain_finalizers();
        retired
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
    let mut out = Vec::new();
    let mut stack = Vec::with_capacity(16);
    stack.push((root, 0usize));
    let mut elems = 0usize;

    while let Some((w, depth)) = stack.pop() {
        if depth > MAX_INET_TERM_DEPTH || elems > MAX_INET_LIST_ELEMS {
            return Err(BifErr::SystemLimit);
        }
        elems += 1;
        if w.0 == NIL_RAW {
            continue;
        }
        if is_immediate_word(w) {
            if let Some(n) = w.as_small()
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
        if (w.0 & TAG_MASK) == TAG_CONS {
            let (hd, tl) = ctx.as_cons(ctx.brand_raw(w)).ok_or(BifErr::BadArg)?;
            stack.push((tl.raw(), depth + 1));
            stack.push((hd.raw(), depth + 1));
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
    let mut list = RawWord::NIL;
    for &item in elems.iter().rev() {
        let h = ctx.brand_raw(item);
        let t = ctx.brand_raw(list);
        list = ctx.cons(h, t).raw();
    }
    list
}

fn alloc_charlist(ctx: &mut BifCtx<'_>, bytes: &[u8]) -> Result<RawWord, BifErr> {
    if bytes.len() > MAX_INET_LIST_ELEMS {
        return Err(BifErr::SystemLimit);
    }
    let mut list = RawWord::NIL;
    for &b in bytes.iter().rev() {
        let c = ctx.brand_raw(RawWord::small(i64::from(b)));
        let t = ctx.brand_raw(list);
        list = ctx.cons(c, t).raw();
    }
    Ok(list)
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
    // Also accept `{socket, SRef}` or `$socket` / `{inet, Port}` wrapped tuples if passed.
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
    }
    Err(BifErr::BadArg)
}

fn resolve_socket_resource(
    ctx: &BifCtx<'_>,
    atoms: &AtomTable,
    w: RawWord,
) -> Result<(ColdHandleId, Arc<CoreSocketResource>), BifErr> {
    let id = extract_socket_handle(ctx, atoms, w)?;
    let reg = current_core_socket_registry();
    let res = reg.get_socket(id).ok_or(BifErr::BadArg)?;
    Ok((id, res))
}

fn alloc_socket_handle_word(ctx: &mut BifCtx<'_>, id: ColdHandleId) -> RawWord {
    alloc_cold_handle_in_heap(&mut ctx.heap, id)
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

        let fam = family_w
            .and_then(|f| atom_name_owned(atoms, f))
            .ok_or(BifErr::BadArg)?;
        match fam.as_str() {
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
                if let Some(sa) = crate::raw_sockopt::sendto_local_address(&bytes) {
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
    if let Some(unix) = sa.as_unix()
        && let Some(path) = unix.as_pathname()
    {
        use std::os::unix::ffi::OsStrExt;
        let bytes = path.as_os_str().as_bytes();
        let path_w = alloc_binary_raw(&mut ctx.heap, bytes);
        let pairs = [
            (
                RawWord::atom(atoms.intern("family")),
                RawWord::atom(atoms.intern("local")),
            ),
            (RawWord::atom(atoms.intern("path")), path_w),
        ];
        return alloc_map_from_raw_pairs(ctx, &pairs);
    }
    let pairs = [(
        RawWord::atom(atoms.intern("family")),
        RawWord::atom(atoms.intern("unspec")),
    )];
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
    let [_cmd] = args else {
        return BifRet::err(BifErr::BadArity);
    };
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

/// `prim_socket:nif_open/4` (`(Domain, Type, Protocol, Opts) -> {ok, SRef} | {error, Reason}`)
pub fn cbif_prim_socket_nif_open_4<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [dom_v, typ_v, proto_v, _opts_v] = args else {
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

    match Socket::new(domain, socktype, proto) {
        Ok(sock) => {
            let reg = current_core_socket_registry();
            let id = reg.insert_socket(sock, dom_raw, typ_raw, proto_raw);
            let h = alloc_socket_handle_word(env.ctx, id);
            alloc_ok_tuple(env.ctx, h)
        }
        Err(e) => alloc_io_error(env.ctx, env.atoms, &e),
    }
}

/// `prim_socket:nif_open/2` (`(FD, Opts)`)
pub fn cbif_prim_socket_nif_open_2<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [_fd_v, _opts_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    // Adopting raw integer fds without unsafe FromRawFd is declined in `#![forbid(unsafe_code)]`.
    alloc_error_atom(env.ctx, env.atoms, "enotsup")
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
        Err(e) => return BifRet::err(e),
    };
    let sa = match decode_sockaddr(env.ctx, env.atoms, addr_v.raw()) {
        Ok(s) => s,
        Err(e) => return BifRet::err(e),
    };
    let guard = res
        .inner
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(sock) = guard.as_ref() else {
        return alloc_error_atom(env.ctx, env.atoms, "closed");
    };
    match sock.bind(&sa) {
        Ok(()) => BifRet::ok(env.ctx.brand_raw(RawWord::atom(ATOM_OK))),
        Err(e) => alloc_io_error(env.ctx, env.atoms, &e),
    }
}

/// `prim_socket:nif_bind/3`
pub fn cbif_prim_socket_nif_bind_3<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [sock_v, addrs_v, _action_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let mut cur = addrs_v.raw();
    let Some((hd, _)) = env.ctx.as_cons(env.ctx.brand_raw(cur)) else {
        return alloc_error_atom(env.ctx, env.atoms, "einval");
    };
    cur = hd.raw();
    cbif_prim_socket_nif_bind_2(env, &[*sock_v, env.ctx.brand_raw(cur)])
}

/// `prim_socket:nif_listen/2` (`(SRef, Backlog) -> ok | {error, Reason}`)
pub fn cbif_prim_socket_nif_listen_2<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [sock_v, backlog_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let (_id, res) = match resolve_socket_resource(env.ctx, env.atoms, sock_v.raw()) {
        Ok(p) => p,
        Err(e) => return BifRet::err(e),
    };
    let Some(backlog_i) = read_int_i64(&env.ctx.heap, backlog_v.raw()) else {
        return BifRet::err(BifErr::BadArg);
    };
    let backlog = backlog_i.clamp(1, i64::from(i32::MAX)) as i32;
    let guard = res
        .inner
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(sock) = guard.as_ref() else {
        return alloc_error_atom(env.ctx, env.atoms, "closed");
    };
    match sock.listen(backlog) {
        Ok(()) => {
            res.listening.store(true, Ordering::Release);
            BifRet::ok(env.ctx.brand_raw(RawWord::atom(ATOM_OK)))
        }
        Err(e) => alloc_io_error(env.ctx, env.atoms, &e),
    }
}

/// `prim_socket:nif_accept/2` (`(ListenSRef, RefOrNowait) -> {ok, ConnSRef} | TrapIo(0x67D) | {error, Reason}`)
pub fn cbif_prim_socket_nif_accept_2<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [sock_v, ref_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let (id, res) = match resolve_socket_resource(env.ctx, env.atoms, sock_v.raw()) {
        Ok(p) => p,
        Err(e) => return BifRet::err(e),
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
            let reg = current_core_socket_registry();
            let child_id = reg.insert_socket(conn_sock, res.domain, res.socktype, res.protocol);
            let h = alloc_socket_handle_word(env.ctx, child_id);
            alloc_ok_tuple(env.ctx, h)
        }
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
            stash_pending_trap_io(CoreTrapIoDescriptor {
                op: CoreIoOp::Accept,
                raw_fd: res.raw_fd,
                handle: (id.slot_idx, id.generation),
                interest: CoreIoInterest::Read,
                timeout_ms: None,
                requested_len: 0,
                select_ref,
            });
            CompatOutcome::cold_bif_ret()
        }
        Err(e) => alloc_io_error(env.ctx, env.atoms, &e),
    }
}

/// `prim_socket:nif_connect/3` (`(SRef, SockAddr, Ref) -> ok | TrapIo(0x67D) | {error, Reason}`)
pub fn cbif_prim_socket_nif_connect_3<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [sock_v, addr_v, ref_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let (id, res) = match resolve_socket_resource(env.ctx, env.atoms, sock_v.raw()) {
        Ok(p) => p,
        Err(e) => return BifRet::err(e),
    };
    let sa = match decode_sockaddr(env.ctx, env.atoms, addr_v.raw()) {
        Ok(s) => s,
        Err(e) => return BifRet::err(e),
    };
    let select_ref = parse_select_ref_id(&env.ctx.heap, ref_v.raw());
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
        Ok(()) => BifRet::ok(env.ctx.brand_raw(RawWord::atom(ATOM_OK))),
        Err(e)
            if e.kind() == io::ErrorKind::WouldBlock
                || e.raw_os_error() == Some(libc::EINPROGRESS) =>
        {
            stash_pending_trap_io(CoreTrapIoDescriptor {
                op: CoreIoOp::Connect,
                raw_fd: res.raw_fd,
                handle: (id.slot_idx, id.generation),
                interest: CoreIoInterest::Write,
                timeout_ms: None,
                requested_len: 0,
                select_ref,
            });
            CompatOutcome::cold_bif_ret()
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
        Err(e) => return BifRet::err(e),
    };
    let guard = res
        .inner
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(sock) = guard.as_ref() else {
        return alloc_error_atom(env.ctx, env.atoms, "closed");
    };
    match sock.take_error() {
        Ok(None) => BifRet::ok(env.ctx.brand_raw(RawWord::atom(ATOM_OK))),
        Ok(Some(e)) => alloc_io_error(env.ctx, env.atoms, &e),
        Err(e) => alloc_io_error(env.ctx, env.atoms, &e),
    }
}

/// `prim_socket:nif_send/4` (`(SRef, Data, Flags, Ref) -> ok | {ok, Rest} | TrapIo(0x67D) | {error, Reason}`)
pub fn cbif_prim_socket_nif_send_4<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [sock_v, data_v, _flags_v, ref_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let (id, res) = match resolve_socket_resource(env.ctx, env.atoms, sock_v.raw()) {
        Ok(p) => p,
        Err(e) => return BifRet::err(e),
    };
    let data = match read_iodata(env.ctx, data_v.raw(), MAX_INET_IO_BYTES) {
        Ok(d) => d,
        Err(e) => return BifRet::err(e),
    };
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
        sock.send(&data)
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
            let rest = data.get(n..).unwrap_or(&[]);
            let rest_bin = alloc_binary_raw(&mut env.ctx.heap, rest);
            alloc_ok_tuple(env.ctx, rest_bin)
        }
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
            stash_pending_trap_io(CoreTrapIoDescriptor {
                op: CoreIoOp::Send,
                raw_fd: res.raw_fd,
                handle: (id.slot_idx, id.generation),
                interest: CoreIoInterest::Write,
                timeout_ms: None,
                requested_len: data.len(),
                select_ref,
            });
            CompatOutcome::cold_bif_ret()
        }
        Err(e) => alloc_io_error(env.ctx, env.atoms, &e),
    }
}

/// `prim_socket:nif_sendv/3` (`(SRef, IOV, Ref)`)
pub fn cbif_prim_socket_nif_sendv_3<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [sock_v, iov_v, ref_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let flags_w = env.ctx.brand_raw(RawWord::NIL);
    cbif_prim_socket_nif_send_4(env, &[*sock_v, *iov_v, flags_w, *ref_v])
}

/// `prim_socket:nif_sendto/5` (`(SRef, Data, DestAddr, Flags, Ref)`)
pub fn cbif_prim_socket_nif_sendto_5<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [sock_v, data_v, dest_v, _flags_v, ref_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let (id, res) = match resolve_socket_resource(env.ctx, env.atoms, sock_v.raw()) {
        Ok(p) => p,
        Err(e) => return BifRet::err(e),
    };
    let data = match read_iodata(env.ctx, data_v.raw(), MAX_INET_IO_BYTES) {
        Ok(d) => d,
        Err(e) => return BifRet::err(e),
    };
    let sa = match decode_sockaddr(env.ctx, env.atoms, dest_v.raw()) {
        Ok(s) => s,
        Err(e) => return BifRet::err(e),
    };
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
        sock.send_to(&data, &sa)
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
            let rest = data.get(n..).unwrap_or(&[]);
            let rest_bin = alloc_binary_raw(&mut env.ctx.heap, rest);
            alloc_ok_tuple(env.ctx, rest_bin)
        }
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
            stash_pending_trap_io(CoreTrapIoDescriptor {
                op: CoreIoOp::SendTo,
                raw_fd: res.raw_fd,
                handle: (id.slot_idx, id.generation),
                interest: CoreIoInterest::Write,
                timeout_ms: None,
                requested_len: data.len(),
                select_ref,
            });
            CompatOutcome::cold_bif_ret()
        }
        Err(e) => alloc_io_error(env.ctx, env.atoms, &e),
    }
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
    let mut iov_w = None;
    let mut addr_w = None;
    for (k, v) in pairs {
        if k.0 == k_iov.0 {
            iov_w = Some(v);
        } else if k.0 == k_addr.0 {
            addr_w = Some(v);
        }
    }
    let Some(iov_raw) = iov_w else {
        return BifRet::err(BifErr::BadArg);
    };
    let iov_b = env.ctx.brand_raw(iov_raw);
    if let Some(addr_raw) = addr_w {
        let addr_b = env.ctx.brand_raw(addr_raw);
        cbif_prim_socket_nif_sendto_5(env, &[*sock_v, iov_b, addr_b, *flags_v, *ref_v])
    } else {
        cbif_prim_socket_nif_send_4(env, &[*sock_v, iov_b, *flags_v, *ref_v])
    }
}

/// `prim_socket:nif_sendmmsg/4`
pub fn cbif_prim_socket_nif_sendmmsg_4<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [_sock_v, _msgs_v, _flags_v, _ref_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    alloc_error_atom(env.ctx, env.atoms, "enotsup")
}

/// `prim_socket:nif_recv/4` (`(SRef, Length, Flags, Ref) -> {ok, Bin} | TrapIo(0x67D) | {error, Reason}`)
pub fn cbif_prim_socket_nif_recv_4<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [sock_v, len_v, _flags_v, ref_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let (id, res) = match resolve_socket_resource(env.ctx, env.atoms, sock_v.raw()) {
        Ok(p) => p,
        Err(e) => return BifRet::err(e),
    };
    let req_len = match read_int_usize_nonneg(&env.ctx.heap, len_v.raw(), MAX_INET_IO_BYTES) {
        Ok(l) => l,
        Err(e) => return BifRet::err(e),
    };
    let cap = if req_len == 0 {
        DEFAULT_RECV_CHUNK_BYTES
    } else {
        req_len
    };
    let select_ref = parse_select_ref_id(&env.ctx.heap, ref_v.raw());
    res.counters.read_tries.fetch_add(1, Ordering::Relaxed);

    let mut buf = vec![0u8; cap];
    let recv_res = {
        let guard = res
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(sock) = guard.as_ref() else {
            return alloc_error_atom(env.ctx, env.atoms, "closed");
        };
        sock.as_fd();
        let mut s_ref = sock;
        s_ref.read(&mut buf)
    };
    match recv_res {
        Ok(0) => alloc_error_atom(env.ctx, env.atoms, "closed"),
        Ok(n) => {
            res.counters
                .read_bytes
                .fetch_add(n as u64, Ordering::Relaxed);
            res.counters.read_packets.fetch_add(1, Ordering::Relaxed);
            let got = buf.get(..n).unwrap_or(&[]);
            let bin = alloc_binary_raw(&mut env.ctx.heap, got);
            alloc_ok_tuple(env.ctx, bin)
        }
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
            stash_pending_trap_io(CoreTrapIoDescriptor {
                op: CoreIoOp::Recv,
                raw_fd: res.raw_fd,
                handle: (id.slot_idx, id.generation),
                interest: CoreIoInterest::Read,
                timeout_ms: None,
                requested_len: req_len,
                select_ref,
            });
            CompatOutcome::cold_bif_ret()
        }
        Err(e) => alloc_io_error(env.ctx, env.atoms, &e),
    }
}

/// Safe `recvfrom` via `nix::sys::socket::recvfrom::<nix::sys::socket::SockaddrStorage>` (0 `unsafe`!).
pub fn cbif_prim_socket_nif_recvfrom_safe_4<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [sock_v, len_v, _flags_v, ref_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let (id, res) = match resolve_socket_resource(env.ctx, env.atoms, sock_v.raw()) {
        Ok(p) => p,
        Err(e) => return BifRet::err(e),
    };
    let req_len = match read_int_usize_nonneg(&env.ctx.heap, len_v.raw(), MAX_INET_IO_BYTES) {
        Ok(l) => l,
        Err(e) => return BifRet::err(e),
    };
    let cap = if req_len == 0 {
        DEFAULT_RECV_CHUNK_BYTES
    } else {
        req_len
    };
    let select_ref = parse_select_ref_id(&env.ctx.heap, ref_v.raw());
    res.counters.read_tries.fetch_add(1, Ordering::Relaxed);

    let mut buf = vec![0u8; cap];
    let recv_res = {
        let guard = res
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(sock) = guard.as_ref() else {
            return alloc_error_atom(env.ctx, env.atoms, "closed");
        };
        nix::sys::socket::recvfrom::<nix::sys::socket::SockaddrStorage>(sock.as_raw_fd(), &mut buf)
    };
    match recv_res {
        Ok((n, src_opt)) => {
            res.counters
                .read_bytes
                .fetch_add(n as u64, Ordering::Relaxed);
            res.counters.read_packets.fetch_add(1, Ordering::Relaxed);
            let got = buf.get(..n).unwrap_or(&[]);
            let bin = alloc_binary_raw(&mut env.ctx.heap, got);
            let src_w = match src_opt {
                Some(storage) => {
                    if let Some(v4) = storage.as_sockaddr_in() {
                        let ip = v4.ip();
                        let sa = SockAddr::from(SocketAddrV4::new(ip, v4.port()));
                        encode_sockaddr(env.ctx, env.atoms, &sa)
                    } else if let Some(v6) = storage.as_sockaddr_in6() {
                        let ip = v6.ip();
                        let sa = SockAddr::from(SocketAddrV6::new(
                            ip,
                            v6.port(),
                            v6.flowinfo(),
                            v6.scope_id(),
                        ));
                        encode_sockaddr(env.ctx, env.atoms, &sa)
                    } else {
                        RawWord::atom(env.atoms.intern("undefined"))
                    }
                }
                None => RawWord::atom(env.atoms.intern("undefined")),
            };
            let pair = alloc_tuple2_raw(env.ctx, src_w, bin);
            alloc_ok_tuple(env.ctx, pair)
        }
        Err(e) if e == nix::errno::Errno::EAGAIN || e == nix::errno::Errno::EWOULDBLOCK => {
            stash_pending_trap_io(CoreTrapIoDescriptor {
                op: CoreIoOp::RecvFrom,
                raw_fd: res.raw_fd,
                handle: (id.slot_idx, id.generation),
                interest: CoreIoInterest::Read,
                timeout_ms: None,
                requested_len: req_len,
                select_ref,
            });
            CompatOutcome::cold_bif_ret()
        }
        Err(e) => {
            let reason = errno_name(e as i32).unwrap_or("einval");
            alloc_error_atom(env.ctx, env.atoms, reason)
        }
    }
}

/// `prim_socket:nif_recvmsg/5` (`(SRef, BufSz, CtrlSz, Flags, Ref)`)
pub fn cbif_prim_socket_nif_recvmsg_5<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [sock_v, buf_sz_v, _ctrl_sz_v, flags_v, ref_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let ret = cbif_prim_socket_nif_recvfrom_safe_4(env, &[*sock_v, *buf_sz_v, *flags_v, *ref_v]);
    if ret.is_cold_outcome() {
        return ret;
    }
    let Ok(val) = ret.into_result() else {
        return ret;
    };
    let inner_pair = if let Some(tup) = read_tuple(&env.ctx.heap, val.raw())
        && let [tag, inner] = tup
        && tag.0 == RawWord::atom(ATOM_OK).0
        && let Some(inner_tup) = read_tuple(&env.ctx.heap, *inner)
        && let [addr_w, bin_w] = inner_tup
    {
        Some((*addr_w, *bin_w))
    } else {
        None
    };
    if let Some((addr_w, bin_w)) = inner_pair {
        let iov = alloc_list_words(env.ctx, &[bin_w]);
        let pairs = [
            (RawWord::atom(env.atoms.intern("addr")), addr_w),
            (RawWord::atom(env.atoms.intern("ctrl")), RawWord::NIL),
            (RawWord::atom(env.atoms.intern("flags")), RawWord::NIL),
            (RawWord::atom(env.atoms.intern("iov")), iov),
        ];
        let map_w = alloc_map_from_raw_pairs(env.ctx, &pairs);
        return alloc_ok_tuple(env.ctx, map_w);
    }
    BifRet::ok(val)
}

/// `prim_socket:nif_recvmmsg/6`
pub fn cbif_prim_socket_nif_recvmmsg_6<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [_s, _v, _b, _c, _f, _r] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    alloc_error_atom(env.ctx, env.atoms, "enotsup")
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
    let reg = current_core_socket_registry();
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
    let (_id, res) = match resolve_socket_resource(env.ctx, env.atoms, sock_v.raw()) {
        Ok(p) => p,
        Err(e) => return BifRet::err(e),
    };
    let Some(how_name) = atom_name_owned(env.atoms, how_v.raw()) else {
        return BifRet::err(BifErr::BadArg);
    };
    let how = match how_name.as_str() {
        "read" => Shutdown::Read,
        "write" => Shutdown::Write,
        "read_write" => Shutdown::Both,
        _ => return BifRet::err(BifErr::BadArg),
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
        Err(e) => return BifRet::err(e),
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
        Err(e) => return BifRet::err(e),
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

/// `prim_socket:nif_setopt/5` (`(SRef, LevelInt, OptInt, {Level, Opt}, Value) -> ok | {error, Reason}`)
pub fn cbif_prim_socket_nif_setopt_5<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [sock_v, _level_id_v, _opt_id_v, spec_v, val_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let (_id, res) = match resolve_socket_resource(env.ctx, env.atoms, sock_v.raw()) {
        Ok(p) => p,
        Err(e) => return BifRet::err(e),
    };
    let Some(spec) = read_tuple(&env.ctx.heap, spec_v.raw()) else {
        return BifRet::err(BifErr::BadArg);
    };
    let [lvl_w, name_w] = spec else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(lvl_name) = atom_name_owned(env.atoms, *lvl_w) else {
        return BifRet::err(BifErr::BadArg);
    };

    // Handle `{raw, Proto, OptNum, ValBin}` pass-through.
    if let [raw_tag, proto_w, optnum_w, bin_w] = spec
        && atom_eq(env.atoms, *raw_tag, "raw")
    {
        let Some(proto) = read_int_i64(&env.ctx.heap, *proto_w).and_then(|v| i32::try_from(v).ok())
        else {
            return BifRet::err(BifErr::BadArg);
        };
        let Some(optnum) =
            read_int_i64(&env.ctx.heap, *optnum_w).and_then(|v| i32::try_from(v).ok())
        else {
            return BifRet::err(BifErr::BadArg);
        };
        let Some(bytes) = read_bin_bytes(&env.ctx.heap, *bin_w) else {
            return BifRet::err(BifErr::BadArg);
        };
        let guard = res
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(sock) = guard.as_ref() else {
            return alloc_error_atom(env.ctx, env.atoms, "closed");
        };
        return match raw_setsockopt(sock.as_fd(), proto, optnum, &bytes) {
            Ok(()) => BifRet::ok(env.ctx.brand_raw(RawWord::atom(ATOM_OK))),
            Err(e) => alloc_io_error(env.ctx, env.atoms, &e),
        };
    }

    let Some(opt_name) = atom_name_owned(env.atoms, *name_w) else {
        return BifRet::err(BifErr::BadArg);
    };

    if lvl_name == "socket" && opt_name == "linger" {
        let read = turn_read_for(&env.ctx.heap);
        let pairs = collect_map_pairs(&read, val_v.raw());
        let mut onoff = false;
        let mut sec = 0i32;
        if !pairs.is_empty() {
            let k_on = RawWord::atom(env.atoms.intern("onoff"));
            let k_linger = RawWord::atom(env.atoms.intern("linger"));
            for (k, v) in pairs {
                if k.0 == k_on.0 {
                    onoff = read_bool(v).ok_or(BifErr::BadArg).unwrap_or(false);
                } else if k.0 == k_linger.0 {
                    sec = read_int_i64(&env.ctx.heap, v)
                        .and_then(|n| i32::try_from(n).ok())
                        .unwrap_or(0);
                }
            }
        } else if let Some([on_w, sec_w]) = read_tuple(&env.ctx.heap, val_v.raw()) {
            onoff = read_bool(*on_w).ok_or(BifErr::BadArg).unwrap_or(false);
            sec = read_int_i64(&env.ctx.heap, *sec_w)
                .and_then(|n| i32::try_from(n).ok())
                .unwrap_or(0);
        } else {
            return BifRet::err(BifErr::BadArg);
        }
        let guard = res
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(sock) = guard.as_ref() else {
            return alloc_error_atom(env.ctx, env.atoms, "closed");
        };
        return match write_linger_ordinal(sock.as_raw_fd(), onoff, sec) {
            Ok(()) => BifRet::ok(env.ctx.brand_raw(RawWord::atom(ATOM_OK))),
            Err(e) => alloc_io_error(env.ctx, env.atoms, &e),
        };
    }

    if let Some(opt) = find_plain_option(&lvl_name, &opt_name) {
        if opt.access == OptAccess::ReadOnly {
            return alloc_error_atom(env.ctx, env.atoms, "einval");
        }
        let payload: Vec<u8> = match opt.shape {
            OptShape::Bool => {
                let Some(b) = read_bool(val_v.raw()) else {
                    return alloc_error_atom(env.ctx, env.atoms, "einval");
                };
                let v: i32 = if b { 1 } else { 0 };
                v.to_ne_bytes().to_vec()
            }
            OptShape::Int => {
                let Some(n) =
                    read_int_i64(&env.ctx.heap, val_v.raw()).and_then(|x| i32::try_from(x).ok())
                else {
                    return alloc_error_atom(env.ctx, env.atoms, "einval");
                };
                n.to_ne_bytes().to_vec()
            }
            OptShape::Uint => {
                let Some(n) =
                    read_int_i64(&env.ctx.heap, val_v.raw()).and_then(|x| u32::try_from(x).ok())
                else {
                    return alloc_error_atom(env.ctx, env.atoms, "einval");
                };
                n.to_ne_bytes().to_vec()
            }
            OptShape::Str { max, .. } => {
                let Ok(mut s) = read_string_bytes(env.ctx, val_v.raw(), max) else {
                    return alloc_error_atom(env.ctx, env.atoms, "einval");
                };
                if s.len() >= max {
                    return alloc_error_atom(env.ctx, env.atoms, "einval");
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
        return match raw_setsockopt(sock.as_fd(), opt.sys_level, opt.sys_opt, &payload) {
            Ok(()) => BifRet::ok(env.ctx.brand_raw(RawWord::atom(ATOM_OK))),
            Err(e) => alloc_io_error(env.ctx, env.atoms, &e),
        };
    }

    if lvl_name == "otp" {
        return BifRet::ok(env.ctx.brand_raw(RawWord::atom(ATOM_OK)));
    }
    alloc_error_atom(env.ctx, env.atoms, "enoprotoopt")
}

/// `prim_socket:nif_getopt/5` & `nif_getopt/3`
pub fn cbif_prim_socket_nif_getopt_common<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    sock_w: RawWord,
    spec_w: RawWord,
) -> BifRet<'call> {
    let (_id, res) = match resolve_socket_resource(env.ctx, env.atoms, sock_w) {
        Ok(p) => p,
        Err(e) => return BifRet::err(e),
    };
    let Some(spec) = read_tuple(&env.ctx.heap, spec_w) else {
        return BifRet::err(BifErr::BadArg);
    };
    let [lvl_w, name_w] = spec else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(lvl_name) = atom_name_owned(env.atoms, *lvl_w) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(opt_name) = atom_name_owned(env.atoms, *name_w) else {
        return BifRet::err(BifErr::BadArg);
    };

    if lvl_name == "socket" {
        match opt_name.as_str() {
            "domain" => {
                let d = match res.domain {
                    libc::AF_INET => "inet",
                    libc::AF_INET6 => "inet6",
                    libc::AF_UNIX => "local",
                    _ => "unspec",
                };
                return alloc_ok_tuple(env.ctx, RawWord::atom(env.atoms.intern(d)));
            }
            "type" => {
                let t = match res.socktype {
                    libc::SOCK_STREAM => "stream",
                    libc::SOCK_DGRAM => "dgram",
                    libc::SOCK_RAW => "raw",
                    libc::SOCK_SEQPACKET => "seqpacket",
                    _ => "stream",
                };
                return alloc_ok_tuple(env.ctx, RawWord::atom(env.atoms.intern(t)));
            }
            "protocol" => {
                let p = match res.protocol {
                    libc::IPPROTO_TCP => "tcp",
                    libc::IPPROTO_UDP => "udp",
                    libc::IPPROTO_ICMP => "icmp",
                    libc::IPPROTO_ICMPV6 => "icmpv6",
                    _ => "ip",
                };
                return alloc_ok_tuple(env.ctx, RawWord::atom(env.atoms.intern(p)));
            }
            _ => {}
        }
    }

    if let Some(opt) = find_plain_option(&lvl_name, &opt_name) {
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
        return alloc_ok_tuple(env.ctx, val_w);
    }

    if lvl_name == "otp" && opt_name == "fd" {
        return alloc_ok_tuple(env.ctx, RawWord::small(i64::from(res.raw_fd)));
    }
    alloc_error_atom(env.ctx, env.atoms, "enoprotoopt")
}

/// `prim_socket:nif_getopt/5`
pub fn cbif_prim_socket_nif_getopt_5<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [sock_v, _lvl_v, _opt_v, spec_v, _extra] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    cbif_prim_socket_nif_getopt_common(env, sock_v.raw(), spec_v.raw())
}

/// `prim_socket:nif_getopt/3`
pub fn cbif_prim_socket_nif_getopt_3<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [sock_v, spec_v, _extra] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    cbif_prim_socket_nif_getopt_common(env, sock_v.raw(), spec_v.raw())
}

/// `prim_socket:nif_info/0` & `prim_socket:nif_info/1`
pub fn cbif_prim_socket_nif_info_0<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    if !args.is_empty() {
        return BifRet::err(BifErr::BadArity);
    }
    let reg = current_core_socket_registry();
    let pairs = [
        (
            RawWord::atom(env.atoms.intern("num_sockets")),
            alloc_u64_word(&mut env.ctx.heap, reg.open_socket_count()),
        ),
        (
            RawWord::atom(env.atoms.intern("num_sockets_opened")),
            alloc_u64_word(&mut env.ctx.heap, reg.total_opened_count()),
        ),
    ];
    let map_w = alloc_map_from_raw_pairs(env.ctx, &pairs);
    BifRet::ok(env.ctx.brand_raw(map_w))
}

/// `prim_socket:nif_info/1` -> per-instance counters & states (never global `OriginAlloc::live_bytes()`)
pub fn cbif_prim_socket_nif_info_1<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [sock_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let (_id, res) = match resolve_socket_resource(env.ctx, env.atoms, sock_v.raw()) {
        Ok(p) => p,
        Err(e) => return BifRet::err(e),
    };
    let snap = res.snapshot_counters();
    let ctr_pairs = [
        (
            RawWord::atom(env.atoms.intern("accs")),
            alloc_u64_word(&mut env.ctx.heap, snap.accept_count),
        ),
        (
            RawWord::atom(env.atoms.intern("read_byte")),
            alloc_u64_word(&mut env.ctx.heap, snap.read_bytes),
        ),
        (
            RawWord::atom(env.atoms.intern("read_pkg")),
            alloc_u64_word(&mut env.ctx.heap, snap.read_packets),
        ),
        (
            RawWord::atom(env.atoms.intern("read_tries")),
            alloc_u64_word(&mut env.ctx.heap, snap.read_tries),
        ),
        (
            RawWord::atom(env.atoms.intern("write_byte")),
            alloc_u64_word(&mut env.ctx.heap, snap.write_bytes),
        ),
        (
            RawWord::atom(env.atoms.intern("write_pkg")),
            alloc_u64_word(&mut env.ctx.heap, snap.write_packets),
        ),
        (
            RawWord::atom(env.atoms.intern("write_tries")),
            alloc_u64_word(&mut env.ctx.heap, snap.write_tries),
        ),
    ];
    let ctrs_w = alloc_map_from_raw_pairs(env.ctx, &ctr_pairs);
    let pairs = [
        (RawWord::atom(env.atoms.intern("counters")), ctrs_w),
        (RawWord::atom(env.atoms.intern("rstates")), RawWord::NIL),
        (RawWord::atom(env.atoms.intern("wstates")), RawWord::NIL),
    ];
    let info_w = alloc_map_from_raw_pairs(env.ctx, &pairs);
    BifRet::ok(env.ctx.brand_raw(info_w))
}

/// `prim_socket:nif_cancel/3`
pub fn cbif_prim_socket_nif_cancel_3<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [sock_v, _op_v, _ref_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    if let Err(e) = resolve_socket_resource(env.ctx, env.atoms, sock_v.raw()) {
        return BifRet::err(e);
    }
    BifRet::ok(env.ctx.brand_raw(RawWord::atom(ATOM_OK)))
}

/// `prim_socket:nif_supports/0` & `nif_supports/1`
pub fn cbif_prim_socket_nif_supports_0<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    if !args.is_empty() {
        return BifRet::err(BifErr::BadArity);
    }
    let feats = ["sctp", "ipv6", "local"];
    let mut pairs = Vec::with_capacity(feats.len());
    for f in feats {
        let supported = f != "sctp";
        pairs.push(alloc_tuple2_raw(
            env.ctx,
            RawWord::atom(env.atoms.intern(f)),
            RawWord::atom(if supported { ATOM_TRUE } else { ATOM_FALSE }),
        ));
    }
    let list_w = alloc_list_words(env.ctx, &pairs);
    BifRet::ok(env.ctx.brand_raw(list_w))
}

/// `prim_socket:nif_supports/1`
pub fn cbif_prim_socket_nif_supports_1<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [key_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let Some(cat) = atom_name_owned(env.atoms, key_v.raw()) else {
        return BifRet::ok(env.ctx.brand_raw(RawWord::NIL));
    };
    if cat == "protocols" {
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
        return BifRet::ok(env.ctx.brand_raw(list_w));
    }
    if cat == "options" {
        let levels = ["socket", "ip", "ipv6", "tcp", "udp"];
        let mut out = Vec::new();
        for lvl in levels {
            for name in supported_option_names(lvl) {
                let opt_t = alloc_tuple2_raw(
                    env.ctx,
                    RawWord::atom(env.atoms.intern(lvl)),
                    RawWord::atom(env.atoms.intern(name)),
                );
                out.push(alloc_tuple2_raw(env.ctx, opt_t, RawWord::atom(ATOM_TRUE)));
            }
        }
        let list_w = alloc_list_words(env.ctx, &out);
        return BifRet::ok(env.ctx.brand_raw(list_w));
    }
    BifRet::ok(env.ctx.brand_raw(RawWord::NIL))
}

/// `prim_socket:nif_peeloff/2` & `nif_ioctl/2,3,4` & `nif_sendfile/1,4,5`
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
    let map_w = alloc_map_from_raw_pairs(env.ctx, &[]);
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
    let [_ref_v, host_v, serv_v] = args else {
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
    let Some(port) = read_int_i64(&env.ctx.heap, port_v.raw()).and_then(|v| u16::try_from(v).ok())
    else {
        return BifRet::err(BifErr::BadArg);
    };
    let Ok(proto_b) = read_string_bytes(env.ctx, proto_v.raw(), 64) else {
        return BifRet::err(BifErr::BadArg);
    };
    match inet_drv_getservbyport(port, &proto_b) {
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

/// `prim_net:getifaddrs/1` & `nif_getifaddrs/1` & `inet:getifaddrs/0`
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
                let mut pairs = Vec::with_capacity(5);
                pairs.push((RawWord::atom(env.atoms.intern("flags")), RawWord::NIL));
                pairs.push((RawWord::atom(env.atoms.intern("name")), name_w));
                if let Some(SelectedIfaddr::Inet(sa)) = entry.addr {
                    let aw = encode_sockaddr_owned(env.ctx, env.atoms, &sa);
                    pairs.push((RawWord::atom(env.atoms.intern("addr")), aw));
                }
                if let Some(SelectedIfaddr::Inet(nm)) = entry.netmask {
                    let nw = encode_sockaddr_owned(env.ctx, env.atoms, &nm);
                    pairs.push((RawWord::atom(env.atoms.intern("netmask")), nw));
                }
                if let Some((tag, SelectedIfaddr::Inet(pa))) = entry.peer {
                    let pw = encode_sockaddr_owned(env.ctx, env.atoms, &pa);
                    pairs.push((RawWord::atom(env.atoms.intern(tag)), pw));
                }
                items.push(alloc_map_from_raw_pairs(env.ctx, &pairs));
            }
            let list_w = alloc_list_words(env.ctx, &items);
            alloc_ok_tuple(env.ctx, list_w)
        }
        SelectedIfaddrsHost::Error(reason) => alloc_error_atom(env.ctx, env.atoms, reason),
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
        Err(e) => return BifRet::err(e),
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
    let fl = env.ctx.brand_raw(RawWord::NIL);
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
    let fl = env.ctx.brand_raw(RawWord::NIL);
    let nowait = env.ctx.brand_raw(RawWord::atom(env.atoms.intern("nowait")));
    cbif_prim_socket_nif_recv_4(env, &[sock_v, len_v, fl, nowait])
}

// ---------------------------------------------------------------------------
// Static CoreBifEntry table, CoreInetBifRegistry & CoreBifRegistration
// ---------------------------------------------------------------------------

/// Static zero-`dyn` table of Next-Gen `prim_socket`, `prim_net`, `inet`, `gen_tcp`, and `gen_udp` entrypoints.
pub static CORE_INET_BIF_TABLE: &[CoreBifEntry] = &[
    // prim_socket OTP 29 NIFs & public wrappers
    CoreBifEntry {
        module: "prim_socket",
        name: "on_load",
        arity: 0,
        func: cbif_prim_on_load,
    },
    CoreBifEntry {
        module: "prim_socket",
        name: "on_load",
        arity: 1,
        func: cbif_prim_on_load,
    },
    CoreBifEntry {
        module: "prim_socket",
        name: "nif_command",
        arity: 1,
        func: cbif_prim_socket_nif_command_1,
    },
    CoreBifEntry {
        module: "prim_socket",
        name: "nif_open",
        arity: 2,
        func: cbif_prim_socket_nif_open_2,
    },
    CoreBifEntry {
        module: "prim_socket",
        name: "nif_open",
        arity: 4,
        func: cbif_prim_socket_nif_open_4,
    },
    CoreBifEntry {
        module: "prim_socket",
        name: "open",
        arity: 2,
        func: cbif_prim_socket_nif_open_2,
    },
    CoreBifEntry {
        module: "prim_socket",
        name: "open",
        arity: 4,
        func: cbif_prim_socket_nif_open_4,
    },
    CoreBifEntry {
        module: "prim_socket",
        name: "nif_bind",
        arity: 2,
        func: cbif_prim_socket_nif_bind_2,
    },
    CoreBifEntry {
        module: "prim_socket",
        name: "nif_bind",
        arity: 3,
        func: cbif_prim_socket_nif_bind_3,
    },
    CoreBifEntry {
        module: "prim_socket",
        name: "bind",
        arity: 2,
        func: cbif_prim_socket_nif_bind_2,
    },
    CoreBifEntry {
        module: "prim_socket",
        name: "bind",
        arity: 3,
        func: cbif_prim_socket_nif_bind_3,
    },
    CoreBifEntry {
        module: "prim_socket",
        name: "nif_listen",
        arity: 2,
        func: cbif_prim_socket_nif_listen_2,
    },
    CoreBifEntry {
        module: "prim_socket",
        name: "listen",
        arity: 2,
        func: cbif_prim_socket_nif_listen_2,
    },
    CoreBifEntry {
        module: "prim_socket",
        name: "nif_accept",
        arity: 2,
        func: cbif_prim_socket_nif_accept_2,
    },
    CoreBifEntry {
        module: "prim_socket",
        name: "accept",
        arity: 2,
        func: cbif_prim_socket_nif_accept_2,
    },
    CoreBifEntry {
        module: "prim_socket",
        name: "nif_connect",
        arity: 1,
        func: cbif_prim_socket_nif_connect_1,
    },
    CoreBifEntry {
        module: "prim_socket",
        name: "nif_connect",
        arity: 3,
        func: cbif_prim_socket_nif_connect_3,
    },
    CoreBifEntry {
        module: "prim_socket",
        name: "connect",
        arity: 1,
        func: cbif_prim_socket_nif_connect_1,
    },
    CoreBifEntry {
        module: "prim_socket",
        name: "connect",
        arity: 3,
        func: cbif_prim_socket_nif_connect_3,
    },
    CoreBifEntry {
        module: "prim_socket",
        name: "nif_send",
        arity: 4,
        func: cbif_prim_socket_nif_send_4,
    },
    CoreBifEntry {
        module: "prim_socket",
        name: "send",
        arity: 4,
        func: cbif_prim_socket_nif_send_4,
    },
    CoreBifEntry {
        module: "prim_socket",
        name: "nif_sendv",
        arity: 3,
        func: cbif_prim_socket_nif_sendv_3,
    },
    CoreBifEntry {
        module: "prim_socket",
        name: "nif_sendto",
        arity: 5,
        func: cbif_prim_socket_nif_sendto_5,
    },
    CoreBifEntry {
        module: "prim_socket",
        name: "sendto",
        arity: 5,
        func: cbif_prim_socket_nif_sendto_5,
    },
    CoreBifEntry {
        module: "prim_socket",
        name: "nif_sendmsg",
        arity: 5,
        func: cbif_prim_socket_nif_sendmsg_5,
    },
    CoreBifEntry {
        module: "prim_socket",
        name: "sendmsg",
        arity: 5,
        func: cbif_prim_socket_nif_sendmsg_5,
    },
    CoreBifEntry {
        module: "prim_socket",
        name: "nif_sendmmsg",
        arity: 4,
        func: cbif_prim_socket_nif_sendmmsg_4,
    },
    CoreBifEntry {
        module: "prim_socket",
        name: "nif_sendfile",
        arity: 1,
        func: cbif_prim_socket_enotsup,
    },
    CoreBifEntry {
        module: "prim_socket",
        name: "nif_sendfile",
        arity: 4,
        func: cbif_prim_socket_enotsup,
    },
    CoreBifEntry {
        module: "prim_socket",
        name: "nif_sendfile",
        arity: 5,
        func: cbif_prim_socket_enotsup,
    },
    CoreBifEntry {
        module: "prim_socket",
        name: "nif_recv",
        arity: 4,
        func: cbif_prim_socket_nif_recv_4,
    },
    CoreBifEntry {
        module: "prim_socket",
        name: "recv",
        arity: 4,
        func: cbif_prim_socket_nif_recv_4,
    },
    CoreBifEntry {
        module: "prim_socket",
        name: "nif_recvfrom",
        arity: 4,
        func: cbif_prim_socket_nif_recvfrom_safe_4,
    },
    CoreBifEntry {
        module: "prim_socket",
        name: "recvfrom",
        arity: 4,
        func: cbif_prim_socket_nif_recvfrom_safe_4,
    },
    CoreBifEntry {
        module: "prim_socket",
        name: "nif_recvmsg",
        arity: 5,
        func: cbif_prim_socket_nif_recvmsg_5,
    },
    CoreBifEntry {
        module: "prim_socket",
        name: "recvmsg",
        arity: 5,
        func: cbif_prim_socket_nif_recvmsg_5,
    },
    CoreBifEntry {
        module: "prim_socket",
        name: "nif_recvmmsg",
        arity: 6,
        func: cbif_prim_socket_nif_recvmmsg_6,
    },
    CoreBifEntry {
        module: "prim_socket",
        name: "nif_close",
        arity: 1,
        func: cbif_prim_socket_nif_close_1,
    },
    CoreBifEntry {
        module: "prim_socket",
        name: "nif_finalize_close",
        arity: 1,
        func: cbif_prim_socket_nif_close_1,
    },
    CoreBifEntry {
        module: "prim_socket",
        name: "close",
        arity: 1,
        func: cbif_prim_socket_nif_close_1,
    },
    CoreBifEntry {
        module: "prim_socket",
        name: "finalize_close",
        arity: 1,
        func: cbif_prim_socket_nif_close_1,
    },
    CoreBifEntry {
        module: "prim_socket",
        name: "nif_shutdown",
        arity: 2,
        func: cbif_prim_socket_nif_shutdown_2,
    },
    CoreBifEntry {
        module: "prim_socket",
        name: "shutdown",
        arity: 2,
        func: cbif_prim_socket_nif_shutdown_2,
    },
    CoreBifEntry {
        module: "prim_socket",
        name: "nif_setopt",
        arity: 5,
        func: cbif_prim_socket_nif_setopt_5,
    },
    CoreBifEntry {
        module: "prim_socket",
        name: "nif_getopt",
        arity: 3,
        func: cbif_prim_socket_nif_getopt_3,
    },
    CoreBifEntry {
        module: "prim_socket",
        name: "nif_getopt",
        arity: 5,
        func: cbif_prim_socket_nif_getopt_5,
    },
    CoreBifEntry {
        module: "prim_socket",
        name: "nif_sockname",
        arity: 1,
        func: cbif_prim_socket_nif_sockname_1,
    },
    CoreBifEntry {
        module: "prim_socket",
        name: "sockname",
        arity: 1,
        func: cbif_prim_socket_nif_sockname_1,
    },
    CoreBifEntry {
        module: "prim_socket",
        name: "nif_socknames",
        arity: 2,
        func: cbif_prim_socket_nif_socknames_2,
    },
    CoreBifEntry {
        module: "prim_socket",
        name: "nif_peername",
        arity: 1,
        func: cbif_prim_socket_nif_peername_1,
    },
    CoreBifEntry {
        module: "prim_socket",
        name: "peername",
        arity: 1,
        func: cbif_prim_socket_nif_peername_1,
    },
    CoreBifEntry {
        module: "prim_socket",
        name: "nif_peernames",
        arity: 2,
        func: cbif_prim_socket_nif_peernames_2,
    },
    CoreBifEntry {
        module: "prim_socket",
        name: "nif_info",
        arity: 0,
        func: cbif_prim_socket_nif_info_0,
    },
    CoreBifEntry {
        module: "prim_socket",
        name: "nif_info",
        arity: 1,
        func: cbif_prim_socket_nif_info_1,
    },
    CoreBifEntry {
        module: "prim_socket",
        name: "info",
        arity: 0,
        func: cbif_prim_socket_nif_info_0,
    },
    CoreBifEntry {
        module: "prim_socket",
        name: "info",
        arity: 1,
        func: cbif_prim_socket_nif_info_1,
    },
    CoreBifEntry {
        module: "prim_socket",
        name: "nif_cancel",
        arity: 3,
        func: cbif_prim_socket_nif_cancel_3,
    },
    CoreBifEntry {
        module: "prim_socket",
        name: "cancel",
        arity: 3,
        func: cbif_prim_socket_nif_cancel_3,
    },
    CoreBifEntry {
        module: "prim_socket",
        name: "nif_supports",
        arity: 0,
        func: cbif_prim_socket_nif_supports_0,
    },
    CoreBifEntry {
        module: "prim_socket",
        name: "nif_supports",
        arity: 1,
        func: cbif_prim_socket_nif_supports_1,
    },
    CoreBifEntry {
        module: "prim_socket",
        name: "supports",
        arity: 0,
        func: cbif_prim_socket_nif_supports_0,
    },
    CoreBifEntry {
        module: "prim_socket",
        name: "supports",
        arity: 1,
        func: cbif_prim_socket_nif_supports_1,
    },
    CoreBifEntry {
        module: "prim_socket",
        name: "nif_peeloff",
        arity: 2,
        func: cbif_prim_socket_enotsup,
    },
    CoreBifEntry {
        module: "prim_socket",
        name: "nif_ioctl",
        arity: 2,
        func: cbif_prim_socket_enotsup,
    },
    CoreBifEntry {
        module: "prim_socket",
        name: "nif_ioctl",
        arity: 3,
        func: cbif_prim_socket_enotsup,
    },
    CoreBifEntry {
        module: "prim_socket",
        name: "nif_ioctl",
        arity: 4,
        func: cbif_prim_socket_enotsup,
    },
    // prim_net OTP 29 NIFs & public wrappers
    CoreBifEntry {
        module: "prim_net",
        name: "on_load",
        arity: 0,
        func: cbif_prim_on_load,
    },
    CoreBifEntry {
        module: "prim_net",
        name: "on_load",
        arity: 1,
        func: cbif_prim_on_load,
    },
    CoreBifEntry {
        module: "prim_net",
        name: "nif_command",
        arity: 1,
        func: cbif_prim_socket_nif_command_1,
    },
    CoreBifEntry {
        module: "prim_net",
        name: "nif_info",
        arity: 0,
        func: cbif_prim_net_nif_info_0,
    },
    CoreBifEntry {
        module: "prim_net",
        name: "info",
        arity: 0,
        func: cbif_prim_net_nif_info_0,
    },
    CoreBifEntry {
        module: "prim_net",
        name: "nif_gethostname",
        arity: 0,
        func: cbif_prim_net_gethostname_0,
    },
    CoreBifEntry {
        module: "prim_net",
        name: "gethostname",
        arity: 0,
        func: cbif_prim_net_gethostname_0,
    },
    CoreBifEntry {
        module: "prim_net",
        name: "nif_getaddrinfo",
        arity: 3,
        func: cbif_prim_net_nif_getaddrinfo_3,
    },
    CoreBifEntry {
        module: "prim_net",
        name: "getaddrinfo",
        arity: 2,
        func: cbif_prim_net_getaddrinfo_2,
    },
    CoreBifEntry {
        module: "prim_net",
        name: "nif_getnameinfo",
        arity: 2,
        func: cbif_prim_net_getnameinfo_2,
    },
    CoreBifEntry {
        module: "prim_net",
        name: "getnameinfo",
        arity: 2,
        func: cbif_prim_net_getnameinfo_2,
    },
    CoreBifEntry {
        module: "prim_net",
        name: "nif_getservbyname",
        arity: 2,
        func: cbif_prim_net_getservbyname_2,
    },
    CoreBifEntry {
        module: "prim_net",
        name: "getservbyname",
        arity: 2,
        func: cbif_prim_net_getservbyname_2,
    },
    CoreBifEntry {
        module: "prim_net",
        name: "nif_getservbyport",
        arity: 2,
        func: cbif_prim_net_getservbyport_2,
    },
    CoreBifEntry {
        module: "prim_net",
        name: "getservbyport",
        arity: 2,
        func: cbif_prim_net_getservbyport_2,
    },
    CoreBifEntry {
        module: "prim_net",
        name: "nif_if_name2index",
        arity: 1,
        func: cbif_prim_net_if_name2index_1,
    },
    CoreBifEntry {
        module: "prim_net",
        name: "if_name2index",
        arity: 1,
        func: cbif_prim_net_if_name2index_1,
    },
    CoreBifEntry {
        module: "prim_net",
        name: "nif_if_index2name",
        arity: 1,
        func: cbif_prim_net_if_index2name_1,
    },
    CoreBifEntry {
        module: "prim_net",
        name: "if_index2name",
        arity: 1,
        func: cbif_prim_net_if_index2name_1,
    },
    CoreBifEntry {
        module: "prim_net",
        name: "nif_if_names",
        arity: 0,
        func: cbif_prim_net_if_names_0,
    },
    CoreBifEntry {
        module: "prim_net",
        name: "if_names",
        arity: 0,
        func: cbif_prim_net_if_names_0,
    },
    CoreBifEntry {
        module: "prim_net",
        name: "nif_getifaddrs",
        arity: 1,
        func: cbif_prim_net_getifaddrs_1,
    },
    CoreBifEntry {
        module: "prim_net",
        name: "getifaddrs",
        arity: 1,
        func: cbif_prim_net_getifaddrs_1,
    },
    CoreBifEntry {
        module: "prim_net",
        name: "nif_get_adapters_addresses",
        arity: 1,
        func: cbif_prim_socket_enotsup,
    },
    CoreBifEntry {
        module: "prim_net",
        name: "nif_get_if_entry",
        arity: 1,
        func: cbif_prim_socket_enotsup,
    },
    CoreBifEntry {
        module: "prim_net",
        name: "nif_get_interface_info",
        arity: 1,
        func: cbif_prim_socket_enotsup,
    },
    CoreBifEntry {
        module: "prim_net",
        name: "nif_get_ip_address_table",
        arity: 1,
        func: cbif_prim_socket_enotsup,
    },
    // inet / gen_tcp / gen_udp native fast paths
    CoreBifEntry {
        module: "inet",
        name: "gethostname",
        arity: 0,
        func: cbif_prim_net_gethostname_0,
    },
    CoreBifEntry {
        module: "inet",
        name: "getifaddrs",
        arity: 0,
        func: cbif_prim_net_getifaddrs_1,
    },
    CoreBifEntry {
        module: "inet",
        name: "getservbyname",
        arity: 2,
        func: cbif_prim_net_getservbyname_2,
    },
    CoreBifEntry {
        module: "inet",
        name: "getservbyport",
        arity: 2,
        func: cbif_prim_net_getservbyport_2,
    },
    CoreBifEntry {
        module: "inet",
        name: "getstat",
        arity: 1,
        func: cbif_inet_getstat,
    },
    CoreBifEntry {
        module: "inet",
        name: "getstat",
        arity: 2,
        func: cbif_inet_getstat,
    },
    CoreBifEntry {
        module: "inet",
        name: "sockname",
        arity: 1,
        func: cbif_prim_socket_nif_sockname_1,
    },
    CoreBifEntry {
        module: "inet",
        name: "peername",
        arity: 1,
        func: cbif_prim_socket_nif_peername_1,
    },
    CoreBifEntry {
        module: "inet",
        name: "close",
        arity: 1,
        func: cbif_prim_socket_nif_close_1,
    },
    CoreBifEntry {
        module: "gen_tcp",
        name: "send",
        arity: 2,
        func: cbif_gen_tcp_send_2,
    },
    CoreBifEntry {
        module: "gen_tcp",
        name: "recv",
        arity: 2,
        func: cbif_gen_tcp_recv,
    },
    CoreBifEntry {
        module: "gen_tcp",
        name: "recv",
        arity: 3,
        func: cbif_gen_tcp_recv,
    },
    CoreBifEntry {
        module: "gen_tcp",
        name: "close",
        arity: 1,
        func: cbif_prim_socket_nif_close_1,
    },
    CoreBifEntry {
        module: "gen_tcp",
        name: "shutdown",
        arity: 2,
        func: cbif_prim_socket_nif_shutdown_2,
    },
    CoreBifEntry {
        module: "gen_udp",
        name: "close",
        arity: 1,
        func: cbif_prim_socket_nif_close_1,
    },
];

macro_rules! submit_core_inet_bifs {
    ($(($mod:expr, $name:expr, $arity:expr, $cost:expr, $pub:expr, $func:ident)),* $(,)?) => {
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

submit_core_inet_bifs!(
    ("prim_socket", "on_load", 0, 1, false, cbif_prim_on_load),
    ("prim_socket", "on_load", 1, 1, false, cbif_prim_on_load),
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
        "open",
        2,
        5,
        true,
        cbif_prim_socket_nif_open_2
    ),
    (
        "prim_socket",
        "open",
        4,
        5,
        true,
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
        "bind",
        2,
        4,
        true,
        cbif_prim_socket_nif_bind_2
    ),
    (
        "prim_socket",
        "bind",
        3,
        4,
        true,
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
        "listen",
        2,
        3,
        true,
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
        "accept",
        2,
        4,
        true,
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
        "connect",
        1,
        3,
        true,
        cbif_prim_socket_nif_connect_1
    ),
    (
        "prim_socket",
        "connect",
        3,
        5,
        true,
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
        "send",
        4,
        4,
        true,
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
        "sendto",
        5,
        4,
        true,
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
        "sendmsg",
        5,
        4,
        true,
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
        cbif_prim_socket_enotsup
    ),
    (
        "prim_socket",
        "nif_sendfile",
        4,
        4,
        false,
        cbif_prim_socket_enotsup
    ),
    (
        "prim_socket",
        "nif_sendfile",
        5,
        4,
        false,
        cbif_prim_socket_enotsup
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
        "recv",
        4,
        4,
        true,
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
        "recvfrom",
        4,
        4,
        true,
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
        "recvmsg",
        5,
        4,
        true,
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
        "close",
        1,
        2,
        true,
        cbif_prim_socket_nif_close_1
    ),
    (
        "prim_socket",
        "finalize_close",
        1,
        2,
        true,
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
        "shutdown",
        2,
        2,
        true,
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
        "sockname",
        1,
        2,
        true,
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
        "peername",
        1,
        2,
        true,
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
        "info",
        0,
        2,
        true,
        cbif_prim_socket_nif_info_0
    ),
    (
        "prim_socket",
        "info",
        1,
        2,
        true,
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
        "cancel",
        3,
        2,
        true,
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
        "supports",
        0,
        1,
        true,
        cbif_prim_socket_nif_supports_0
    ),
    (
        "prim_socket",
        "supports",
        1,
        1,
        true,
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
        cbif_prim_socket_enotsup
    ),
    (
        "prim_socket",
        "nif_ioctl",
        3,
        2,
        false,
        cbif_prim_socket_enotsup
    ),
    (
        "prim_socket",
        "nif_ioctl",
        4,
        2,
        false,
        cbif_prim_socket_enotsup
    ),
    ("prim_net", "on_load", 0, 1, false, cbif_prim_on_load),
    ("prim_net", "on_load", 1, 1, false, cbif_prim_on_load),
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
    ("prim_net", "info", 0, 1, true, cbif_prim_net_nif_info_0),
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
        "gethostname",
        0,
        2,
        true,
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
        "getaddrinfo",
        2,
        10,
        true,
        cbif_prim_net_getaddrinfo_2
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
        "getnameinfo",
        2,
        5,
        true,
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
        "getservbyname",
        2,
        3,
        true,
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
        "getservbyport",
        2,
        3,
        true,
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
        "if_name2index",
        1,
        2,
        true,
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
        "if_index2name",
        1,
        2,
        true,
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
    ("prim_net", "if_names", 0, 3, true, cbif_prim_net_if_names_0),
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
        "getifaddrs",
        1,
        4,
        true,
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
    (
        "inet",
        "gethostname",
        0,
        2,
        true,
        cbif_prim_net_gethostname_0
    ),
    (
        "inet",
        "getservbyname",
        2,
        3,
        true,
        cbif_prim_net_getservbyname_2
    ),
    (
        "inet",
        "getservbyport",
        2,
        3,
        true,
        cbif_prim_net_getservbyport_2
    ),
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
                        let mut cenv = CoreBifEnv {
                            ctx,
                            self_pid: RawWord::NIL,
                            atoms: &atoms,
                            ets: &ets,
                            bad_culprit: RawWord::NIL,
                        };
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
                    RawWord::NIL,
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
                    RawWord::NIL,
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
                        RawWord::NIL,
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
                    RawWord::NIL,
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
                        RawWord::NIL,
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
}
