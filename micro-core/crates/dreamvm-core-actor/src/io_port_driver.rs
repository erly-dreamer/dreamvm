#![forbid(unsafe_code)]
#![allow(clippy::duplicated_attributes)]

//! Wave 4.1 `IoTrapHost`, generational `PortTable` (`IMM_PORT_TAG = 0x19`), and synchronous
//! nonblocking `PortDriver` engine (`05-peripheral-rehosting-and-cutover-seam.md` §3 &
//! `MASTER-BLUEPRINT.md` §3.2).
//!
//! Key invariants:
//! - `#![forbid(unsafe_code)]`, zero `Box<dyn Future>`, zero Tokio runtime dependency.
//! - Generational `IMM_PORT_TAG` (`0x19`) local port encoding:
//!   `(sched_home: 10, gen: 14, local_id: 32)` with ABA-safe non-zero `14`-bit slot generation.
//! - Explicit `SystemLimit` caps (`MAX_PORTS`, `MAX_PORT_BUFFER_BYTES`) checked before allocation.
//! - Synchronous fast-path `port_command` completes inline (`0` trap, `0` future, immediate
//!   `{inet_reply, Port, ok}` delivery) when `pending_output_bytes == 0` and `try_write_now`
//!   returns `SyncWriteOutcome::Completed`.
//! - `PORT_CMD_FLAG_NOSUSPEND` returns `BusyFalse` immediately when busy; `PORT_CMD_FLAG_FORCE`
//!   bypasses busy suspension while preserving strict FIFO output queue ordering.
//! - Active `connect_owner` and `set_active_mode` atomically update state, drain eligible
//!   buffered packets in FIFO order, and wake the target owner's `sched_home` doorbell.
//! - Zero `panic_bounds_check` / `slice_index_fail` across all functions and zero `sret` spills
//!   on `PortTable::lookup_probe` and `PortTable::port_command_sync_probe`.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, RwLock, RwLockReadGuard, RwLockWriteGuard};

use dreamvm_core_heap::region::alloc_tracked_bin_box;
use dreamvm_core_heap::{OriginAlloc, Processes};
use dreamvm_core_word::{
    ATOM_ERROR, ATOM_OK, IMM_BYTE_MASK, IMM_PORT_TAG, RawWord, SPACE_DETACHED, TAG_BOXED, TAG_TUPLE,
};

use crate::kernel::{DetachedTerm, PidSlotDirectory, ProcBinVec, ProcessSlab, SignalEnvelope};

/// Hard VM-wide port table ceiling (`SystemLimit`).
pub const MAX_PORTS: usize = 65_536;
/// Hard per-port buffered output/inbound byte ceiling (`SystemLimit`, 64 MiB).
pub const MAX_PORT_BUFFER_BYTES: usize = 64 * 1024 * 1024;
/// Default OTP `inet_drv`-compatible high-watermark (bytes).
pub const DEFAULT_HIGH_WATERMARK: usize = 8_192;
/// Default OTP `inet_drv`-compatible low-watermark (bytes).
pub const DEFAULT_LOW_WATERMARK: usize = 4_096;

/// `erlang:port_command/3` option flag: return `false` immediately if port is busy.
pub const PORT_CMD_FLAG_NOSUSPEND: u32 = 1 << 0;
/// `erlang:port_command/3` option flag: bypass busy watermark without suspending while
/// preserving strict FIFO output queue ordering.
pub const PORT_CMD_FLAG_FORCE: u32 = 1 << 1;
/// Deliver `{inet_reply, Port, ok}` upon completion even on non-inet drivers.
pub const PORT_CMD_FLAG_INET_REPLY: u32 = 1 << 2;

const GEN_MASK: u16 = 0x3FFF;
const SCHED_MASK: u16 = 0x3FF;

#[inline(always)]
fn lock_mutex<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    match m.lock() {
        Ok(g) => g,
        Err(poisoned) => poisoned.into_inner(),
    }
}

#[inline(always)]
fn read_rw<T>(rw: &RwLock<T>) -> RwLockReadGuard<'_, T> {
    match rw.read() {
        Ok(g) => g,
        Err(poisoned) => poisoned.into_inner(),
    }
}

#[inline(always)]
fn write_rw<T>(rw: &RwLock<T>) -> RwLockWriteGuard<'_, T> {
    match rw.write() {
        Ok(g) => g,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// Packs `(sched_home: 10, gen: 14, local_id: 32)` into a `64`-bit `RawWord` with
/// `IMM_PORT_TAG = 0x19` (`MASTER-BLUEPRINT.md` §3.2).
#[inline(always)]
pub const fn pack_local_port(sched_home: u16, generation: u16, local_id: u32) -> RawWord {
    RawWord(
        (((sched_home as u64) & 0x3FF) << 54)
            | (((generation as u64) & 0x3FFF) << 40)
            | ((local_id as u64) << 8)
            | IMM_PORT_TAG,
    )
}

/// Unpacks `(sched_home: u16, generation: u16, local_id: u32)` from an `IMM_PORT_TAG` `RawWord`.
#[inline(always)]
pub const fn unpack_local_port(word: RawWord) -> Option<(u16, u16, u32)> {
    if (word.0 & IMM_BYTE_MASK) == IMM_PORT_TAG {
        let local_id = ((word.0 >> 8) & 0xFFFF_FFFF) as u32;
        let generation = ((word.0 >> 40) & 0x3FFF) as u16;
        let sched_home = ((word.0 >> 54) & 0x3FF) as u16;
        Some((sched_home, generation, local_id))
    } else {
        None
    }
}

#[inline(always)]
const fn next_non_zero_gen(cur: u16) -> u16 {
    let next = cur.wrapping_add(1) & GEN_MASK;
    if next == 0 { 1 } else { next }
}

/// Typed port/driver error surface (`badarg`, `not_owner`, `closed`, `noproc`, `system_limit`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PortError {
    BadArg,
    NotOwner,
    Closed,
    NoProc,
    SystemLimit,
}

/// Port active packet delivery mode (`{active, false | true | once | N}`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActiveMode {
    Passive,
    True,
    Once,
    Count(u16),
}

/// Wire format used when delivering active inbound packets to `connected_owner`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PortPacketFormat {
    /// `{Port, {data, Binary}}`
    PortData,
    /// `{tcp, Port, Binary}`
    TcpPacket,
}

/// Configuration for a newly opened port slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PortConfig {
    pub high_watermark: usize,
    pub low_watermark: usize,
    pub active_mode: ActiveMode,
    pub packet_format: PortPacketFormat,
    pub emit_inet_reply: bool,
}

impl Default for PortConfig {
    fn default() -> Self {
        Self {
            high_watermark: DEFAULT_HIGH_WATERMARK,
            low_watermark: DEFAULT_LOW_WATERMARK,
            active_mode: ActiveMode::Passive,
            packet_format: PortPacketFormat::PortData,
            emit_inet_reply: false,
        }
    }
}

/// Synchronous nonblocking write outcome returned by [`PortDriver::try_write_now`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SyncWriteOutcome {
    Completed,
    Partial { written: usize },
    WouldBlock,
    Closed(u32),
}

/// Result of [`PortTable::port_command`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PortCmdResult {
    /// Completed 100% synchronously in-slot (`0` trap tickets, `0` heap queue).
    SyncOk,
    /// Enqueued remaining bytes behind `Partial`/`WouldBlock` or `FORCE` and armed `IoTrapTicket`.
    QueuedAsync {
        ticket_id: u64,
        pending_bytes: usize,
    },
    /// Port was busy and `PORT_CMD_FLAG_NOSUSPEND` was set -> returned `false` immediately.
    BusyFalse,
    /// Port was busy -> caller suspended onto FIFO `busy_waiters`.
    BusySuspend,
}

/// 16-byte register-returned (`(rax, rdx)`) lookup probe result (zero `sret` spill).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(C)]
pub struct PortProbeResult {
    /// `0` when absent/stale, otherwise `(1 << 63) | ((busy as u64) << 62) | ((sched_home as u64) << 48) | (pending_bytes as u64 & 0xFFFF_FFFF)`.
    pub packed_meta: u64,
    pub connected_owner: u64,
}

const _: () = assert!(core::mem::size_of::<PortProbeResult>() == 16);

impl PortProbeResult {
    pub const NOT_FOUND: Self = Self {
        packed_meta: 0,
        connected_owner: 0,
    };

    #[inline(always)]
    pub const fn is_alive(self) -> bool {
        (self.packed_meta >> 63) != 0
    }

    #[inline(always)]
    pub const fn is_busy(self) -> bool {
        ((self.packed_meta >> 62) & 1) != 0
    }

    #[inline(always)]
    pub const fn pending_bytes(self) -> usize {
        (self.packed_meta & 0xFFFF_FFFF) as usize
    }
}

/// 16-byte register-returned (`(rax, rdx)`) sync `port_command` probe result (zero `sret` spill).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(C)]
pub struct PortSyncProbeResult {
    /// `status_code`: 0=SyncOk, 1=QueuedPartialOrBlock, 2=BusyFalse, 3=BusySuspend, 4=ErrBadArg, 5=ErrSystemLimit, 6=ErrClosed.
    pub status_and_written: u64,
    pub pending_output_bytes: u64,
}

const _: () = assert!(core::mem::size_of::<PortSyncProbeResult>() == 16);

impl PortSyncProbeResult {
    #[inline(always)]
    pub const fn pack(code: u8, written: usize, pending: usize) -> Self {
        Self {
            status_and_written: ((code as u64) << 56) | ((written as u64) & 0x00FF_FFFF_FFFF_FFFF),
            pending_output_bytes: pending as u64,
        }
    }

    #[inline(always)]
    pub const fn code(self) -> u8 {
        (self.status_and_written >> 56) as u8
    }

    #[inline(always)]
    pub const fn written(self) -> usize {
        (self.status_and_written & 0x00FF_FFFF_FFFF_FFFF) as usize
    }
}

/// Snapshot of port statistics & state (`erlang:port_info/1,2`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PortInfo {
    pub port: RawWord,
    pub sched_home: u16,
    pub generation: u16,
    pub local_id: u32,
    pub connected_owner: RawWord,
    pub links: Vec<RawWord>,
    pub monitor_count: usize,
    pub input_bytes: u64,
    pub output_bytes: u64,
    pub input_msgs: u64,
    pub output_msgs: u64,
    pub pending_output_bytes: usize,
    pub high_watermark: usize,
    pub low_watermark: usize,
    pub busy: bool,
    pub active_mode: ActiveMode,
    pub busy_waiter_count: usize,
}

// ============================================================================
// PortDriver Trait & Monomorphized Built-In Drivers
// ============================================================================

/// Sans-IO synchronous nonblocking port driver interface (`0` `Box<dyn Future>`).
pub trait PortDriver: Send + Sync {
    fn driver_name(&self) -> &'static str;
    fn try_write_now(&self, data: &[u8]) -> SyncWriteOutcome;
    fn control(&self, command: u32, data: &[u8]) -> Result<Vec<u8>, u32>;
    fn call(&self, command: u32, data: &[u8]) -> Result<Vec<u8>, u32>;
    fn close(&self);
}

/// Zero-overhead simulated nonblocking TCP socket driver (`tcp_inet`) supporting configurable
/// partial/wouldblock windows for deterministic backpressure & watermark testing.
pub struct TcpSocketSimDriver {
    next_write_cap: AtomicUsize,
    would_block: AtomicBool,
    closed: AtomicBool,
    written_log: Mutex<Vec<u8>>,
}

impl Default for TcpSocketSimDriver {
    fn default() -> Self {
        Self::new()
    }
}

impl TcpSocketSimDriver {
    pub fn new() -> Self {
        Self {
            next_write_cap: AtomicUsize::new(usize::MAX),
            would_block: AtomicBool::new(false),
            closed: AtomicBool::new(false),
            written_log: Mutex::new(Vec::new()),
        }
    }

    pub fn set_would_block(&self, block: bool) {
        self.would_block.store(block, Ordering::Release);
    }

    /// Limits each `try_write_now` call to at most `cap` bytes (`usize::MAX` = unlimited).
    pub fn set_write_cap(&self, cap: usize) {
        self.next_write_cap.store(cap, Ordering::Release);
    }

    pub fn take_written_bytes(&self) -> Vec<u8> {
        let mut g = lock_mutex(&self.written_log);
        core::mem::take(&mut *g)
    }

    pub fn written_snapshot(&self) -> Vec<u8> {
        lock_mutex(&self.written_log).clone()
    }
}

impl PortDriver for TcpSocketSimDriver {
    fn driver_name(&self) -> &'static str {
        "tcp_inet"
    }

    fn try_write_now(&self, data: &[u8]) -> SyncWriteOutcome {
        if self.closed.load(Ordering::Acquire) {
            return SyncWriteOutcome::Closed(0);
        }
        if self.would_block.load(Ordering::Acquire) {
            return SyncWriteOutcome::WouldBlock;
        }
        let cap = self.next_write_cap.load(Ordering::Acquire);
        if cap == 0 {
            return SyncWriteOutcome::WouldBlock;
        }
        if cap >= data.len() {
            lock_mutex(&self.written_log).extend_from_slice(data);
            SyncWriteOutcome::Completed
        } else {
            let chunk = data.get(..cap).unwrap_or(data);
            lock_mutex(&self.written_log).extend_from_slice(chunk);
            SyncWriteOutcome::Partial {
                written: chunk.len(),
            }
        }
    }

    fn control(&self, command: u32, data: &[u8]) -> Result<Vec<u8>, u32> {
        if self.closed.load(Ordering::Acquire) {
            return Err(1);
        }
        let mut out = Vec::with_capacity(4 + data.len());
        out.extend_from_slice(&command.to_be_bytes());
        out.extend_from_slice(data);
        Ok(out)
    }

    fn call(&self, command: u32, data: &[u8]) -> Result<Vec<u8>, u32> {
        self.control(command, data)
    }

    fn close(&self) {
        self.closed.store(true, Ordering::Release);
    }
}

/// Zero-overhead in-memory nonblocking pipe/spawned-driver (`PipeDriver`).
pub struct PipeDriver {
    closed: AtomicBool,
    sink: Mutex<Vec<u8>>,
}

impl Default for PipeDriver {
    fn default() -> Self {
        Self::new()
    }
}

impl PipeDriver {
    pub fn new() -> Self {
        Self {
            closed: AtomicBool::new(false),
            sink: Mutex::new(Vec::new()),
        }
    }

    pub fn written_snapshot(&self) -> Vec<u8> {
        lock_mutex(&self.sink).clone()
    }
}

impl PortDriver for PipeDriver {
    fn driver_name(&self) -> &'static str {
        "pipe_drv"
    }

    fn try_write_now(&self, data: &[u8]) -> SyncWriteOutcome {
        if self.closed.load(Ordering::Acquire) {
            return SyncWriteOutcome::Closed(0);
        }
        lock_mutex(&self.sink).extend_from_slice(data);
        SyncWriteOutcome::Completed
    }

    fn control(&self, _command: u32, data: &[u8]) -> Result<Vec<u8>, u32> {
        if self.closed.load(Ordering::Acquire) {
            return Err(1);
        }
        Ok(data.to_vec())
    }

    fn call(&self, command: u32, data: &[u8]) -> Result<Vec<u8>, u32> {
        self.control(command, data)
    }

    fn close(&self) {
        self.closed.store(true, Ordering::Release);
    }
}

/// Monomorphized built-in driver dispatch (zero vtable hop on `TcpSocketSim` and `Pipe`).
pub enum PortDriverKind {
    TcpSocketSim(Arc<TcpSocketSimDriver>),
    Pipe(Arc<PipeDriver>),
    Custom(Box<dyn PortDriver>),
}

impl PortDriverKind {
    #[inline]
    pub fn driver_name(&self) -> &'static str {
        match self {
            Self::TcpSocketSim(d) => d.driver_name(),
            Self::Pipe(d) => d.driver_name(),
            Self::Custom(d) => d.driver_name(),
        }
    }

    #[inline]
    pub fn try_write_now(&self, data: &[u8]) -> SyncWriteOutcome {
        match self {
            Self::TcpSocketSim(d) => d.try_write_now(data),
            Self::Pipe(d) => d.try_write_now(data),
            Self::Custom(d) => d.try_write_now(data),
        }
    }

    #[inline]
    pub fn control(&self, command: u32, data: &[u8]) -> Result<Vec<u8>, u32> {
        match self {
            Self::TcpSocketSim(d) => d.control(command, data),
            Self::Pipe(d) => d.control(command, data),
            Self::Custom(d) => d.control(command, data),
        }
    }

    #[inline]
    pub fn call(&self, command: u32, data: &[u8]) -> Result<Vec<u8>, u32> {
        match self {
            Self::TcpSocketSim(d) => d.call(command, data),
            Self::Pipe(d) => d.call(command, data),
            Self::Custom(d) => d.call(command, data),
        }
    }

    #[inline]
    pub fn close(&self) {
        match self {
            Self::TcpSocketSim(d) => d.close(),
            Self::Pipe(d) => d.close(),
            Self::Custom(d) => d.close(),
        }
    }
}

// ============================================================================
// IoTrapHost Seam (`05-peripheral-rehosting-and-cutover-seam.md` §3.1)
// ============================================================================

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IoInterest {
    Read,
    Write,
    ReadWrite,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IoTrapTicket {
    pub ticket_id: u64,
    pub port_word: RawWord,
    pub owner_pid: RawWord,
    pub sched_home: u16,
    pub interest: IoInterest,
}

/// Per-scheduler I/O & port trap host bridging `PortTable` completions, `{inet_reply, ...}`,
/// active inbound packets, monitor `'DOWN'` / link `'EXIT'` signals, and single-scheduler
/// `SchedulerDoorbell` wakeups (`0` `Box<dyn Future>`, `0` broadcast wakeups).
pub trait IoTrapHost: Send + Sync {
    fn register_io_trap(&self, ticket: IoTrapTicket);
    fn complete_io_trap(
        &self,
        ticket_id: u64,
        port_word: RawWord,
        owner_pid: RawWord,
        sched_home: u16,
    );
    fn wake_home(&self, sched_home: u16);
    fn deliver_inet_reply(
        &self,
        target_pid: RawWord,
        port_word: RawWord,
        ok: bool,
        err_atom: Option<u32>,
    );
    fn deliver_port_data(
        &self,
        target_pid: RawWord,
        port_word: RawWord,
        format: PortPacketFormat,
        data: &[u8],
    );
    fn deliver_port_down(
        &self,
        watcher_pid: RawWord,
        ref_raw: RawWord,
        port_word: RawWord,
        reason_atom: u32,
    );
    fn deliver_port_exit(&self, linked_pid: RawWord, port_word: RawWord, reason_atom: u32);
    fn resume_busy_waiter(&self, waiter_pid: RawWord, port_word: RawWord);
}

#[inline]
fn build_bytes_into_slab(
    bytes: &[u8],
    words: &mut Vec<RawWord, OriginAlloc<Processes>>,
    shared_bins: &mut ProcBinVec,
) -> RawWord {
    if bytes.len() <= 64 {
        let idx = words.len();
        words.push(RawWord::heap_bin_header(bytes.len()));
        let (chunks, rem) = bytes.as_chunks::<8>();
        for chunk in chunks {
            words.push(RawWord(u64::from_le_bytes(*chunk)));
        }
        if !rem.is_empty() {
            let mut tail = [0u8; 8];
            for (d, s) in tail.iter_mut().zip(rem.iter()) {
                *d = *s;
            }
            words.push(RawWord(u64::from_le_bytes(tail)));
        }
        RawWord::direct(TAG_BOXED, SPACE_DETACHED, idx)
    } else {
        let bin_id = shared_bins.len() as u64;
        shared_bins.push(Arc::new(alloc_tracked_bin_box(bytes)));
        let idx = words.len();
        words.push(RawWord::refc_bin_header(bytes.len()));
        words.push(RawWord(bin_id));
        RawWord::direct(TAG_BOXED, SPACE_DETACHED, idx)
    }
}

/// Well-known atom IDs needed by [`DirectoryIoTrapHost`] to materialize OTP port tuples.
#[derive(Clone, Copy, Debug)]
pub struct PortAtomIds {
    pub inet_reply: u32,
    pub tcp: u32,
    pub data: u32,
    pub port: u32,
    pub down: u32,
    pub noproc: u32,
    pub normal: u32,
    pub closed: u32,
    pub busy_resume: u32,
}

/// Production [`IoTrapHost`] wired directly onto [`PidSlotDirectory`] (`SchedulerDoorbell`).
pub struct DirectoryIoTrapHost {
    pub dir: Arc<PidSlotDirectory>,
    pub atoms: PortAtomIds,
    pub wake_counts: Box<[AtomicUsize]>,
    pub active_traps: Mutex<Vec<IoTrapTicket>>,
}

impl DirectoryIoTrapHost {
    pub fn new(dir: Arc<PidSlotDirectory>, atoms: PortAtomIds) -> Self {
        let count = dir.num_schedulers();
        let mut wake_counts = Vec::with_capacity(count);
        for _ in 0..count {
            wake_counts.push(AtomicUsize::new(0));
        }
        Self {
            dir,
            atoms,
            wake_counts: wake_counts.into_boxed_slice(),
            active_traps: Mutex::new(Vec::new()),
        }
    }

    pub fn wake_count_for(&self, sched_home: u16) -> usize {
        self.wake_counts
            .get(sched_home as usize)
            .map_or(0, |c| c.load(Ordering::Acquire))
    }

    pub fn active_trap_count(&self) -> usize {
        lock_mutex(&self.active_traps).len()
    }
}

impl IoTrapHost for DirectoryIoTrapHost {
    fn register_io_trap(&self, ticket: IoTrapTicket) {
        lock_mutex(&self.active_traps).push(ticket);
    }

    fn complete_io_trap(
        &self,
        ticket_id: u64,
        _port_word: RawWord,
        _owner_pid: RawWord,
        sched_home: u16,
    ) {
        {
            let mut traps = lock_mutex(&self.active_traps);
            traps.retain(|t| t.ticket_id != ticket_id);
        }
        self.wake_home(sched_home);
    }

    fn wake_home(&self, sched_home: u16) {
        if let Some(cnt) = self.wake_counts.get(sched_home as usize) {
            cnt.fetch_add(1, Ordering::AcqRel);
        }
        if let Some(shard) = self.dir.shards.get(sched_home as usize) {
            shard.doorbell.notify();
        }
    }

    fn deliver_inet_reply(
        &self,
        target_pid: RawWord,
        port_word: RawWord,
        ok: bool,
        err_atom: Option<u32>,
    ) {
        let payload = if ok {
            DetachedTerm::InlineWords {
                root: RawWord::direct(TAG_TUPLE, SPACE_DETACHED, 0),
                len: 4,
                words: [
                    RawWord::tuple_header(3),
                    RawWord::atom(self.atoms.inet_reply),
                    port_word,
                    RawWord::atom(ATOM_OK),
                ],
            }
        } else {
            let reason_atom = err_atom.unwrap_or(self.atoms.closed);
            let mut words = Vec::with_capacity_in(7, OriginAlloc::new());
            words.push(RawWord::tuple_header(2));
            words.push(RawWord::atom(ATOM_ERROR));
            words.push(RawWord::atom(reason_atom));
            let err_tup = RawWord::direct(TAG_TUPLE, SPACE_DETACHED, 0);
            let outer_idx = words.len();
            words.push(RawWord::tuple_header(3));
            words.push(RawWord::atom(self.atoms.inet_reply));
            words.push(port_word);
            words.push(err_tup);
            DetachedTerm::Slab(ProcessSlab {
                words,
                shared_bins: Vec::new_in(OriginAlloc::new()),
                root: RawWord::direct(TAG_TUPLE, SPACE_DETACHED, outer_idx),
            })
        };
        let _ = self.dir.send_signal(
            target_pid,
            SignalEnvelope::Message {
                from: port_word,
                payload,
            },
        );
    }

    fn deliver_port_data(
        &self,
        target_pid: RawWord,
        port_word: RawWord,
        format: PortPacketFormat,
        data: &[u8],
    ) {
        let mut words = Vec::with_capacity_in(16, OriginAlloc::new());
        let mut shared_bins = Vec::new_in(OriginAlloc::new());
        let bin_ref = build_bytes_into_slab(data, &mut words, &mut shared_bins);
        let root_idx = match format {
            PortPacketFormat::PortData => {
                let inner_idx = words.len();
                words.push(RawWord::tuple_header(2));
                words.push(RawWord::atom(self.atoms.data));
                words.push(bin_ref);
                let inner = RawWord::direct(TAG_TUPLE, SPACE_DETACHED, inner_idx);
                let outer_idx = words.len();
                words.push(RawWord::tuple_header(2));
                words.push(port_word);
                words.push(inner);
                outer_idx
            }
            PortPacketFormat::TcpPacket => {
                let outer_idx = words.len();
                words.push(RawWord::tuple_header(3));
                words.push(RawWord::atom(self.atoms.tcp));
                words.push(port_word);
                words.push(bin_ref);
                outer_idx
            }
        };
        let payload = DetachedTerm::Slab(ProcessSlab {
            words,
            shared_bins,
            root: RawWord::direct(TAG_TUPLE, SPACE_DETACHED, root_idx),
        });
        let _ = self.dir.send_signal(
            target_pid,
            SignalEnvelope::Message {
                from: port_word,
                payload,
            },
        );
    }

    fn deliver_port_down(
        &self,
        watcher_pid: RawWord,
        ref_raw: RawWord,
        port_word: RawWord,
        reason_atom: u32,
    ) {
        let mut words = Vec::with_capacity_in(6, OriginAlloc::new());
        words.push(RawWord::tuple_header(5));
        words.push(RawWord::atom(self.atoms.down));
        words.push(ref_raw);
        words.push(RawWord::atom(self.atoms.port));
        words.push(port_word);
        words.push(RawWord::atom(reason_atom));
        let payload = DetachedTerm::Slab(ProcessSlab {
            words,
            shared_bins: Vec::new_in(OriginAlloc::new()),
            root: RawWord::direct(TAG_TUPLE, SPACE_DETACHED, 0),
        });
        let _ = self.dir.send_signal(
            watcher_pid,
            SignalEnvelope::Message {
                from: port_word,
                payload,
            },
        );
        if let Some((sched_home, _, _)) = watcher_pid.as_pid()
            && let Some(cnt) = self.wake_counts.get(sched_home as usize)
        {
            cnt.fetch_add(1, Ordering::AcqRel);
        }
    }

    fn deliver_port_exit(&self, linked_pid: RawWord, port_word: RawWord, reason_atom: u32) {
        let _ = self.dir.send_signal(
            linked_pid,
            SignalEnvelope::Exit {
                from: port_word,
                reason: DetachedTerm::immediate(RawWord::atom(reason_atom)),
                linked: true,
                direct_kill: false,
            },
        );
    }

    fn resume_busy_waiter(&self, waiter_pid: RawWord, port_word: RawWord) {
        let payload = DetachedTerm::InlineWords {
            root: RawWord::direct(TAG_TUPLE, SPACE_DETACHED, 0),
            len: 3,
            words: [
                RawWord::tuple_header(2),
                RawWord::atom(self.atoms.busy_resume),
                port_word,
                RawWord::nil(),
            ],
        };
        let _ = self.dir.send_signal(
            waiter_pid,
            SignalEnvelope::Message {
                from: port_word,
                payload,
            },
        );
        if let Some((sched_home, _, _)) = waiter_pid.as_pid() {
            self.wake_home(sched_home);
        }
    }
}

/// Recorded event emitted onto a [`LocalIoTrapHost`] for deterministic unit & probe testing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LocalPortEvent {
    InetReply {
        target_pid: RawWord,
        port_word: RawWord,
        ok: bool,
        err_atom: Option<u32>,
    },
    PortData {
        target_pid: RawWord,
        port_word: RawWord,
        format: PortPacketFormat,
        data: Vec<u8>,
    },
    PortDown {
        watcher_pid: RawWord,
        ref_raw: RawWord,
        port_word: RawWord,
        reason_atom: u32,
    },
    PortExit {
        linked_pid: RawWord,
        port_word: RawWord,
        reason_atom: u32,
    },
    BusyResume {
        waiter_pid: RawWord,
        port_word: RawWord,
    },
}

/// Zero-dependency deterministic [`IoTrapHost`] tracking per-scheduler wakeups, active tickets,
/// and delivered port signals.
pub struct LocalIoTrapHost {
    pub wake_counts: Box<[AtomicUsize]>,
    pub active_traps: Mutex<Vec<IoTrapTicket>>,
    pub events: Mutex<Vec<LocalPortEvent>>,
}

impl LocalIoTrapHost {
    pub fn new(num_schedulers: usize) -> Self {
        let count = num_schedulers.clamp(1, 1024);
        let mut wake_counts = Vec::with_capacity(count);
        for _ in 0..count {
            wake_counts.push(AtomicUsize::new(0));
        }
        Self {
            wake_counts: wake_counts.into_boxed_slice(),
            active_traps: Mutex::new(Vec::new()),
            events: Mutex::new(Vec::new()),
        }
    }

    pub fn wake_count_for(&self, sched_home: u16) -> usize {
        self.wake_counts
            .get(sched_home as usize)
            .map_or(0, |c| c.load(Ordering::Acquire))
    }

    pub fn take_events(&self) -> Vec<LocalPortEvent> {
        let mut g = lock_mutex(&self.events);
        core::mem::take(&mut *g)
    }

    pub fn active_trap_count(&self) -> usize {
        lock_mutex(&self.active_traps).len()
    }
}

impl IoTrapHost for LocalIoTrapHost {
    fn register_io_trap(&self, ticket: IoTrapTicket) {
        lock_mutex(&self.active_traps).push(ticket);
    }

    fn complete_io_trap(
        &self,
        ticket_id: u64,
        _port_word: RawWord,
        _owner_pid: RawWord,
        sched_home: u16,
    ) {
        {
            let mut traps = lock_mutex(&self.active_traps);
            traps.retain(|t| t.ticket_id != ticket_id);
        }
        self.wake_home(sched_home);
    }

    fn wake_home(&self, sched_home: u16) {
        if let Some(c) = self.wake_counts.get(sched_home as usize) {
            c.fetch_add(1, Ordering::AcqRel);
        }
    }

    fn deliver_inet_reply(
        &self,
        target_pid: RawWord,
        port_word: RawWord,
        ok: bool,
        err_atom: Option<u32>,
    ) {
        lock_mutex(&self.events).push(LocalPortEvent::InetReply {
            target_pid,
            port_word,
            ok,
            err_atom,
        });
    }

    fn deliver_port_data(
        &self,
        target_pid: RawWord,
        port_word: RawWord,
        format: PortPacketFormat,
        data: &[u8],
    ) {
        lock_mutex(&self.events).push(LocalPortEvent::PortData {
            target_pid,
            port_word,
            format,
            data: data.to_vec(),
        });
    }

    fn deliver_port_down(
        &self,
        watcher_pid: RawWord,
        ref_raw: RawWord,
        port_word: RawWord,
        reason_atom: u32,
    ) {
        lock_mutex(&self.events).push(LocalPortEvent::PortDown {
            watcher_pid,
            ref_raw,
            port_word,
            reason_atom,
        });
        if let Some((sched_home, _, _)) = watcher_pid.as_pid() {
            self.wake_home(sched_home);
        }
    }

    fn deliver_port_exit(&self, linked_pid: RawWord, port_word: RawWord, reason_atom: u32) {
        lock_mutex(&self.events).push(LocalPortEvent::PortExit {
            linked_pid,
            port_word,
            reason_atom,
        });
    }

    fn resume_busy_waiter(&self, waiter_pid: RawWord, port_word: RawWord) {
        lock_mutex(&self.events).push(LocalPortEvent::BusyResume {
            waiter_pid,
            port_word,
        });
        if let Some((sched_home, _, _)) = waiter_pid.as_pid() {
            self.wake_home(sched_home);
        }
    }
}

// ============================================================================
// Generational `PortTable`
// ============================================================================

struct PendingChunk {
    bytes: Vec<u8>,
    offset: usize,
    caller_pid: RawWord,
    emit_inet_reply: bool,
}

impl PendingChunk {
    #[inline]
    fn remaining(&self) -> &[u8] {
        self.bytes.get(self.offset..).unwrap_or(&[])
    }
}

struct PortSlotInner {
    alive: bool,
    sched_home: u16,
    generation: u16,
    local_id: u32,
    connected_owner: u64,
    links: Vec<u64>,
    monitors: Vec<(u64, RawWord)>,
    input_bytes: u64,
    output_bytes: u64,
    input_msgs: u64,
    output_msgs: u64,
    pending_output_bytes: usize,
    high_watermark: usize,
    low_watermark: usize,
    busy: bool,
    busy_waiters: VecDeque<u64>,
    pending_queue: VecDeque<PendingChunk>,
    inbound_queue: VecDeque<Vec<u8>>,
    inbound_bytes: usize,
    active_mode: ActiveMode,
    packet_format: PortPacketFormat,
    emit_inet_reply: bool,
    active_write_ticket: Option<u64>,
    driver: Option<PortDriverKind>,
}

struct PortSlot {
    /// Atomic snapshot for lock-free `lookup_probe`:
    /// `bit 63 = alive`, `bit 62 = busy`, `bits 52..62 = sched_home`, `bits 38..52 = gen`, `bits 0..32 = pending_bytes`.
    probe_meta: AtomicU64,
    probe_owner: AtomicU64,
    inner: Mutex<PortSlotInner>,
}

impl PortSlot {
    fn new_empty(local_id: u32) -> Self {
        Self {
            probe_meta: AtomicU64::new(0),
            probe_owner: AtomicU64::new(0),
            inner: Mutex::new(PortSlotInner {
                alive: false,
                sched_home: 0,
                generation: 1,
                local_id,
                connected_owner: 0,
                links: Vec::new(),
                monitors: Vec::new(),
                input_bytes: 0,
                output_bytes: 0,
                input_msgs: 0,
                output_msgs: 0,
                pending_output_bytes: 0,
                high_watermark: DEFAULT_HIGH_WATERMARK,
                low_watermark: DEFAULT_LOW_WATERMARK,
                busy: false,
                busy_waiters: VecDeque::new(),
                pending_queue: VecDeque::new(),
                inbound_queue: VecDeque::new(),
                inbound_bytes: 0,
                active_mode: ActiveMode::Passive,
                packet_format: PortPacketFormat::PortData,
                emit_inet_reply: false,
                active_write_ticket: None,
                driver: None,
            }),
        }
    }

    #[inline(always)]
    fn sync_probe(&self, inner: &PortSlotInner) {
        let meta = if inner.alive {
            (1u64 << 63)
                | ((inner.busy as u64) << 62)
                | (((inner.sched_home as u64) & 0x3FF) << 52)
                | (((inner.generation as u64) & 0x3FFF) << 38)
                | ((inner.pending_output_bytes as u64) & 0xFFFF_FFFF)
        } else {
            0
        };
        self.probe_owner
            .store(inner.connected_owner, Ordering::Release);
        self.probe_meta.store(meta, Ordering::Release);
    }
}

struct PortDir {
    slots: Vec<Arc<PortSlot>>,
    free_slots: Vec<(u32, u16)>,
}

/// Generational, ABA-safe, `#![forbid(unsafe_code)]` port directory and synchronous nonblocking
/// `PortDriver` engine.
pub struct PortTable {
    dir: RwLock<PortDir>,
    max_ports: usize,
    max_buffer_bytes: usize,
    next_ticket_id: AtomicU64,
    atom_noproc: u32,
    atom_closed: u32,
}

impl Default for PortTable {
    fn default() -> Self {
        Self::new(MAX_PORTS, MAX_PORT_BUFFER_BYTES, 0, 0)
    }
}

impl PortTable {
    pub fn new(
        max_ports: usize,
        max_buffer_bytes: usize,
        atom_noproc: u32,
        atom_closed: u32,
    ) -> Self {
        Self {
            dir: RwLock::new(PortDir {
                slots: Vec::new(),
                free_slots: Vec::new(),
            }),
            max_ports: max_ports.min(MAX_PORTS),
            max_buffer_bytes: max_buffer_bytes.min(MAX_PORT_BUFFER_BYTES),
            next_ticket_id: AtomicU64::new(1),
            atom_noproc,
            atom_closed,
        }
    }

    pub fn live_port_count(&self) -> usize {
        let dir = read_rw(&self.dir);
        dir.slots.len().saturating_sub(dir.free_slots.len())
    }

    fn slot_arc(&self, local_id: u32) -> Option<Arc<PortSlot>> {
        let dir = read_rw(&self.dir);
        dir.slots.get(local_id as usize).map(Arc::clone)
    }

    /// Lock-free `16 B` `(rax, rdx)` register-returned port probe (`0` `sret`, `0` bounds panic).
    #[inline(never)]
    pub fn lookup_probe(&self, port: RawWord) -> PortProbeResult {
        let Some((sched_home, generation, local_id)) = unpack_local_port(port) else {
            return PortProbeResult::NOT_FOUND;
        };
        let slot = {
            let dir = read_rw(&self.dir);
            let Some(arc) = dir.slots.get(local_id as usize) else {
                return PortProbeResult::NOT_FOUND;
            };
            Arc::clone(arc)
        };
        let meta = slot.probe_meta.load(Ordering::Acquire);
        if (meta >> 63) == 0 {
            return PortProbeResult::NOT_FOUND;
        }
        let slot_home = ((meta >> 52) & 0x3FF) as u16;
        let slot_gen = ((meta >> 38) & 0x3FFF) as u16;
        if slot_home != (sched_home & SCHED_MASK) || slot_gen != (generation & GEN_MASK) {
            return PortProbeResult::NOT_FOUND;
        }
        let owner = slot.probe_owner.load(Ordering::Acquire);
        PortProbeResult {
            packed_meta: meta,
            connected_owner: owner,
        }
    }

    /// `16 B` `(rax, rdx)` register-returned synchronous nonblocking `port_command` probe
    /// (`0` `sret` spill, `0` `panic_bounds_check` / `slice_index_fail`).
    #[inline(never)]
    pub fn port_command_sync_probe(
        &self,
        port: RawWord,
        data: &[u8],
        flags: u32,
    ) -> PortSyncProbeResult {
        let Some((sched_home, generation, local_id)) = unpack_local_port(port) else {
            return PortSyncProbeResult::pack(4, 0, 0);
        };
        let Some(slot) = self.slot_arc(local_id) else {
            return PortSyncProbeResult::pack(4, 0, 0);
        };
        let mut inner = lock_mutex(&slot.inner);
        if !inner.alive || inner.sched_home != sched_home || inner.generation != generation {
            return PortSyncProbeResult::pack(4, 0, 0);
        }
        if inner.pending_output_bytes.saturating_add(data.len()) > self.max_buffer_bytes {
            return PortSyncProbeResult::pack(5, 0, inner.pending_output_bytes);
        }
        let owner_raw = inner.connected_owner;
        let wants_inet = inner.emit_inet_reply || (flags & PORT_CMD_FLAG_INET_REPLY) != 0;
        if inner.busy {
            if (flags & PORT_CMD_FLAG_NOSUSPEND) != 0 {
                return PortSyncProbeResult::pack(2, 0, inner.pending_output_bytes);
            }
            if (flags & PORT_CMD_FLAG_FORCE) == 0 {
                inner.busy_waiters.push_back(owner_raw);
                return PortSyncProbeResult::pack(3, 0, inner.pending_output_bytes);
            }
            // FORCE with pending queue preserves strict FIFO order.
            if !inner.pending_queue.is_empty() {
                inner.pending_queue.push_back(PendingChunk {
                    bytes: data.to_vec(),
                    offset: 0,
                    caller_pid: RawWord(owner_raw),
                    emit_inet_reply: wants_inet,
                });
                inner.pending_output_bytes = inner.pending_output_bytes.saturating_add(data.len());
                inner.output_msgs = inner.output_msgs.saturating_add(1);
                slot.sync_probe(&inner);
                return PortSyncProbeResult::pack(1, 0, inner.pending_output_bytes);
            }
        }
        if inner.pending_output_bytes == 0
            && let Some(drv) = inner.driver.as_ref()
        {
            match drv.try_write_now(data) {
                SyncWriteOutcome::Completed => {
                    inner.output_bytes = inner.output_bytes.saturating_add(data.len() as u64);
                    inner.output_msgs = inner.output_msgs.saturating_add(1);
                    slot.sync_probe(&inner);
                    return PortSyncProbeResult::pack(0, data.len(), 0);
                }
                SyncWriteOutcome::Partial { written } => {
                    let written = written.min(data.len());
                    let rem = data.get(written..).unwrap_or(&[]);
                    inner.output_bytes = inner.output_bytes.saturating_add(written as u64);
                    inner.output_msgs = inner.output_msgs.saturating_add(1);
                    inner.pending_output_bytes =
                        inner.pending_output_bytes.saturating_add(rem.len());
                    inner.pending_queue.push_back(PendingChunk {
                        bytes: rem.to_vec(),
                        offset: 0,
                        caller_pid: RawWord(owner_raw),
                        emit_inet_reply: wants_inet,
                    });
                    if inner.pending_output_bytes >= inner.high_watermark {
                        inner.busy = true;
                    }
                    slot.sync_probe(&inner);
                    return PortSyncProbeResult::pack(1, written, inner.pending_output_bytes);
                }
                SyncWriteOutcome::WouldBlock => {
                    inner.output_msgs = inner.output_msgs.saturating_add(1);
                    inner.pending_output_bytes =
                        inner.pending_output_bytes.saturating_add(data.len());
                    inner.pending_queue.push_back(PendingChunk {
                        bytes: data.to_vec(),
                        offset: 0,
                        caller_pid: RawWord(owner_raw),
                        emit_inet_reply: wants_inet,
                    });
                    if inner.pending_output_bytes >= inner.high_watermark {
                        inner.busy = true;
                    }
                    slot.sync_probe(&inner);
                    return PortSyncProbeResult::pack(1, 0, inner.pending_output_bytes);
                }
                SyncWriteOutcome::Closed(_) => {
                    return PortSyncProbeResult::pack(6, 0, inner.pending_output_bytes);
                }
            }
        }
        PortSyncProbeResult::pack(1, 0, inner.pending_output_bytes)
    }

    /// Opens a new port slot with explicit `MAX_PORTS` `SystemLimit` enforcement.
    pub fn open_port(
        &self,
        sched_home: u16,
        owner_pid: RawWord,
        driver: PortDriverKind,
        config: PortConfig,
    ) -> Result<RawWord, PortError> {
        if owner_pid.as_pid().is_none() {
            return Err(PortError::BadArg);
        }
        let sched_home = sched_home & SCHED_MASK;
        let (slot_arc, local_id, generation) = {
            let mut dir = write_rw(&self.dir);
            if let Some((idx, gen_val)) = dir.free_slots.pop() {
                let Some(arc) = dir.slots.get(idx as usize).map(Arc::clone) else {
                    return Err(PortError::SystemLimit);
                };
                let g = if gen_val == 0 { 1 } else { gen_val & GEN_MASK };
                (arc, idx, g)
            } else {
                if dir.slots.len() >= self.max_ports {
                    return Err(PortError::SystemLimit);
                }
                let idx = dir.slots.len() as u32;
                let arc = Arc::new(PortSlot::new_empty(idx));
                dir.slots.push(Arc::clone(&arc));
                (arc, idx, 1)
            }
        };

        let mut inner = lock_mutex(&slot_arc.inner);
        inner.alive = true;
        inner.sched_home = sched_home;
        inner.generation = generation;
        inner.local_id = local_id;
        inner.connected_owner = owner_pid.0;
        inner.links.clear();
        inner.monitors.clear();
        inner.input_bytes = 0;
        inner.output_bytes = 0;
        inner.input_msgs = 0;
        inner.output_msgs = 0;
        inner.pending_output_bytes = 0;
        inner.high_watermark = config.high_watermark.max(1);
        inner.low_watermark = config.low_watermark.min(inner.high_watermark);
        inner.busy = false;
        inner.busy_waiters.clear();
        inner.pending_queue.clear();
        inner.inbound_queue.clear();
        inner.inbound_bytes = 0;
        inner.active_mode = config.active_mode;
        inner.packet_format = config.packet_format;
        inner.emit_inet_reply = config.emit_inet_reply;
        inner.active_write_ticket = None;
        inner.driver = Some(driver);
        slot_arc.sync_probe(&inner);

        Ok(pack_local_port(sched_home, generation, local_id))
    }

    /// Closes a port, bumps its 14-bit generation (never `0`), returns the slot to the free list,
    /// and delivers `{'DOWN', Ref, port, Port, Reason}` + `{'EXIT', Port, Reason}` signals.
    pub fn close_port(
        &self,
        port: RawWord,
        reason_atom: u32,
        host: &dyn IoTrapHost,
    ) -> Result<(), PortError> {
        let Some((sched_home, generation, local_id)) = unpack_local_port(port) else {
            return Err(PortError::BadArg);
        };
        let Some(slot) = self.slot_arc(local_id) else {
            return Err(PortError::BadArg);
        };

        let (links, monitors, waiters, driver, ticket, owner_pid) = {
            let mut inner = lock_mutex(&slot.inner);
            if !inner.alive || inner.sched_home != sched_home || inner.generation != generation {
                return Err(PortError::Closed);
            }
            inner.alive = false;
            let next_gen = next_non_zero_gen(inner.generation);
            inner.generation = next_gen;
            inner.busy = false;
            inner.pending_output_bytes = 0;
            inner.pending_queue.clear();
            inner.inbound_queue.clear();
            inner.inbound_bytes = 0;
            let links = core::mem::take(&mut inner.links);
            let monitors = core::mem::take(&mut inner.monitors);
            let waiters: Vec<u64> = inner.busy_waiters.drain(..).collect();
            let driver = inner.driver.take();
            let ticket = inner.active_write_ticket.take();
            let owner_pid = RawWord(inner.connected_owner);
            slot.sync_probe(&inner);

            let mut dir = write_rw(&self.dir);
            dir.free_slots.push((local_id, next_gen));
            (links, monitors, waiters, driver, ticket, owner_pid)
        };

        if let Some(drv) = driver {
            drv.close();
        }
        if let Some(tid) = ticket {
            let owner_home = owner_pid.as_pid().map(|(h, _, _)| h).unwrap_or(sched_home);
            host.complete_io_trap(tid, port, owner_pid, owner_home);
        }
        for linked_raw in links {
            host.deliver_port_exit(RawWord(linked_raw), port, reason_atom);
        }
        for (watcher_raw, ref_raw) in monitors {
            host.deliver_port_down(RawWord(watcher_raw), ref_raw, port, reason_atom);
        }
        for waiter_raw in waiters {
            host.resume_busy_waiter(RawWord(waiter_raw), port);
        }
        Ok(())
    }

    /// Synchronous nonblocking `port_command(Port, Data, Flags)`:
    /// - Fast path (`pending_output_bytes == 0` and `Completed`) executes inline with `0` trap tickets
    ///   and delivers immediate `{inet_reply, Port, ok}` when configured.
    /// - `Partial`/`WouldBlock` records `pending_output_bytes += remaining` (zero double-counting),
    ///   registers an `IoTrapTicket`, and wakes only `owner_home` on drain completion.
    /// - `PORT_CMD_FLAG_NOSUSPEND` returns `BusyFalse` when busy; `PORT_CMD_FLAG_FORCE` enqueues in
    ///   FIFO order without suspending.
    pub fn port_command(
        &self,
        port: RawWord,
        caller_pid: RawWord,
        data: &[u8],
        flags: u32,
        host: &dyn IoTrapHost,
    ) -> Result<PortCmdResult, PortError> {
        let Some((sched_home, generation, local_id)) = unpack_local_port(port) else {
            return Err(PortError::BadArg);
        };
        let Some(slot) = self.slot_arc(local_id) else {
            return Err(PortError::BadArg);
        };

        let mut close_reason: Option<u32> = None;
        let outcome = {
            let mut inner = lock_mutex(&slot.inner);
            if !inner.alive || inner.sched_home != sched_home || inner.generation != generation {
                return Err(PortError::BadArg);
            }
            if inner.pending_output_bytes.saturating_add(data.len()) > self.max_buffer_bytes {
                return Err(PortError::SystemLimit);
            }
            let wants_inet_reply = inner.emit_inet_reply || (flags & PORT_CMD_FLAG_INET_REPLY) != 0;

            if inner.busy {
                if (flags & PORT_CMD_FLAG_NOSUSPEND) != 0 {
                    return Ok(PortCmdResult::BusyFalse);
                }
                if (flags & PORT_CMD_FLAG_FORCE) == 0 {
                    inner.busy_waiters.push_back(caller_pid.0);
                    slot.sync_probe(&inner);
                    return Ok(PortCmdResult::BusySuspend);
                }
                // `FORCE` bypasses busy suspension while preserving strict FIFO output order!
                if !inner.pending_queue.is_empty() {
                    let ticket_id = match inner.active_write_ticket {
                        Some(id) => id,
                        None => {
                            let id = self.next_ticket_id.fetch_add(1, Ordering::Relaxed);
                            inner.active_write_ticket = Some(id);
                            let owner_pid = RawWord(inner.connected_owner);
                            let owner_home =
                                owner_pid.as_pid().map(|(h, _, _)| h).unwrap_or(sched_home);
                            host.register_io_trap(IoTrapTicket {
                                ticket_id: id,
                                port_word: port,
                                owner_pid,
                                sched_home: owner_home,
                                interest: IoInterest::Write,
                            });
                            id
                        }
                    };
                    inner.pending_queue.push_back(PendingChunk {
                        bytes: data.to_vec(),
                        offset: 0,
                        caller_pid,
                        emit_inet_reply: wants_inet_reply,
                    });
                    inner.pending_output_bytes =
                        inner.pending_output_bytes.saturating_add(data.len());
                    inner.output_msgs = inner.output_msgs.saturating_add(1);
                    slot.sync_probe(&inner);
                    return Ok(PortCmdResult::QueuedAsync {
                        ticket_id,
                        pending_bytes: inner.pending_output_bytes,
                    });
                }
            }

            if inner.pending_output_bytes == 0 && inner.pending_queue.is_empty() {
                let write_res = match inner.driver.as_ref() {
                    Some(drv) => drv.try_write_now(data),
                    None => return Err(PortError::Closed),
                };
                match write_res {
                    SyncWriteOutcome::Completed => {
                        inner.output_bytes = inner.output_bytes.saturating_add(data.len() as u64);
                        inner.output_msgs = inner.output_msgs.saturating_add(1);
                        slot.sync_probe(&inner);
                        if wants_inet_reply {
                            host.deliver_inet_reply(caller_pid, port, true, None);
                        }
                        return Ok(PortCmdResult::SyncOk);
                    }
                    SyncWriteOutcome::Partial { written } => {
                        let written = written.min(data.len());
                        let rem = data.get(written..).unwrap_or(&[]);
                        inner.output_bytes = inner.output_bytes.saturating_add(written as u64);
                        inner.output_msgs = inner.output_msgs.saturating_add(1);
                        inner.pending_output_bytes =
                            inner.pending_output_bytes.saturating_add(rem.len());
                        inner.pending_queue.push_back(PendingChunk {
                            bytes: rem.to_vec(),
                            offset: 0,
                            caller_pid,
                            emit_inet_reply: wants_inet_reply,
                        });
                        if inner.pending_output_bytes >= inner.high_watermark {
                            inner.busy = true;
                        }
                        let ticket_id = self.next_ticket_id.fetch_add(1, Ordering::Relaxed);
                        inner.active_write_ticket = Some(ticket_id);
                        let owner_pid = RawWord(inner.connected_owner);
                        let owner_home =
                            owner_pid.as_pid().map(|(h, _, _)| h).unwrap_or(sched_home);
                        host.register_io_trap(IoTrapTicket {
                            ticket_id,
                            port_word: port,
                            owner_pid,
                            sched_home: owner_home,
                            interest: IoInterest::Write,
                        });
                        slot.sync_probe(&inner);
                        return Ok(PortCmdResult::QueuedAsync {
                            ticket_id,
                            pending_bytes: inner.pending_output_bytes,
                        });
                    }
                    SyncWriteOutcome::WouldBlock => {
                        inner.output_msgs = inner.output_msgs.saturating_add(1);
                        inner.pending_output_bytes =
                            inner.pending_output_bytes.saturating_add(data.len());
                        inner.pending_queue.push_back(PendingChunk {
                            bytes: data.to_vec(),
                            offset: 0,
                            caller_pid,
                            emit_inet_reply: wants_inet_reply,
                        });
                        if inner.pending_output_bytes >= inner.high_watermark {
                            inner.busy = true;
                        }
                        let ticket_id = self.next_ticket_id.fetch_add(1, Ordering::Relaxed);
                        inner.active_write_ticket = Some(ticket_id);
                        let owner_pid = RawWord(inner.connected_owner);
                        let owner_home =
                            owner_pid.as_pid().map(|(h, _, _)| h).unwrap_or(sched_home);
                        host.register_io_trap(IoTrapTicket {
                            ticket_id,
                            port_word: port,
                            owner_pid,
                            sched_home: owner_home,
                            interest: IoInterest::Write,
                        });
                        slot.sync_probe(&inner);
                        return Ok(PortCmdResult::QueuedAsync {
                            ticket_id,
                            pending_bytes: inner.pending_output_bytes,
                        });
                    }
                    SyncWriteOutcome::Closed(r) => {
                        close_reason = Some(if r == 0 { self.atom_closed } else { r });
                        Err(PortError::Closed)
                    }
                }
            } else {
                // Pending bytes already queued (`!busy` or `FORCE` with non-empty queue) -> FIFO append!
                let ticket_id = match inner.active_write_ticket {
                    Some(id) => id,
                    None => {
                        let id = self.next_ticket_id.fetch_add(1, Ordering::Relaxed);
                        inner.active_write_ticket = Some(id);
                        let owner_pid = RawWord(inner.connected_owner);
                        let owner_home =
                            owner_pid.as_pid().map(|(h, _, _)| h).unwrap_or(sched_home);
                        host.register_io_trap(IoTrapTicket {
                            ticket_id: id,
                            port_word: port,
                            owner_pid,
                            sched_home: owner_home,
                            interest: IoInterest::Write,
                        });
                        id
                    }
                };
                inner.pending_queue.push_back(PendingChunk {
                    bytes: data.to_vec(),
                    offset: 0,
                    caller_pid,
                    emit_inet_reply: wants_inet_reply,
                });
                inner.pending_output_bytes = inner.pending_output_bytes.saturating_add(data.len());
                inner.output_msgs = inner.output_msgs.saturating_add(1);
                if inner.pending_output_bytes >= inner.high_watermark {
                    inner.busy = true;
                }
                slot.sync_probe(&inner);
                Ok(PortCmdResult::QueuedAsync {
                    ticket_id,
                    pending_bytes: inner.pending_output_bytes,
                })
            }
        };

        if let Some(reason) = close_reason {
            let _ = self.close_port(port, reason, host);
        }
        outcome
    }

    /// Reactor readiness callback draining queued outbound writes in strict FIFO order,
    /// resuming FIFO `busy_waiters` once `pending_output_bytes < low_watermark`, and waking
    /// **only** the owner's `sched_home` doorbell upon trap completion.
    pub fn on_io_writable(&self, port: RawWord, host: &dyn IoTrapHost) -> Result<usize, PortError> {
        let Some((sched_home, generation, local_id)) = unpack_local_port(port) else {
            return Err(PortError::BadArg);
        };
        let Some(slot) = self.slot_arc(local_id) else {
            return Err(PortError::BadArg);
        };

        let mut flushed_bytes = 0usize;
        let mut completed_replies: Vec<(RawWord, bool)> = Vec::new();
        let mut resumed_waiters: Vec<RawWord> = Vec::new();
        let mut completed_ticket: Option<(u64, RawWord, u16)> = None;
        let mut close_reason: Option<u32> = None;

        {
            let mut inner = lock_mutex(&slot.inner);
            if !inner.alive || inner.sched_home != sched_home || inner.generation != generation {
                return Err(PortError::Closed);
            }
            while let (Some(front), Some(drv)) =
                (inner.pending_queue.front(), inner.driver.as_ref())
            {
                let write_res = drv.try_write_now(front.remaining());
                match write_res {
                    SyncWriteOutcome::Completed => {
                        if let Some(chunk) = inner.pending_queue.pop_front() {
                            let rem_len = chunk.remaining().len();
                            inner.output_bytes = inner.output_bytes.saturating_add(rem_len as u64);
                            inner.pending_output_bytes =
                                inner.pending_output_bytes.saturating_sub(rem_len);
                            flushed_bytes = flushed_bytes.saturating_add(rem_len);
                            if chunk.emit_inet_reply {
                                completed_replies.push((chunk.caller_pid, true));
                            }
                        }
                    }
                    SyncWriteOutcome::Partial { written } => {
                        if let Some(front) = inner.pending_queue.front_mut() {
                            let rem_len = front.remaining().len();
                            let w = written.min(rem_len);
                            front.offset = front.offset.saturating_add(w);
                            inner.output_bytes = inner.output_bytes.saturating_add(w as u64);
                            inner.pending_output_bytes =
                                inner.pending_output_bytes.saturating_sub(w);
                            flushed_bytes = flushed_bytes.saturating_add(w);
                        }
                        break;
                    }
                    SyncWriteOutcome::WouldBlock => break,
                    SyncWriteOutcome::Closed(r) => {
                        close_reason = Some(if r == 0 { self.atom_closed } else { r });
                        break;
                    }
                }
            }

            if inner.busy && inner.pending_output_bytes < inner.low_watermark {
                inner.busy = false;
                while let Some(w_raw) = inner.busy_waiters.pop_front() {
                    resumed_waiters.push(RawWord(w_raw));
                }
            }

            if inner.pending_queue.is_empty()
                && let Some(tid) = inner.active_write_ticket.take()
            {
                let owner_pid = RawWord(inner.connected_owner);
                let owner_home = owner_pid.as_pid().map(|(h, _, _)| h).unwrap_or(sched_home);
                completed_ticket = Some((tid, owner_pid, owner_home));
            }
            slot.sync_probe(&inner);
        }

        if let Some(reason) = close_reason {
            let _ = self.close_port(port, reason, host);
            return Err(PortError::Closed);
        }

        for (caller_pid, ok) in completed_replies {
            host.deliver_inet_reply(caller_pid, port, ok, None);
        }
        for waiter_pid in resumed_waiters {
            host.resume_busy_waiter(waiter_pid, port);
        }
        if let Some((tid, owner_pid, owner_home)) = completed_ticket {
            host.complete_io_trap(tid, port, owner_pid, owner_home);
        } else if flushed_bytes > 0 {
            // Even partial drain delivers progress; if owner has no ticket completion yet, do not spuriously wake other homes.
        }
        Ok(flushed_bytes)
    }

    /// Transfers port ownership (`port_connect` / `gen_tcp:controlling_process`) from `caller_pid`
    /// to `new_owner_pid`. Atomically updates `connected_owner`, drains any buffered inbound packets
    /// eligible under `active_mode` directly to `new_owner_pid`, and wakes `new_owner_home` so
    /// no buffered or racing packet is ever stranded!
    pub fn connect_owner(
        &self,
        port: RawWord,
        caller_pid: RawWord,
        new_owner_pid: RawWord,
        host: &dyn IoTrapHost,
    ) -> Result<(), PortError> {
        let Some((sched_home, generation, local_id)) = unpack_local_port(port) else {
            return Err(PortError::BadArg);
        };
        let Some((new_owner_home, _, _)) = new_owner_pid.as_pid() else {
            return Err(PortError::BadArg);
        };
        let Some(slot) = self.slot_arc(local_id) else {
            return Err(PortError::BadArg);
        };

        let mut inner = lock_mutex(&slot.inner);
        if !inner.alive || inner.sched_home != sched_home || inner.generation != generation {
            return Err(PortError::Closed);
        }
        if inner.connected_owner != caller_pid.0 {
            return Err(PortError::NotOwner);
        }
        inner.connected_owner = new_owner_pid.0;
        let (delivered, had_active) =
            Self::drain_active_inbound_locked(&mut inner, port, new_owner_pid, host);
        slot.sync_probe(&inner);
        drop(inner);

        if had_active || delivered > 0 {
            host.wake_home(new_owner_home);
        }
        Ok(())
    }

    /// Updates `{active, Mode}` on `port` and wakes `owner_home` if buffered packets are waiting
    /// or delivered!
    pub fn set_active_mode(
        &self,
        port: RawWord,
        caller_pid: RawWord,
        mode: ActiveMode,
        host: &dyn IoTrapHost,
    ) -> Result<(), PortError> {
        let Some((sched_home, generation, local_id)) = unpack_local_port(port) else {
            return Err(PortError::BadArg);
        };
        let Some(slot) = self.slot_arc(local_id) else {
            return Err(PortError::BadArg);
        };

        let mut inner = lock_mutex(&slot.inner);
        if !inner.alive || inner.sched_home != sched_home || inner.generation != generation {
            return Err(PortError::Closed);
        }
        if inner.connected_owner != caller_pid.0 {
            return Err(PortError::NotOwner);
        }
        let had_buffered = !inner.inbound_queue.is_empty();
        inner.active_mode = mode;
        let owner_pid = RawWord(inner.connected_owner);
        let owner_home = owner_pid.as_pid().map(|(h, _, _)| h).unwrap_or(sched_home);
        let (delivered, _) = Self::drain_active_inbound_locked(&mut inner, port, owner_pid, host);
        slot.sync_probe(&inner);
        drop(inner);

        if delivered > 0 || (had_buffered && mode != ActiveMode::Passive) {
            host.wake_home(owner_home);
        }
        Ok(())
    }

    /// Pushes an inbound packet from the OS/driver into `port`.
    /// When active, delivers directly to `connected_owner` under the port lock and wakes
    /// `owner_home`; when passive, buffers into `inbound_queue` (bounded by `MAX_PORT_BUFFER_BYTES`).
    pub fn push_inbound_packet(
        &self,
        port: RawWord,
        data: &[u8],
        host: &dyn IoTrapHost,
    ) -> Result<(), PortError> {
        let Some((sched_home, generation, local_id)) = unpack_local_port(port) else {
            return Err(PortError::BadArg);
        };
        let Some(slot) = self.slot_arc(local_id) else {
            return Err(PortError::BadArg);
        };

        let mut inner = lock_mutex(&slot.inner);
        if !inner.alive || inner.sched_home != sched_home || inner.generation != generation {
            return Err(PortError::Closed);
        }
        if inner.inbound_bytes.saturating_add(data.len()) > self.max_buffer_bytes {
            return Err(PortError::SystemLimit);
        }
        inner.input_bytes = inner.input_bytes.saturating_add(data.len() as u64);
        inner.input_msgs = inner.input_msgs.saturating_add(1);

        let owner_pid = RawWord(inner.connected_owner);
        let owner_home = owner_pid.as_pid().map(|(h, _, _)| h).unwrap_or(sched_home);
        let format = inner.packet_format;

        match inner.active_mode {
            ActiveMode::Passive => {
                inner.inbound_bytes = inner.inbound_bytes.saturating_add(data.len());
                inner.inbound_queue.push_back(data.to_vec());
                slot.sync_probe(&inner);
                Ok(())
            }
            ActiveMode::True => {
                let (_, _) = Self::drain_active_inbound_locked(&mut inner, port, owner_pid, host);
                host.deliver_port_data(owner_pid, port, format, data);
                slot.sync_probe(&inner);
                drop(inner);
                host.wake_home(owner_home);
                Ok(())
            }
            ActiveMode::Once => {
                inner.inbound_bytes = inner.inbound_bytes.saturating_add(data.len());
                inner.inbound_queue.push_back(data.to_vec());
                let (delivered, _) =
                    Self::drain_active_inbound_locked(&mut inner, port, owner_pid, host);
                slot.sync_probe(&inner);
                drop(inner);
                if delivered > 0 {
                    host.wake_home(owner_home);
                }
                Ok(())
            }
            ActiveMode::Count(_) => {
                inner.inbound_bytes = inner.inbound_bytes.saturating_add(data.len());
                inner.inbound_queue.push_back(data.to_vec());
                let (delivered, _) =
                    Self::drain_active_inbound_locked(&mut inner, port, owner_pid, host);
                slot.sync_probe(&inner);
                drop(inner);
                if delivered > 0 {
                    host.wake_home(owner_home);
                }
                Ok(())
            }
        }
    }

    fn drain_active_inbound_locked(
        inner: &mut PortSlotInner,
        port: RawWord,
        owner_pid: RawWord,
        host: &dyn IoTrapHost,
    ) -> (usize, bool) {
        let mut delivered = 0usize;
        let is_active = inner.active_mode != ActiveMode::Passive;
        let format = inner.packet_format;
        loop {
            match inner.active_mode {
                ActiveMode::Passive => break,
                ActiveMode::True => {
                    let Some(pkt) = inner.inbound_queue.pop_front() else {
                        break;
                    };
                    inner.inbound_bytes = inner.inbound_bytes.saturating_sub(pkt.len());
                    host.deliver_port_data(owner_pid, port, format, &pkt);
                    delivered += 1;
                }
                ActiveMode::Once => {
                    let Some(pkt) = inner.inbound_queue.pop_front() else {
                        break;
                    };
                    inner.inbound_bytes = inner.inbound_bytes.saturating_sub(pkt.len());
                    inner.active_mode = ActiveMode::Passive;
                    host.deliver_port_data(owner_pid, port, format, &pkt);
                    delivered += 1;
                    break;
                }
                ActiveMode::Count(n) => {
                    if n == 0 {
                        inner.active_mode = ActiveMode::Passive;
                        break;
                    }
                    let Some(pkt) = inner.inbound_queue.pop_front() else {
                        break;
                    };
                    inner.inbound_bytes = inner.inbound_bytes.saturating_sub(pkt.len());
                    inner.active_mode = if n == 1 {
                        ActiveMode::Passive
                    } else {
                        ActiveMode::Count(n - 1)
                    };
                    host.deliver_port_data(owner_pid, port, format, &pkt);
                    delivered += 1;
                }
            }
        }
        (delivered, is_active)
    }

    /// Dequeues one buffered packet in `ActiveMode::Passive`.
    pub fn recv_passive(
        &self,
        port: RawWord,
        caller_pid: RawWord,
    ) -> Result<Option<Vec<u8>>, PortError> {
        let Some((sched_home, generation, local_id)) = unpack_local_port(port) else {
            return Err(PortError::BadArg);
        };
        let Some(slot) = self.slot_arc(local_id) else {
            return Err(PortError::BadArg);
        };
        let mut inner = lock_mutex(&slot.inner);
        if !inner.alive || inner.sched_home != sched_home || inner.generation != generation {
            return Err(PortError::Closed);
        }
        if inner.connected_owner != caller_pid.0 {
            return Err(PortError::NotOwner);
        }
        let pkt = inner.inbound_queue.pop_front();
        if let Some(ref p) = pkt {
            inner.inbound_bytes = inner.inbound_bytes.saturating_sub(p.len());
        }
        Ok(pkt)
    }

    pub fn link_port(
        &self,
        port: RawWord,
        pid: RawWord,
        host: &dyn IoTrapHost,
    ) -> Result<(), PortError> {
        let Some((sched_home, generation, local_id)) = unpack_local_port(port) else {
            return Err(PortError::BadArg);
        };
        let Some(slot) = self.slot_arc(local_id) else {
            host.deliver_port_exit(pid, port, self.atom_noproc);
            return Err(PortError::NoProc);
        };
        let mut inner = lock_mutex(&slot.inner);
        if !inner.alive || inner.sched_home != sched_home || inner.generation != generation {
            drop(inner);
            host.deliver_port_exit(pid, port, self.atom_noproc);
            return Err(PortError::NoProc);
        }
        if !inner.links.contains(&pid.0) {
            inner.links.push(pid.0);
        }
        Ok(())
    }

    pub fn unlink_port(&self, port: RawWord, pid: RawWord) -> Result<(), PortError> {
        let Some((sched_home, generation, local_id)) = unpack_local_port(port) else {
            return Err(PortError::BadArg);
        };
        let Some(slot) = self.slot_arc(local_id) else {
            return Ok(());
        };
        let mut inner = lock_mutex(&slot.inner);
        if inner.alive && inner.sched_home == sched_home && inner.generation == generation {
            inner.links.retain(|&p| p != pid.0);
        }
        Ok(())
    }

    /// Registers `erlang:monitor(port, Port)`. If `Port` is already closed/stale/unknown,
    /// immediately delivers `{'DOWN', Ref, port, Port, noproc}` and returns `false`.
    pub fn monitor_port(
        &self,
        port: RawWord,
        watcher_pid: RawWord,
        ref_raw: RawWord,
        host: &dyn IoTrapHost,
    ) -> bool {
        let Some((sched_home, generation, local_id)) = unpack_local_port(port) else {
            host.deliver_port_down(watcher_pid, ref_raw, port, self.atom_noproc);
            return false;
        };
        let Some(slot) = self.slot_arc(local_id) else {
            host.deliver_port_down(watcher_pid, ref_raw, port, self.atom_noproc);
            return false;
        };
        let mut inner = lock_mutex(&slot.inner);
        if !inner.alive || inner.sched_home != sched_home || inner.generation != generation {
            drop(inner);
            host.deliver_port_down(watcher_pid, ref_raw, port, self.atom_noproc);
            return false;
        }
        inner.monitors.push((watcher_pid.0, ref_raw));
        true
    }

    pub fn demonitor_port(&self, port: RawWord, watcher_pid: RawWord, ref_raw: RawWord) -> bool {
        let Some((sched_home, generation, local_id)) = unpack_local_port(port) else {
            return false;
        };
        let Some(slot) = self.slot_arc(local_id) else {
            return false;
        };
        let mut inner = lock_mutex(&slot.inner);
        if !inner.alive || inner.sched_home != sched_home || inner.generation != generation {
            return false;
        }
        let before = inner.monitors.len();
        inner
            .monitors
            .retain(|&(w, r)| !(w == watcher_pid.0 && r == ref_raw));
        inner.monitors.len() < before
    }

    pub fn port_info(&self, port: RawWord) -> Option<PortInfo> {
        let (sched_home, generation, local_id) = unpack_local_port(port)?;
        let slot = self.slot_arc(local_id)?;
        let inner = lock_mutex(&slot.inner);
        if !inner.alive || inner.sched_home != sched_home || inner.generation != generation {
            return None;
        }
        Some(PortInfo {
            port,
            sched_home: inner.sched_home,
            generation: inner.generation,
            local_id: inner.local_id,
            connected_owner: RawWord(inner.connected_owner),
            links: inner.links.iter().copied().map(RawWord).collect(),
            monitor_count: inner.monitors.len(),
            input_bytes: inner.input_bytes,
            output_bytes: inner.output_bytes,
            input_msgs: inner.input_msgs,
            output_msgs: inner.output_msgs,
            pending_output_bytes: inner.pending_output_bytes,
            high_watermark: inner.high_watermark,
            low_watermark: inner.low_watermark,
            busy: inner.busy,
            active_mode: inner.active_mode,
            busy_waiter_count: inner.busy_waiters.len(),
        })
    }

    pub fn port_control(&self, port: RawWord, cmd: u32, data: &[u8]) -> Result<Vec<u8>, PortError> {
        let Some((sched_home, generation, local_id)) = unpack_local_port(port) else {
            return Err(PortError::BadArg);
        };
        let Some(slot) = self.slot_arc(local_id) else {
            return Err(PortError::BadArg);
        };
        let inner = lock_mutex(&slot.inner);
        if !inner.alive || inner.sched_home != sched_home || inner.generation != generation {
            return Err(PortError::Closed);
        }
        let Some(drv) = inner.driver.as_ref() else {
            return Err(PortError::Closed);
        };
        drv.control(cmd, data).map_err(|_| PortError::BadArg)
    }

    pub fn port_call(&self, port: RawWord, cmd: u32, data: &[u8]) -> Result<Vec<u8>, PortError> {
        let Some((sched_home, generation, local_id)) = unpack_local_port(port) else {
            return Err(PortError::BadArg);
        };
        let Some(slot) = self.slot_arc(local_id) else {
            return Err(PortError::BadArg);
        };
        let inner = lock_mutex(&slot.inner);
        if !inner.alive || inner.sched_home != sched_home || inner.generation != generation {
            return Err(PortError::Closed);
        }
        let Some(drv) = inner.driver.as_ref() else {
            return Err(PortError::Closed);
        };
        drv.call(cmd, data).map_err(|_| PortError::BadArg)
    }
}
