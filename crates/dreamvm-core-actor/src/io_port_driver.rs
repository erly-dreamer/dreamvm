#![forbid(unsafe_code)]
#![allow(clippy::duplicated_attributes)]

//! `IoTrapHost`, generational `PortTable` (`IMM_PORT_TAG = 0x19`), and synchronous
//! nonblocking `PortDriver` engine.
//!
//! Key invariants:
//! - `#![forbid(unsafe_code)]`, zero `Box<dyn Future>`, zero Tokio runtime dependency.
//! - Generational `IMM_PORT_TAG` (`0x19`) local port encoding:
//!   `(gen: 14, local_id: 32)` with an ABA-safe `14`-bit slot generation. A
//!   slot's first port has generation `0`, so the port number
//!   (`gen << 32 | local_id`) that `#Port<0.N>` and the external format carry
//!   is the slot number until the slot is reused.
//! - `SystemLimit` caps slot count and bytes admitted to the table's port buffers.
//!   The caller supplies flattened command data.
//! - `port_command` completes inline when the output queue is empty and `command_from`
//!   returns `SyncWriteOutcome::Completed`, delivering `{inet_reply, Port, ok}`
//!   immediately when configured.
//! - `PORT_CMD_FLAG_NOSUSPEND` returns `BusyFalse` immediately when busy; `PORT_CMD_FLAG_FORCE`
//!   bypasses busy suspension while preserving strict FIFO output queue ordering.
//! - `connect_owner` and `set_active_mode` update the slot and take eligible buffered
//!   packets under its lock before delivering the batch in FIFO order.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, RwLock, RwLockReadGuard, RwLockWriteGuard};

use dreamvm_core_heap::binary::ON_HEAP_BIN_LIMIT;
use dreamvm_core_heap::region::{alloc_tracked_bin_box, pack_bytes_le_into_proc_vec};
use dreamvm_core_heap::{OriginAlloc, Processes};
use dreamvm_core_word::{
    ATOM_ERROR, ATOM_NORMAL, ATOM_OK, RawWord, SPACE_DETACHED, TAG_BOXED, TAG_TUPLE,
};

use crate::kernel::{
    DetachedTerm, PidSlotDirectory, ProcBinVec, ProcessSlab, SignalEnvelope, SlabCustody,
    flush_monitor_down_from_mailbox, read_local_ref_id,
};
use crate::port_trace::{self, PortTraceEvent, PortTracer};
use crate::{Actor, PortControlReply, PortControlTicket};

/// Hard VM-wide port table ceiling (`SystemLimit`), OTP's `ERTS_PTAB_MAX_SIZE`.
pub const MAX_PORTS: usize = 1 << 27;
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
pub(crate) fn lock_mutex<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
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

/// Packs `(gen: 14, local_id: 32)` into a `64`-bit `RawWord` with `IMM_PORT_TAG = 0x19`.
///
/// A port word names a slot, not a scheduler: the home scheduler is slot state, so a
/// port decoded from the wire (whose number carries only the id and generation, as
/// in OTP) is the same word as the one that was encoded.
#[inline(always)]
pub const fn pack_local_port(generation: u16, local_id: u32) -> RawWord {
    RawWord::port(local_id, generation)
}

/// Unpacks `(gen: u16, local_id: u32)` from an `IMM_PORT_TAG` `RawWord`.
#[inline(always)]
pub const fn unpack_local_port(word: RawWord) -> Option<(u16, u32)> {
    match word.as_port() {
        Some((local_id, generation)) => Some((generation, local_id)),
        None => None,
    }
}

#[inline(always)]
const fn bump_gen(cur: u16) -> u16 {
    cur.wrapping_add(1) & GEN_MASK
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

/// Synchronous nonblocking write outcome from a port driver.
#[derive(Debug)]
pub enum SyncWriteOutcome {
    /// The entire input was accepted and the command can retire.
    Completed,
    /// The accepted prefix leaves a nonempty suffix for the next writable notification.
    Partial {
        written: usize,
    },
    WouldBlock,
    Closed(u32),
    /// The driver ended its port while taking the command (`driver_exit` from
    /// its output callback). The table retires the port before it releases
    /// the slot and then sends the driver's last messages, so the command's
    /// caller, and anyone those messages wake, finds the port gone, as OTP's
    /// port is `EXITING` before `port_command/2` returns.
    ///
    /// Only from a command the table hands to the driver directly: a driver
    /// whose output the table queues does not return it.
    Exited(DriverExit),
}

/// How a driver ends its port from a command: see [`SyncWriteOutcome::Exited`]
/// and [`PortTable::exit_port_after`].
pub struct DriverExit {
    pub reason: DetachedTerm,
    /// `driver_exit` unlinks the connected process first; `driver_failure` does not.
    pub unlink_owner: bool,
    /// Delivers the messages the driver sent before ending the port.
    pub last: Box<dyn FnOnce(&LastWords<'_>) + Send>,
}

impl core::fmt::Debug for DriverExit {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("DriverExit")
            .field("reason", &self.reason)
            .field("unlink_owner", &self.unlink_owner)
            .finish_non_exhaustive()
    }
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
    /// `0` when absent/stale, otherwise `(1 << 63) | ((busy as u64) << 62) | ((sched_home as u64) << 52)
    /// | (generation << 38) | ((traced as u64) << 32) | (pending_bytes as u64 & 0xFFFF_FFFF)`.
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

    /// Whether some trace session traces the port.
    #[inline(always)]
    pub const fn is_traced(self) -> bool {
        ((self.packed_meta >> 32) & 1) != 0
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
    /// Processes monitoring the port, oldest first (`port_info(Port, monitored_by)`).
    pub monitored_by: Vec<RawWord>,
    /// Processes the port's driver monitors (`port_info(Port, monitors)`), one
    /// entry for each monitor.
    pub monitors: Vec<RawWord>,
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

/// How a driver answers a `port_control/3` it may finish off the scheduler.
#[derive(Debug)]
pub enum DriverControl {
    /// The reply, or the atom the call fails with.
    Ready(Result<Vec<u8>, u32>),
    /// The driver ends the call exactly once, also when the port closes first
    /// ([`DirectoryIoTrapHost::complete_port_control`]).
    Deferred { request_id: u64 },
}

/// A started `port_control/3` ([`PortTable::port_control_start`]).
#[derive(Debug)]
pub enum PortControlStart {
    Ready {
        reply: Vec<u8>,
        /// Whether the call answers a binary instead of a byte list.
        return_binary: bool,
    },
    /// The caller parks until the driver completes the call.
    Parked(PortControlTicket),
}

/// Sans-IO synchronous nonblocking port driver interface (`0` `Box<dyn Future>`).
pub trait PortDriver: Send + Sync {
    fn driver_name(&self) -> &'static str;
    fn try_write_now(&self, data: &[u8]) -> SyncWriteOutcome;
    fn control(&self, command: u32, data: &[u8]) -> Result<Vec<u8>, u32>;
    fn call(&self, command: u32, data: &[u8]) -> Result<Vec<u8>, u32>;
    fn close(&self);

    /// Whether `port_control/3` answers a binary (the driver set
    /// `PORT_CONTROL_FLAG_BINARY`) rather than the default byte list.
    fn control_returns_binary(&self) -> bool {
        false
    }

    /// Whether the driver is soft-busy capable (`ERL_DRV_FLAG_SOFT_BUSY`), so a `force`
    /// command may be queued while the port is busy.
    fn soft_busy(&self) -> bool {
        false
    }

    /// `port_control/3` from `caller`, for drivers that answer the calling process later
    /// (`driver_caller` in OTP). Defaults to [`Self::control`].
    fn control_from(&self, caller: RawWord, command: u32, data: &[u8]) -> Result<Vec<u8>, u32> {
        let _ = caller;
        self.control(command, data)
    }

    /// [`Self::control_from`] for a process that can park, so a driver may run
    /// a request that blocks off the scheduler. `tracers` are the sessions
    /// tracing the port, which then see the deferred reply.
    fn control_or_defer(
        &self,
        caller: RawWord,
        command: u32,
        data: &[u8],
        tracers: &[PortTracer],
    ) -> DriverControl {
        let _ = tracers;
        DriverControl::Ready(self.control_from(caller, command, data))
    }

    /// The table has retired the port and reports its close after this: answers
    /// the deferred `port_control/3` calls, which [`Self::flush`] or
    /// [`Self::retire`] failed. A reply that was ready first still goes out,
    /// traced to `tracers`, the sessions that traced the port until now. No
    /// table lock is held.
    fn abort_pending_controls(&self, tracers: &[PortTracer]) {
        let _ = tracers;
    }

    /// The processes the driver monitors (`driver_monitor_process`), one entry
    /// for each monitor. Runs under the port's lock, so it may only take locks
    /// that are never held while calling into the table.
    fn monitors(&self) -> Vec<RawWord> {
        Vec::new()
    }

    /// `port_command/2,3` from `caller`. Retries after a partial or blocked
    /// write pass `RawWord::NIL` and the remaining bytes. A command queued
    /// before its first driver call still passes its original caller.
    ///
    /// The table invokes this while it holds the
    /// port, and `tracers` is the port's trace-session snapshot captured under that
    /// hold, so a driver that reports its sends during the command traces them from
    /// the snapshot instead of re-entering the held port (`PortTable::tracing` would
    /// deadlock). The snapshot is current for the whole call: `set_tracing` takes
    /// the same hold. `host` is the table's host for the call: trace events go
    /// through it, in order with the `'receive'` event the table reported for the
    /// command. Defaults to [`Self::try_write_now`].
    fn command_from(
        &self,
        caller: RawWord,
        data: &[u8],
        tracers: &[PortTracer],
        host: &dyn IoTrapHost,
    ) -> SyncWriteOutcome {
        let _ = (caller, tracers, host);
        self.try_write_now(data)
    }

    /// Whether a driver that queues output itself has crossed its high watermark
    /// (`set_busy_port(Port, 1)`). The table asks after each accepted command; the driver
    /// clears the state with [`PortTable::set_port_busy`].
    fn output_busy(&self) -> bool {
        false
    }

    /// Bytes a driver that queues output itself still holds (`driver_sizeq`), which
    /// `port_info(Port, queue_size)` reports instead of the table's queue.
    fn queue_size(&self) -> Option<usize> {
        None
    }

    /// The port is exiting (any reason but `kill`) with output still queued. A driver
    /// that keeps writing it returns `true` and calls [`PortTable::finish_close`] once
    /// the queue is empty (`flush` callback); the default discards it.
    fn flush(&self) -> bool {
        false
    }

    /// The port ends without a [`Self::flush`] (`kill`, a driver ending its own
    /// port, or a stopping VM). The table still shows the port as live and
    /// holds its lock, so what the driver commits under a lock of its own
    /// comes either before the port is retired or not at all.
    fn retire(&self) {}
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
    fn soft_busy(&self) -> bool {
        true
    }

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
    pub fn control_from(&self, caller: RawWord, command: u32, data: &[u8]) -> Result<Vec<u8>, u32> {
        match self {
            Self::Custom(d) => d.control_from(caller, command, data),
            _ => self.control(command, data),
        }
    }

    #[inline]
    pub fn control_or_defer(
        &self,
        caller: RawWord,
        command: u32,
        data: &[u8],
        tracers: &[PortTracer],
    ) -> DriverControl {
        match self {
            Self::Custom(d) => d.control_or_defer(caller, command, data, tracers),
            _ => DriverControl::Ready(self.control(command, data)),
        }
    }

    #[inline]
    pub fn abort_pending_controls(&self, tracers: &[PortTracer]) {
        if let Self::Custom(d) = self {
            d.abort_pending_controls(tracers);
        }
    }

    #[inline]
    pub fn monitors(&self) -> Vec<RawWord> {
        match self {
            Self::Custom(d) => d.monitors(),
            _ => Vec::new(),
        }
    }

    #[inline]
    pub fn command_from(
        &self,
        caller: RawWord,
        data: &[u8],
        tracers: &[PortTracer],
        host: &dyn IoTrapHost,
    ) -> SyncWriteOutcome {
        match self {
            Self::Custom(d) => d.command_from(caller, data, tracers, host),
            _ => self.try_write_now(data),
        }
    }

    #[inline]
    pub fn output_busy(&self) -> bool {
        match self {
            Self::Custom(d) => d.output_busy(),
            _ => false,
        }
    }

    #[inline]
    pub fn queue_size(&self) -> Option<usize> {
        match self {
            Self::Custom(d) => d.queue_size(),
            _ => None,
        }
    }

    #[inline]
    pub fn flush(&self) -> bool {
        match self {
            Self::Custom(d) => d.flush(),
            _ => false,
        }
    }

    #[inline]
    pub fn retire(&self) {
        if let Self::Custom(d) = self {
            d.retire();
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
    pub fn soft_busy(&self) -> bool {
        match self {
            Self::TcpSocketSim(d) => d.soft_busy(),
            Self::Pipe(d) => d.soft_busy(),
            Self::Custom(d) => d.soft_busy(),
        }
    }

    #[inline]
    pub fn control_returns_binary(&self) -> bool {
        match self {
            Self::TcpSocketSim(d) => d.control_returns_binary(),
            Self::Pipe(d) => d.control_returns_binary(),
            Self::Custom(d) => d.control_returns_binary(),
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
// Port host notifications and write ticket registration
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
    /// Registers a ticket before the slot can retire it. Runs under the slot
    /// lock and must not reenter the port table for this port.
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
    /// Delivers a pre-built detached inbound port message (for example list-mode
    /// `{Port, {data, List}}` or line-mode `{Port, {data, {eol | noeol, Data}}}`)
    /// to `target_pid`.
    fn deliver_port_message(&self, target_pid: RawWord, port_word: RawWord, payload: DetachedTerm) {
        let _ = (target_pid, port_word, payload);
    }
    /// Delivers `{'DOWN', Ref, port, Object, Reason}`. `Object` is `port_word`, or
    /// `{Name, Node}` when `name` is the registered name the monitor was created with
    /// (`0` for a monitor by port).
    fn deliver_port_down(
        &self,
        watcher_pid: RawWord,
        mon_ref_id: u64,
        port_word: RawWord,
        name: u32,
        reason: &DetachedTerm,
    );
    fn deliver_port_exit(&self, linked_pid: RawWord, port_word: RawWord, reason_atom: u32);
    /// `deliver_port_exit` for an arbitrary exit reason (`exit(Port, Reason)`). The default
    /// serves hosts that only record atom reasons.
    fn deliver_port_exit_term(
        &self,
        linked_pid: RawWord,
        port_word: RawWord,
        reason: &DetachedTerm,
    ) {
        if let Some(reason_atom) = reason.as_atom() {
            self.deliver_port_exit(linked_pid, port_word, reason_atom);
        }
    }
    /// Enqueues the port's half of a link. Returns `false` when the process is gone.
    /// Owner transfer calls this under the slot lock. Implementations must not
    /// reenter the port table for this port.
    fn deliver_port_link(&self, linked_pid: RawWord, port_word: RawWord) -> bool;
    fn deliver_port_unlink(&self, linked_pid: RawWord, port_word: RawWord);
    fn deliver_port_status(&self, target_pid: RawWord, port_word: RawWord, status_atom: u32);
    fn resume_busy_waiter(&self, waiter_pid: RawWord, port_word: RawWord);
    /// Sends a traced port's event to its tracers.
    fn deliver_port_trace(&self, event: PortTraceEvent);
    /// The tracing a new port starts with (`trace(new_ports, ...)`).
    fn new_port_tracers(&self) -> Vec<PortTracer> {
        Vec::new()
    }
}

#[inline]
pub(crate) fn build_bytes_into_slab(
    bytes: &[u8],
    words: &mut Vec<RawWord, OriginAlloc<Processes>>,
    shared_bins: &mut ProcBinVec,
) -> RawWord {
    if bytes.len() <= ON_HEAP_BIN_LIMIT {
        let idx = words.len();
        words.push(RawWord::heap_bin_header(bytes.len()));
        pack_bytes_le_into_proc_vec(words, bytes);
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
    pub down: u32,
    pub noproc: u32,
    pub normal: u32,
    pub closed: u32,
    pub connected: u32,
    pub trace_ts: u32,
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

    /// Sends `sig` through `PidSlotDirectory::send_signal` (which already rings `shard.doorbell`
    /// once on enqueue) and records that single wakeup in `self.wake_counts` without ringing the
    /// doorbell a second time.
    #[inline]
    fn send_signal_counted(&self, target_pid: RawWord, sig: SignalEnvelope) -> bool {
        let sent = self.dir.send_signal(target_pid, sig);
        if sent
            && let Some((sched_home, _, _)) = target_pid.as_pid()
            && let Some(cnt) = self.wake_counts.get(sched_home as usize)
        {
            cnt.fetch_add(1, Ordering::AcqRel);
        }
        sent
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
                custody: SlabCustody::default(),
            })
        };
        let _ = self.send_signal_counted(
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
            custody: SlabCustody::default(),
        });
        let _ = self.send_signal_counted(
            target_pid,
            SignalEnvelope::Message {
                from: port_word,
                payload,
            },
        );
    }

    fn deliver_port_message(&self, target_pid: RawWord, port_word: RawWord, payload: DetachedTerm) {
        let _ = self.send_signal_counted(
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
        mon_ref_id: u64,
        port_word: RawWord,
        name: u32,
        reason: &DetachedTerm,
    ) {
        // The watcher's fold builds the DOWN, so a demonitored or flushed monitor
        // drops it just as it drops a process DOWN.
        let _ = self.send_signal_counted(
            watcher_pid,
            SignalEnvelope::Down {
                monitor_ref: mon_ref_id,
                dead_pid: port_word,
                named_target_atom: name,
                reason: reason.clone(),
            },
        );
    }

    fn deliver_port_exit(&self, linked_pid: RawWord, port_word: RawWord, reason_atom: u32) {
        let _ = self.send_signal_counted(
            linked_pid,
            SignalEnvelope::Exit {
                from: port_word,
                reason: DetachedTerm::immediate(RawWord::atom(reason_atom)),
                linked: true,
                direct_kill: false,
                seq_token: None,
            },
        );
    }

    fn deliver_port_exit_term(
        &self,
        linked_pid: RawWord,
        port_word: RawWord,
        reason: &DetachedTerm,
    ) {
        let _ = self.send_signal_counted(
            linked_pid,
            SignalEnvelope::Exit {
                from: port_word,
                reason: reason.clone(),
                linked: true,
                direct_kill: false,
                seq_token: None,
            },
        );
    }

    fn deliver_port_link(&self, linked_pid: RawWord, port_word: RawWord) -> bool {
        self.send_signal_counted(linked_pid, SignalEnvelope::Link { from: port_word })
    }

    fn deliver_port_unlink(&self, linked_pid: RawWord, port_word: RawWord) {
        let _ = self.send_signal_counted(
            linked_pid,
            SignalEnvelope::Unlink {
                from: port_word,
                unlink_id: 0,
            },
        );
    }

    fn deliver_port_status(&self, target_pid: RawWord, port_word: RawWord, status_atom: u32) {
        let payload = DetachedTerm::InlineWords {
            root: RawWord::direct(TAG_TUPLE, SPACE_DETACHED, 0),
            len: 3,
            words: [
                RawWord::tuple_header(2),
                port_word,
                RawWord::atom(status_atom),
                RawWord::nil(),
            ],
        };
        let _ = self.send_signal_counted(
            target_pid,
            SignalEnvelope::Message {
                from: port_word,
                payload,
            },
        );
    }

    fn resume_busy_waiter(&self, waiter_pid: RawWord, _port_word: RawWord) {
        let sent = self.send_signal_counted(waiter_pid, SignalEnvelope::PollHome);
        if !sent && let Some((sched_home, _, _)) = waiter_pid.as_pid() {
            self.wake_home(sched_home);
        }
    }

    fn new_port_tracers(&self) -> Vec<PortTracer> {
        if self.dir.monitor_flags.get() & crate::trace_registry::NEW_PORTS_TRACED == 0 {
            return Vec::new();
        }
        let mut tracers = lock_mutex(&self.dir.trace_registry).new_ports.clone();
        tracers.retain(|t| self.dir.is_alive_or_open(t.tracer));
        tracers
    }

    fn deliver_port_trace(&self, event: PortTraceEvent) {
        for trace in event.messages(&self.dir, self.atoms.trace_ts) {
            let _ = self.dir.send_signal(
                trace.tracer,
                SignalEnvelope::Message {
                    from: event.port,
                    payload: trace.payload,
                },
            );
        }
    }
}

/// One notification a closing port owes a process.
pub enum PortNotice {
    Exit {
        linked_pid: RawWord,
        port_word: RawWord,
        reason: DetachedTerm,
    },
    Down {
        watcher_pid: RawWord,
        mon_ref_id: u64,
        port_word: RawWord,
        name: u32,
        reason: DetachedTerm,
    },
    ResumeWaiter {
        waiter_pid: RawWord,
        port_word: RawWord,
    },
    Trace(PortTraceEvent),
}

/// An [`IoTrapHost`] that holds back the notices a closing port sends its links, monitors
/// and busy waiters, so the closer can deliver them after other signals. A dying process
/// closes its ports first, but OTP schedules the ports' exit signals (`FORCE_SCHED`), so the
/// process's own monitors hear of its death before its ports' monitors do.
pub struct DeferredIoTrapHost<'a> {
    inner: &'a dyn IoTrapHost,
    notices: Mutex<Vec<PortNotice>>,
}

impl<'a> DeferredIoTrapHost<'a> {
    pub fn new(inner: &'a dyn IoTrapHost) -> Self {
        Self {
            inner,
            notices: Mutex::new(Vec::new()),
        }
    }

    /// The notices held so far.
    pub fn into_notices(self) -> Vec<PortNotice> {
        self.notices
            .into_inner()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// Sends held notices through `host`.
pub fn deliver_port_notices(host: &dyn IoTrapHost, notices: Vec<PortNotice>) {
    for notice in notices {
        match notice {
            PortNotice::Exit {
                linked_pid,
                port_word,
                reason,
            } => host.deliver_port_exit_term(linked_pid, port_word, &reason),
            PortNotice::Down {
                watcher_pid,
                mon_ref_id,
                port_word,
                name,
                reason,
            } => host.deliver_port_down(watcher_pid, mon_ref_id, port_word, name, &reason),
            PortNotice::ResumeWaiter {
                waiter_pid,
                port_word,
            } => host.resume_busy_waiter(waiter_pid, port_word),
            PortNotice::Trace(event) => host.deliver_port_trace(event),
        }
    }
}

impl IoTrapHost for DeferredIoTrapHost<'_> {
    fn register_io_trap(&self, ticket: IoTrapTicket) {
        self.inner.register_io_trap(ticket);
    }
    fn complete_io_trap(
        &self,
        ticket_id: u64,
        port_word: RawWord,
        owner_pid: RawWord,
        sched_home: u16,
    ) {
        self.inner
            .complete_io_trap(ticket_id, port_word, owner_pid, sched_home);
    }
    fn wake_home(&self, sched_home: u16) {
        self.inner.wake_home(sched_home);
    }
    fn deliver_inet_reply(
        &self,
        target_pid: RawWord,
        port_word: RawWord,
        ok: bool,
        err_atom: Option<u32>,
    ) {
        self.inner
            .deliver_inet_reply(target_pid, port_word, ok, err_atom);
    }
    fn deliver_port_data(
        &self,
        target_pid: RawWord,
        port_word: RawWord,
        format: PortPacketFormat,
        data: &[u8],
    ) {
        self.inner
            .deliver_port_data(target_pid, port_word, format, data);
    }
    fn deliver_port_message(&self, target_pid: RawWord, port_word: RawWord, payload: DetachedTerm) {
        self.inner
            .deliver_port_message(target_pid, port_word, payload);
    }
    fn deliver_port_down(
        &self,
        watcher_pid: RawWord,
        mon_ref_id: u64,
        port_word: RawWord,
        name: u32,
        reason: &DetachedTerm,
    ) {
        lock_mutex(&self.notices).push(PortNotice::Down {
            watcher_pid,
            mon_ref_id,
            port_word,
            name,
            reason: reason.clone(),
        });
    }
    fn deliver_port_exit(&self, linked_pid: RawWord, port_word: RawWord, reason_atom: u32) {
        self.deliver_port_exit_term(
            linked_pid,
            port_word,
            &DetachedTerm::immediate(RawWord::atom(reason_atom)),
        );
    }
    fn deliver_port_exit_term(
        &self,
        linked_pid: RawWord,
        port_word: RawWord,
        reason: &DetachedTerm,
    ) {
        lock_mutex(&self.notices).push(PortNotice::Exit {
            linked_pid,
            port_word,
            reason: reason.clone(),
        });
    }
    fn deliver_port_link(&self, linked_pid: RawWord, port_word: RawWord) -> bool {
        self.inner.deliver_port_link(linked_pid, port_word)
    }
    fn deliver_port_unlink(&self, linked_pid: RawWord, port_word: RawWord) {
        self.inner.deliver_port_unlink(linked_pid, port_word);
    }
    fn deliver_port_status(&self, target_pid: RawWord, port_word: RawWord, status_atom: u32) {
        self.inner
            .deliver_port_status(target_pid, port_word, status_atom);
    }
    fn resume_busy_waiter(&self, waiter_pid: RawWord, port_word: RawWord) {
        lock_mutex(&self.notices).push(PortNotice::ResumeWaiter {
            waiter_pid,
            port_word,
        });
    }
    fn deliver_port_trace(&self, event: PortTraceEvent) {
        lock_mutex(&self.notices).push(PortNotice::Trace(event));
    }
    fn new_port_tracers(&self) -> Vec<PortTracer> {
        self.inner.new_port_tracers()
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
    PortMessage {
        target_pid: RawWord,
        port_word: RawWord,
    },
    PortDown {
        watcher_pid: RawWord,
        mon_ref_id: u64,
        port_word: RawWord,
        name: u32,
        reason_atom: u32,
    },
    PortExit {
        linked_pid: RawWord,
        port_word: RawWord,
        reason_atom: u32,
    },
    PortLink {
        linked_pid: RawWord,
        port_word: RawWord,
    },
    PortUnlink {
        linked_pid: RawWord,
        port_word: RawWord,
    },
    PortStatus {
        target_pid: RawWord,
        port_word: RawWord,
        status_atom: u32,
    },
    PortTrace {
        port_word: RawWord,
        what: u32,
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
        if let Some((sched_home, _, _)) = target_pid.as_pid() {
            self.wake_home(sched_home);
        }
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
        if let Some((sched_home, _, _)) = target_pid.as_pid() {
            self.wake_home(sched_home);
        }
    }

    fn deliver_port_message(
        &self,
        target_pid: RawWord,
        port_word: RawWord,
        _payload: DetachedTerm,
    ) {
        lock_mutex(&self.events).push(LocalPortEvent::PortMessage {
            target_pid,
            port_word,
        });
        if let Some((sched_home, _, _)) = target_pid.as_pid() {
            self.wake_home(sched_home);
        }
    }

    fn deliver_port_down(
        &self,
        watcher_pid: RawWord,
        mon_ref_id: u64,
        port_word: RawWord,
        name: u32,
        reason: &DetachedTerm,
    ) {
        // The recorder keeps atom reasons only, as it does for `'EXIT'`.
        let Some(reason_atom) = reason.as_atom() else {
            return;
        };
        lock_mutex(&self.events).push(LocalPortEvent::PortDown {
            watcher_pid,
            mon_ref_id,
            port_word,
            name,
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
        if let Some((sched_home, _, _)) = linked_pid.as_pid() {
            self.wake_home(sched_home);
        }
    }

    fn deliver_port_link(&self, linked_pid: RawWord, port_word: RawWord) -> bool {
        lock_mutex(&self.events).push(LocalPortEvent::PortLink {
            linked_pid,
            port_word,
        });
        if let Some((sched_home, _, _)) = linked_pid.as_pid() {
            self.wake_home(sched_home);
        }
        true
    }

    fn deliver_port_unlink(&self, linked_pid: RawWord, port_word: RawWord) {
        lock_mutex(&self.events).push(LocalPortEvent::PortUnlink {
            linked_pid,
            port_word,
        });
        if let Some((sched_home, _, _)) = linked_pid.as_pid() {
            self.wake_home(sched_home);
        }
    }

    fn deliver_port_status(&self, target_pid: RawWord, port_word: RawWord, status_atom: u32) {
        lock_mutex(&self.events).push(LocalPortEvent::PortStatus {
            target_pid,
            port_word,
            status_atom,
        });
        if let Some((sched_home, _, _)) = target_pid.as_pid() {
            self.wake_home(sched_home);
        }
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

    fn deliver_port_trace(&self, event: PortTraceEvent) {
        lock_mutex(&self.events).push(LocalPortEvent::PortTrace {
            port_word: event.port,
            what: event.what,
        });
    }
}

const ATOM_EINVAL: u32 = dreamvm_core_word::static_atom("einval");
const ATOM_CONTROL: u32 = dreamvm_core_word::static_atom("control");

/// A right-aligned `{packet, N}` header and the index where it starts.
/// Only unframed (`0`) and OTP's declared packet widths (`1`, `2`, `4`) are accepted.
fn packet_header(packet: u8, len: usize) -> Option<([u8; 4], usize)> {
    let (len, start) = match packet {
        0 => (0, 4),
        1 => (u32::from(u8::try_from(len).ok()?), 3),
        2 => (u32::from(u16::try_from(len).ok()?), 2),
        4 => (u32::try_from(len).ok()?, 0),
        _ => return None,
    };
    Some((len.to_be_bytes(), start))
}

/// Reports `{trace, Port, What, Args...}` to the sessions among `tracers` that trace `flag`.
fn trace(
    host: &dyn IoTrapHost,
    port: RawWord,
    tracers: &[PortTracer],
    flag: u32,
    what: u32,
    args: impl FnOnce() -> Vec<DetachedTerm>,
) {
    if let Some(event) = PortTraceEvent::new(port, tracers, flag, what, args) {
        host.deliver_port_trace(event);
    }
}

/// `trace_port_receive`: `{trace, Port, 'receive', {Caller, Request}}`.
fn trace_receive(
    host: &dyn IoTrapHost,
    port: RawWord,
    tracers: &[PortTracer],
    caller: RawWord,
    request: impl FnOnce() -> DetachedTerm,
) {
    trace(
        host,
        port,
        tracers,
        port_trace::flags::RECEIVE,
        port_trace::ATOM_RECEIVE,
        || {
            vec![port_trace::tuple_term(&[
                port_trace::word(caller),
                request(),
            ])]
        },
    );
}

/// `trace_port_send`: `{trace, Port, send, Msg, To}`.
fn trace_send(
    host: &dyn IoTrapHost,
    port: RawWord,
    tracers: &[PortTracer],
    to: RawWord,
    msg: impl FnOnce() -> DetachedTerm,
) {
    trace(
        host,
        port,
        tracers,
        port_trace::flags::SEND,
        port_trace::ATOM_SEND,
        || vec![msg(), port_trace::word(to)],
    );
}

/// The `send` of a `port_control/3` reply: `{Port, {control, Reply}}`.
fn control_reply_event(
    port: RawWord,
    tracers: &[PortTracer],
    caller: RawWord,
    reply: &[u8],
) -> Option<PortTraceEvent> {
    let (flag, what) = (port_trace::flags::SEND, port_trace::ATOM_SEND);
    PortTraceEvent::new(port, tracers, flag, what, || {
        let msg = port_trace::tuple_term(&[
            port_trace::word(port),
            port_trace::tuple_term(&[
                port_trace::word(RawWord::atom(ATOM_CONTROL)),
                port_trace::binary_term(reply),
            ]),
        ]);
        vec![msg, port_trace::word(caller)]
    })
}

impl DirectoryIoTrapHost {
    /// Ends the `port_control/3` call `request_id` a driver deferred for
    /// `caller`. The reply is traced to the sessions in `started`, which traced
    /// `port` when the call started, as far as those in `now` still do.
    /// Process tracers hear of it here, in the order the driver completes its
    /// calls and the port closes, whatever becomes of the caller. Only a
    /// scheduler can write to the others, so the caller's takes theirs along.
    pub fn complete_port_control(
        &self,
        port: RawWord,
        caller: RawWord,
        request_id: u64,
        outcome: Result<Vec<u8>, u32>,
        (started, now): (&[PortTracer], &[PortTracer]),
    ) {
        let mut traces = Vec::new();
        if let Ok(reply) = &outcome {
            let tracers: Vec<PortTracer> = started
                .iter()
                .filter_map(|t| {
                    let same = |n: &&PortTracer| (n.session, n.tracer) == (t.session, t.tracer);
                    let flags = t.flags & now.iter().find(same)?.flags;
                    Some(PortTracer { flags, ..*t })
                })
                .collect();
            if let Some(event) = control_reply_event(port, &tracers, caller, reply) {
                for trace in event.messages(&self.dir, self.atoms.trace_ts) {
                    if trace.tracer.as_pid().is_none() {
                        traces.push(trace);
                        continue;
                    }
                    let message = SignalEnvelope::Message {
                        from: port,
                        payload: trace.payload,
                    };
                    let _ = self.dir.send_signal(trace.tracer, message);
                }
            }
        }
        let complete = SignalEnvelope::PortControlComplete {
            request_id,
            reply: Box::new(PortControlReply { outcome, traces }),
        };
        let _ = self.dir.send_signal(caller, complete);
    }
}

/// `{connect, NewOwner}`, the request `port_sig_connect` reports.
fn connect_request(new_owner: RawWord) -> DetachedTerm {
    port_trace::tuple_term(&[
        port_trace::word(RawWord::atom(port_trace::ATOM_CONNECT)),
        port_trace::word(new_owner),
    ])
}

/// One post-unlock port delivery or trace effect staged in slot commit order so
/// concurrent inbound packets, owner transfers, and active-mode transitions keep
/// strict FIFO order without holding any mutex across external `IoTrapHost` callbacks.
enum PortDeliveryEffect {
    Trace(PortTraceEvent),
    Status {
        target: RawWord,
        port: RawWord,
        status_atom: u32,
    },
    Data {
        owner: RawWord,
        port: RawWord,
        format: PortPacketFormat,
        data: Vec<u8>,
    },
    Message {
        owner: RawWord,
        port: RawWord,
        payload: DetachedTerm,
    },
    WakeHome(u16),
}

fn push_delivery_effect(inner: &mut PortSlotInner, effect: PortDeliveryEffect) {
    inner.delivery_queue.push_back(effect);
    inner.delivery_enqueued_seq = inner.delivery_enqueued_seq.wrapping_add(1);
}

fn stage_data_delivery(
    inner: &mut PortSlotInner,
    port: RawWord,
    owner: RawWord,
    format: PortPacketFormat,
    data: Vec<u8>,
) {
    if let Some(event) = PortTraceEvent::new(
        port,
        &inner.tracers,
        port_trace::flags::SEND,
        port_trace::ATOM_SEND,
        || {
            vec![
                port_trace::data_message(port, format, &data),
                port_trace::word(owner),
            ]
        },
    ) {
        push_delivery_effect(inner, PortDeliveryEffect::Trace(event.data_send()));
    }
    push_delivery_effect(
        inner,
        PortDeliveryEffect::Data {
            owner,
            port,
            format,
            data,
        },
    );
}

// ============================================================================
// Generational `PortTable`
// ============================================================================

/// The last messages a driver sends as its port ends, from
/// [`PortTable::exit_port_after`] or [`PortTable::close_port_after`]. The port
/// no longer answers lookups; these deliver and trace as it would have.
pub struct LastWords<'a> {
    port: RawWord,
    owner: RawWord,
    format: PortPacketFormat,
    tracers: &'a [PortTracer],
    host: &'a dyn IoTrapHost,
}

impl LastWords<'_> {
    /// The port's trace sessions as it ended, for a driver that delivers and
    /// traces its own messages ([`PortTable::trace_send_snapshot`]).
    pub fn tracers(&self) -> &[PortTracer] {
        self.tracers
    }

    /// The process the port was connected to.
    pub fn owner(&self) -> RawWord {
        self.owner
    }

    /// A message from the port to `to`, traced as `send`.
    pub fn send(&self, to: RawWord, payload: DetachedTerm) {
        trace_send(self.host, self.port, self.tracers, to, || payload.clone());
        self.host.deliver_port_message(to, self.port, payload);
    }

    /// A message to the connected process, as [`PortTable::push_inbound_message`].
    pub fn message(&self, payload: DetachedTerm) {
        if let Some(event) = PortTraceEvent::new(
            self.port,
            self.tracers,
            port_trace::flags::SEND,
            port_trace::ATOM_SEND,
            || vec![payload.clone(), port_trace::word(self.owner)],
        ) {
            self.host.deliver_port_trace(event.data_send());
        }
        self.host
            .deliver_port_message(self.owner, self.port, payload);
    }

    /// `{Port, {data, Data}}` to the connected process in the port's packet
    /// format, as [`PortTable::push_inbound_packet`] on an active port.
    pub fn data(&self, data: &[u8]) {
        if let Some(event) = PortTraceEvent::new(
            self.port,
            self.tracers,
            port_trace::flags::SEND,
            port_trace::ATOM_SEND,
            || {
                vec![
                    port_trace::data_message(self.port, self.format, data),
                    port_trace::word(self.owner),
                ]
            },
        ) {
            self.host.deliver_port_trace(event.data_send());
        }
        self.host
            .deliver_port_data(self.owner, self.port, self.format, data);
    }
}

/// A port [`PortTable::retire_locked`] took out of service.
struct Retired {
    generation: u16,
    local_id: u32,
    next_gen: u16,
    links: Vec<u64>,
    monitors: Vec<PortMonitor>,
    waiters: Vec<u64>,
    driver: Option<Arc<PortDriverKind>>,
    ticket: Option<u64>,
    owner: RawWord,
    sched_home: u16,
    tracers: Vec<PortTracer>,
    /// The driver of a port that closes behind output it still writes.
    closing: Option<Arc<PortDriverKind>>,
    /// `Some(was_linked)` when the owner was unlinked.
    unlinked: Option<bool>,
    format: PortPacketFormat,
}

struct ClosingRetirement {
    driver: Option<Arc<PortDriverKind>>,
    next_gen: u16,
    pending_trace: Option<PortTraceEvent>,
    pending_ack: Option<(RawWord, u32)>,
}

struct PendingChunk {
    bytes: Vec<u8>,
    offset: usize,
    caller_pid: RawWord,
    started: bool,
    emit_inet_reply: bool,
}

impl PendingChunk {
    #[inline]
    fn remaining(&self) -> &[u8] {
        self.bytes.get(self.offset..).unwrap_or(&[])
    }
}

/// A process monitoring a port. `name` is the registered name the monitor was
/// created with, `0` when it was created by port identifier.
#[derive(Clone, Copy, Debug)]
struct PortMonitor {
    watcher: u64,
    monitor_ref: u64,
    name: u32,
}

struct PortSlotInner {
    alive: bool,
    /// Exited but still flushing its driver's output (`ERTS_PORT_SFLG_CLOSING`): the
    /// port is listed and answers `port_info`, and nothing else reaches it.
    closing: bool,
    sched_home: u16,
    generation: u16,
    local_id: u32,
    connected_owner: u64,
    links: Vec<u64>,
    monitors: Vec<PortMonitor>,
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
    driver: Option<Arc<PortDriverKind>>,
    /// The sessions tracing the port; empty while it is untraced.
    tracers: Vec<PortTracer>,
    /// Deferred `{Port, closed}` acknowledgement `(caller_pid, closed_atom)` from
    /// `Port ! {Owner, close}` while the driver is flushing queued output; delivered
    /// when `finish_close` retires this generation (`io.c:3528-3538`).
    pending_close_ack: Option<(RawWord, u32)>,
    /// Optional matching `'send'` trace event for `pending_close_ack`.
    pending_close_trace: Option<PortTraceEvent>,
    /// `true` while `terminate` / `port_close_msg` is publishing close-start
    /// effects (`trace_receive`, `complete_io_trap`, `trace(ATOM_CLOSED)`,
    /// linked `'EXIT'`, monitor `'DOWN'`, `resume_busy_waiter`) after starting a
    /// flushing close. While `true`, `finish_close` records
    /// `finish_close_pending` instead of retiring early so `drv.close()` and any
    /// deferred `{Port, closed}` are strictly ordered after close-start effects.
    close_start_in_progress: bool,
    finish_close_pending: bool,
    /// FIFO effects staged under `inner` and drained with zero locks held so
    /// external trace and delivery callbacks can safely re-enter the port.
    delivery_queue: VecDeque<PortDeliveryEffect>,
    delivery_enqueued_seq: u64,
    delivery_drained_seq: u64,
    draining_thread: Option<std::thread::ThreadId>,
}

struct PortSlot {
    /// Seqlock counter bracketing `probe_owner` + `probe_meta` updates under
    /// `inner` (even = stable, odd = update in progress) so optimistic
    /// `lookup_probe` reads always observe a coherent `(generation, owner)` pair.
    probe_seq: AtomicU64,
    /// Atomic snapshot for per-slot optimistic `lookup_probe`:
    /// `bit 63 = alive`, `bit 62 = busy`, `bits 52..62 = sched_home`, `bits 38..52 = gen`, `bits 0..32 = pending_bytes`.
    probe_meta: AtomicU64,
    probe_owner: AtomicU64,
    /// Notifies concurrent threads waiting for an active drainer to finish their
    /// staged delivery effects.
    delivery_cvar: Condvar,
    inner: Mutex<PortSlotInner>,
}

impl PortSlot {
    fn new_empty(local_id: u32) -> Self {
        Self {
            probe_seq: AtomicU64::new(0),
            probe_meta: AtomicU64::new(0),
            probe_owner: AtomicU64::new(0),
            delivery_cvar: Condvar::new(),
            inner: Mutex::new(PortSlotInner {
                alive: false,
                closing: false,
                sched_home: 0,
                generation: 0,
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
                tracers: Vec::new(),
                pending_close_ack: None,
                pending_close_trace: None,
                close_start_in_progress: false,
                finish_close_pending: false,
                delivery_queue: VecDeque::new(),
                delivery_enqueued_seq: 0,
                delivery_drained_seq: 0,
                draining_thread: None,
            }),
        }
    }

    /// Drains staged delivery/trace effects in strict slot-commit FIFO order
    /// without holding any mutex across `host` callbacks.
    ///
    /// Re-entrant calls on the thread currently draining this slot return
    /// immediately after enqueuing their effects; the outer drain loop delivers
    /// those effects in FIFO order before returning.
    fn drain_deliveries(&self, target_seq: u64, host: &dyn IoTrapHost) {
        let current = std::thread::current().id();
        let mut inner = lock_mutex(&self.inner);
        loop {
            if inner.delivery_drained_seq >= target_seq {
                return;
            }
            if inner.draining_thread == Some(current) {
                return;
            }
            if inner.draining_thread.is_none() {
                inner.draining_thread = Some(current);
                break;
            }
            inner = match self.delivery_cvar.wait(inner) {
                Ok(g) => g,
                Err(poisoned) => poisoned.into_inner(),
            };
        }

        struct DrainGuard<'a> {
            slot: &'a PortSlot,
            in_callback: bool,
        }
        impl Drop for DrainGuard<'_> {
            fn drop(&mut self) {
                let mut inner = lock_mutex(&self.slot.inner);
                if self.in_callback {
                    inner.delivery_drained_seq = inner.delivery_drained_seq.wrapping_add(1);
                }
                inner.draining_thread = None;
                self.slot.delivery_cvar.notify_all();
            }
        }

        let mut guard = DrainGuard {
            slot: self,
            in_callback: false,
        };
        loop {
            let Some(effect) = inner.delivery_queue.pop_front() else {
                inner.draining_thread = None;
                self.delivery_cvar.notify_all();
                core::mem::forget(guard);
                return;
            };
            guard.in_callback = true;
            drop(inner);
            match effect {
                PortDeliveryEffect::Trace(event) => host.deliver_port_trace(event),
                PortDeliveryEffect::Status {
                    target,
                    port,
                    status_atom,
                } => host.deliver_port_status(target, port, status_atom),
                PortDeliveryEffect::Data {
                    owner,
                    port,
                    format,
                    data,
                } => host.deliver_port_data(owner, port, format, &data),
                PortDeliveryEffect::Message {
                    owner,
                    port,
                    payload,
                } => host.deliver_port_message(owner, port, payload),
                PortDeliveryEffect::WakeHome(home) => host.wake_home(home),
            }
            inner = lock_mutex(&self.inner);
            guard.in_callback = false;
            inner.delivery_drained_seq = inner.delivery_drained_seq.wrapping_add(1);
        }
    }

    #[inline(always)]
    fn sync_probe(&self, inner: &PortSlotInner) {
        let meta = if inner.alive {
            (1u64 << 63)
                | ((inner.busy as u64) << 62)
                | (((inner.sched_home as u64) & 0x3FF) << 52)
                | (((inner.generation as u64) & 0x3FFF) << 38)
                | ((!inner.tracers.is_empty() as u64) << 32)
                | ((inner.pending_output_bytes as u64) & 0xFFFF_FFFF)
        } else {
            0
        };
        let seq = self.probe_seq.load(Ordering::Relaxed);
        self.probe_seq.store(seq.wrapping_add(1), Ordering::Relaxed);
        core::sync::atomic::fence(Ordering::Release);
        self.probe_owner
            .store(inner.connected_owner, Ordering::Relaxed);
        self.probe_meta.store(meta, Ordering::Relaxed);
        self.probe_seq.store(seq.wrapping_add(2), Ordering::Release);
    }
}

struct PortDir {
    slots: Vec<Arc<PortSlot>>,
    free_slots: Vec<(u32, u16)>,
}

/// An unpublished slot reservation in a [`PortTable`].
///
/// Capacity (`max_ports`) is already reserved, so no concurrent open can
/// exceed the table limit or claim this `(local_id, generation)`. Until
/// [`Self::publish`] succeeds, the slot remains invisible to `live_ports`,
/// `lookup_probe`, `port_info`, and external close/exit signals. Dropping the
/// reservation without publishing returns the slot silently.
pub struct PortReservation<'a> {
    table: &'a PortTable,
    slot: Option<Arc<PortSlot>>,
    local_id: u32,
    generation: u16,
    sched_home: u16,
    owner_pid: RawWord,
}

impl PortReservation<'_> {
    /// Returns the port identifier reserved for this slot.
    #[inline]
    #[must_use]
    pub const fn port(&self) -> RawWord {
        pack_local_port(self.generation, self.local_id)
    }

    /// Publishes the reserved slot with `driver` and `config`, establishing
    /// the reciprocal `owner_pid <-> port` link through `host`.
    ///
    /// Returns [`PortError::NoProc`] and releases the slot silently if `host`
    /// refuses the reciprocal link.
    pub fn publish(
        mut self,
        driver: PortDriverKind,
        config: PortConfig,
        host: &dyn IoTrapHost,
    ) -> Result<RawWord, PortError> {
        let Some(slot_arc) = self.slot.take() else {
            return Err(PortError::BadArg);
        };
        let port = pack_local_port(self.generation, self.local_id);
        // Read before the slot lock: a port tracer's liveness reads the table.
        let tracers = host.new_port_tracers();
        let admitted = {
            let mut inner = lock_mutex(&slot_arc.inner);
            if !host.deliver_port_link(self.owner_pid, port) {
                false
            } else {
                inner.alive = true;
                inner.sched_home = self.sched_home;
                inner.generation = self.generation;
                inner.local_id = self.local_id;
                inner.connected_owner = self.owner_pid.0;
                inner.links.clear();
                inner.links.push(self.owner_pid.0);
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
                inner.closing = false;
                inner.pending_close_ack = None;
                inner.pending_close_trace = None;
                inner.close_start_in_progress = false;
                inner.finish_close_pending = false;
                inner.driver = Some(Arc::new(driver));
                inner.tracers = tracers;
                slot_arc.sync_probe(&inner);
                true
            }
        };
        if !admitted {
            let mut next_gen = (self.generation.wrapping_add(1)) & GEN_MASK;
            if next_gen == 0 {
                next_gen = 1;
            }
            write_rw(&self.table.dir)
                .free_slots
                .push((self.local_id, next_gen));
            return Err(PortError::NoProc);
        }
        Ok(port)
    }
}

impl Drop for PortReservation<'_> {
    fn drop(&mut self) {
        if self.slot.take().is_some() {
            write_rw(&self.table.dir)
                .free_slots
                .push((self.local_id, self.generation));
        }
    }
}

/// Generational, ABA-safe, `#![forbid(unsafe_code)]` port directory and synchronous nonblocking
/// `PortDriver` engine.
pub struct PortTable {
    dir: RwLock<PortDir>,
    max_ports: AtomicUsize,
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
            max_ports: AtomicUsize::new(max_ports.min(MAX_PORTS)),
            max_buffer_bytes: max_buffer_bytes.min(MAX_PORT_BUFFER_BYTES),
            next_ticket_id: AtomicU64::new(1),
            atom_noproc,
            atom_closed,
        }
    }

    pub fn max_ports(&self) -> usize {
        self.max_ports.load(Ordering::Acquire)
    }

    pub fn set_max_ports(&self, max_ports: usize) {
        self.max_ports
            .store(max_ports.clamp(1, MAX_PORTS), Ordering::Release);
    }

    pub fn live_port_count(&self) -> usize {
        let dir = read_rw(&self.dir);
        dir.slots.len().saturating_sub(dir.free_slots.len())
    }

    pub fn live_ports(&self) -> Vec<RawWord> {
        let slots: Vec<Arc<PortSlot>> = {
            let dir = read_rw(&self.dir);
            dir.slots.clone()
        };
        let mut out = Vec::new();
        for slot in slots {
            let inner = lock_mutex(&slot.inner);
            if inner.alive || inner.closing {
                out.push(pack_local_port(inner.generation, inner.local_id));
            }
        }
        out
    }

    pub fn port_driver_name(&self, port: RawWord) -> Option<&'static str> {
        let (generation, local_id) = unpack_local_port(port)?;
        let slot = self.slot_arc(local_id)?;
        let inner = lock_mutex(&slot.inner);
        if !(inner.alive || inner.closing) || inner.generation != generation {
            return None;
        }
        inner.driver.as_ref().map(|d| d.driver_name())
    }

    fn slot_arc(&self, local_id: u32) -> Option<Arc<PortSlot>> {
        let dir = read_rw(&self.dir);
        dir.slots.get(local_id as usize).map(Arc::clone)
    }

    /// `16 B` `(rax, rdx)` register-returned port probe (`0` `sret`, `0` bounds panic).
    /// Acquires the directory read lock to look up the slot handle, then performs
    /// optimistic per-slot seqlock reads (retrying while a writer updates the slot)
    /// so `packed_meta` and `connected_owner` always come from one consistent publication.
    #[inline(never)]
    pub fn lookup_probe(&self, port: RawWord) -> PortProbeResult {
        let Some((generation, local_id)) = unpack_local_port(port) else {
            return PortProbeResult::NOT_FOUND;
        };
        let slot = {
            let dir = read_rw(&self.dir);
            let Some(arc) = dir.slots.get(local_id as usize) else {
                return PortProbeResult::NOT_FOUND;
            };
            Arc::clone(arc)
        };
        loop {
            let s1 = slot.probe_seq.load(Ordering::Acquire);
            if (s1 & 1) != 0 {
                core::hint::spin_loop();
                continue;
            }
            let meta = slot.probe_meta.load(Ordering::Relaxed);
            let owner = slot.probe_owner.load(Ordering::Relaxed);
            core::sync::atomic::fence(Ordering::Acquire);
            let s2 = slot.probe_seq.load(Ordering::Relaxed);
            if s1 != s2 {
                continue;
            }
            if (meta >> 63) == 0 {
                return PortProbeResult::NOT_FOUND;
            }
            let slot_gen = ((meta >> 38) & 0x3FFF) as u16;
            if slot_gen != (generation & GEN_MASK) {
                return PortProbeResult::NOT_FOUND;
            }
            return PortProbeResult {
                packed_meta: meta,
                connected_owner: owner,
            };
        }
    }

    /// Reserves an unpublished port slot with explicit `MAX_PORTS` `SystemLimit`
    /// enforcement. The slot stays invisible to `live_ports`, `lookup_probe`,
    /// `port_info`, and external signals until [`PortReservation::publish`]
    /// succeeds; dropping the reservation releases capacity silently.
    pub fn reserve_port(
        &self,
        sched_home: u16,
        owner_pid: RawWord,
    ) -> Result<PortReservation<'_>, PortError> {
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
                (arc, idx, gen_val & GEN_MASK)
            } else {
                if dir.slots.len() >= self.max_ports() {
                    return Err(PortError::SystemLimit);
                }
                let idx = dir.slots.len() as u32;
                let arc = Arc::new(PortSlot::new_empty(idx));
                dir.slots.push(Arc::clone(&arc));
                (arc, idx, 0)
            }
        };
        Ok(PortReservation {
            table: self,
            slot: Some(slot_arc),
            local_id,
            generation,
            sched_home,
            owner_pid,
        })
    }

    /// Opens a new port slot with explicit `MAX_PORTS` `SystemLimit` enforcement and
    /// bidirectionally links `owner_pid <-> port` matching OTP `open_port/2`.
    ///
    /// Rolls back the reserved slot and returns [`PortError::NoProc`] if the host
    /// rejects reciprocal link admission for `owner_pid`.
    pub fn open_port(
        &self,
        sched_home: u16,
        owner_pid: RawWord,
        driver: PortDriverKind,
        config: PortConfig,
        host: &dyn IoTrapHost,
    ) -> Result<RawWord, PortError> {
        self.reserve_port(sched_home, owner_pid)?
            .publish(driver, config, host)
    }

    /// Closes a port, bumps its 14-bit generation (never `0`), returns the slot to the free list,
    /// and delivers `{'DOWN', Ref, port, Port, Reason}` + `{'EXIT', Port, Reason}` signals.
    pub fn close_port(
        &self,
        port: RawWord,
        reason_atom: u32,
        host: &dyn IoTrapHost,
    ) -> Result<(), PortError> {
        self.close_port_with_reason(
            port,
            &DetachedTerm::immediate(RawWord::atom(reason_atom)),
            host,
        )
    }

    /// Closes `port` with an arbitrary exit reason (`erlang:exit(Port, Reason)`), which its
    /// links and monitors observe.
    pub fn close_port_with_reason(
        &self,
        port: RawWord,
        reason: &DetachedTerm,
        host: &dyn IoTrapHost,
    ) -> Result<(), PortError> {
        self.terminate(port, reason, true, false, host, |_| {})
    }

    /// [`Self::close_port_with_reason`] for a driver that ends its own port after
    /// its last messages (`driver_report_exit` and the line buffer before
    /// `driver_failure_eof`). See [`Self::exit_port_after`] for `last`.
    pub fn close_port_after(
        &self,
        port: RawWord,
        reason: &DetachedTerm,
        host: &dyn IoTrapHost,
        last: impl FnOnce(&LastWords<'_>),
    ) -> Result<(), PortError> {
        self.terminate(port, reason, true, false, host, last)
    }

    /// Closes `port` at once with `reason`, discarding queued output: `exit(Port, kill)`
    /// and a driver ending its own port (`driver_exit`).
    pub fn close_port_now(
        &self,
        port: RawWord,
        reason: &DetachedTerm,
        host: &dyn IoTrapHost,
    ) -> Result<(), PortError> {
        self.terminate(port, reason, false, false, host, |_| {})
    }

    /// A driver ending its own port after sending its last messages
    /// (`driver_exit` / `driver_failure` after `driver_output_term`): closes `port`
    /// at once with `reason`, discarding queued output, and with `unlink_owner`
    /// first unlinks the connected process so only other links hear the exit.
    ///
    /// `last` delivers the driver's messages through [`LastWords`]. It runs after
    /// the port stops answering lookups and before the unlink, `'EXIT'` and
    /// `'DOWN'` signals: every receiver sees the messages first, and a process
    /// acting on one finds the port gone, as in OTP, where the port is `EXITING`
    /// by the time the driver callback that sent them returns. When `port` is no
    /// longer live, `last` does not run and the call answers `BadArg`.
    pub fn exit_port_after(
        &self,
        port: RawWord,
        reason: &DetachedTerm,
        unlink_owner: bool,
        host: &dyn IoTrapHost,
        last: impl FnOnce(&LastWords<'_>),
    ) -> Result<(), PortError> {
        self.terminate(port, reason, false, unlink_owner, host, last)
    }

    /// Ends a port that [`PortDriver::flush`] kept closing, once its output is written.
    pub fn finish_close(&self, port: RawWord, host: &dyn IoTrapHost) {
        let Some((generation, local_id)) = unpack_local_port(port) else {
            return;
        };
        let Some(slot) = self.slot_arc(local_id) else {
            return;
        };
        let retired = {
            let mut inner = lock_mutex(&slot.inner);
            if !inner.closing || inner.generation != generation {
                return;
            }
            if inner.close_start_in_progress {
                inner.finish_close_pending = true;
                return;
            }
            Self::take_closing_retirement(&slot, &mut inner)
        };
        self.complete_closing_retirement(port, local_id, &slot, retired, host);
    }

    fn take_closing_retirement(slot: &PortSlot, inner: &mut PortSlotInner) -> ClosingRetirement {
        inner.closing = false;
        inner.finish_close_pending = false;
        inner.pending_output_bytes = 0;
        inner.pending_queue.clear();
        let next_gen = bump_gen(inner.generation);
        inner.generation = next_gen;
        let pending_trace = inner.pending_close_trace.take();
        let pending_ack = inner.pending_close_ack.take();
        slot.sync_probe(inner);
        ClosingRetirement {
            driver: inner.driver.take(),
            next_gen,
            pending_trace,
            pending_ack,
        }
    }

    fn complete_closing_retirement(
        &self,
        port: RawWord,
        local_id: u32,
        slot: &PortSlot,
        retired: ClosingRetirement,
        host: &dyn IoTrapHost,
    ) {
        let ClosingRetirement {
            driver,
            next_gen,
            pending_trace,
            pending_ack,
        } = retired;
        if let Some(drv) = driver {
            drv.close();
        }
        // Stage `{Port, closed}` (and its `'send'` trace) only after `drv.close()`
        // finishes so no concurrent drainer can deliver `{Port, closed}` ahead of
        // driver shutdown or close-start effects.
        let target_seq = if let Some((caller_pid, status_atom)) = pending_ack {
            let mut inner = lock_mutex(&slot.inner);
            if let Some(event) = pending_trace {
                push_delivery_effect(&mut inner, PortDeliveryEffect::Trace(event));
            }
            push_delivery_effect(
                &mut inner,
                PortDeliveryEffect::Status {
                    target: caller_pid,
                    port,
                    status_atom,
                },
            );
            Some(inner.delivery_enqueued_seq)
        } else {
            None
        };
        write_rw(&self.dir).free_slots.push((local_id, next_gen));
        if let Some(seq) = target_seq {
            slot.drain_deliveries(seq, host);
        }
    }

    fn complete_close_start(
        &self,
        port: RawWord,
        generation: u16,
        local_id: u32,
        slot: &PortSlot,
        host: &dyn IoTrapHost,
    ) {
        let retired = {
            let mut inner = lock_mutex(&slot.inner);
            inner.close_start_in_progress = false;
            if inner.finish_close_pending && inner.closing && inner.generation == generation {
                Some(Self::take_closing_retirement(slot, &mut inner))
            } else {
                None
            }
        };
        if let Some(retired) = retired {
            self.complete_closing_retirement(port, local_id, slot, retired, host);
        }
    }

    /// Retires `port`, runs `last` (see [`Self::exit_port_after`]), then delivers
    /// the unlink to an unlinked owner and the exit to links, monitors and busy
    /// waiters.
    fn terminate(
        &self,
        port: RawWord,
        reason: &DetachedTerm,
        flush: bool,
        unlink_owner: bool,
        host: &dyn IoTrapHost,
        last: impl FnOnce(&LastWords<'_>),
    ) -> Result<(), PortError> {
        let Some((generation, local_id)) = unpack_local_port(port) else {
            return Err(PortError::BadArg);
        };
        let Some(slot) = self.slot_arc(local_id) else {
            return Err(PortError::BadArg);
        };
        let retired = {
            let mut inner = lock_mutex(&slot.inner);
            if !inner.alive || inner.generation != generation {
                return Err(PortError::BadArg);
            }
            Self::retire_locked(&slot, &mut inner, flush, unlink_owner)
        };
        self.publish_retired(port, &slot, retired, reason, host, last);
        Ok(())
    }

    /// Takes a live port out of service under its slot lock: lookups fail from
    /// here on. [`Self::publish_retired`] delivers the effects after the lock.
    fn retire_locked(
        slot: &PortSlot,
        inner: &mut PortSlotInner,
        flush: bool,
        unlink_owner: bool,
    ) -> Retired {
        inner.alive = false;
        let owner = inner.connected_owner;
        let unlink = unlink_owner && RawWord(owner).as_pid().is_some();
        let owner_was_linked = unlink && inner.links.contains(&owner);
        if unlink {
            inner.links.retain(|&p| p != owner);
        }
        let closing = match &inner.driver {
            Some(driver) if flush => driver.flush(),
            Some(driver) => {
                driver.retire();
                false
            }
            None => false,
        };
        inner.closing = closing;
        inner.close_start_in_progress = closing;
        inner.finish_close_pending = false;
        inner.pending_close_ack = None;
        inner.pending_close_trace = None;
        let generation = inner.generation;
        let next_gen = if closing {
            generation
        } else {
            bump_gen(generation)
        };
        inner.generation = next_gen;
        inner.busy = false;
        if !closing {
            inner.pending_output_bytes = 0;
            inner.pending_queue.clear();
        }
        inner.inbound_queue.clear();
        inner.inbound_bytes = 0;
        let retired = Retired {
            generation,
            local_id: inner.local_id,
            next_gen,
            links: core::mem::take(&mut inner.links),
            monitors: core::mem::take(&mut inner.monitors),
            waiters: inner.busy_waiters.drain(..).collect(),
            driver: if closing { None } else { inner.driver.take() },
            ticket: inner.active_write_ticket.take(),
            owner: RawWord(owner),
            sched_home: inner.sched_home,
            tracers: core::mem::take(&mut inner.tracers),
            closing: inner.driver.as_ref().filter(|_| closing).cloned(),
            unlinked: unlink.then_some(owner_was_linked),
            format: inner.packet_format,
        };
        slot.sync_probe(inner);
        retired
    }

    /// Delivers what retiring a port leaves to do, with no lock held: `last`,
    /// the owner's unlink, the driver's close, the `closed` trace, `'EXIT'` to
    /// links and `'DOWN'` to monitors, then the busy waiters.
    fn publish_retired(
        &self,
        port: RawWord,
        slot: &PortSlot,
        retired: Retired,
        reason: &DetachedTerm,
        host: &dyn IoTrapHost,
        last: impl FnOnce(&LastWords<'_>),
    ) {
        let Retired {
            generation,
            local_id,
            next_gen,
            links,
            monitors,
            waiters,
            driver,
            ticket,
            owner,
            sched_home,
            tracers,
            closing,
            unlinked,
            format,
        } = retired;
        if let Some(drv) = driver.as_ref().or(closing.as_ref()) {
            drv.abort_pending_controls(&tracers);
        }
        last(&LastWords {
            port,
            owner,
            format,
            tracers: &tracers,
            host,
        });
        if let Some(was_linked) = unlinked {
            host.deliver_port_unlink(owner, port);
            // `port_unlink`: only a removed link is reported.
            if was_linked {
                trace(
                    host,
                    port,
                    &tracers,
                    port_trace::flags::PORTS,
                    port_trace::ATOM_GETTING_UNLINKED,
                    || vec![port_trace::word(owner)],
                );
            }
        }

        if driver.is_some() {
            write_rw(&self.dir).free_slots.push((local_id, next_gen));
        }

        if let Some(drv) = driver {
            drv.close();
        }
        if let Some(tid) = ticket {
            let owner_home = owner.as_pid().map(|(h, _, _)| h).unwrap_or(sched_home);
            host.complete_io_trap(tid, port, owner, owner_home);
        }
        trace(
            host,
            port,
            &tracers,
            port_trace::flags::PORTS,
            port_trace::ATOM_CLOSED,
            || vec![reason.clone()],
        );
        for linked_raw in links {
            host.deliver_port_exit_term(RawWord(linked_raw), port, reason);
        }
        for m in monitors {
            host.deliver_port_down(RawWord(m.watcher), m.monitor_ref, port, m.name, reason);
        }
        for waiter_raw in waiters {
            host.resume_busy_waiter(RawWord(waiter_raw), port);
        }
        if closing.is_some() {
            self.complete_close_start(port, generation, local_id, slot, host);
        }
    }

    /// Closes `port` via OTP message-signal protocol (`Port ! {Owner, close}`), delivering
    /// linked `'EXIT'` / monitor `'DOWN'` with `normal` followed by `{Port, closed}` to `Owner`.
    pub fn port_close_msg(
        &self,
        port: RawWord,
        caller_pid: RawWord,
        atom_normal: u32,
        atom_closed: u32,
        host: &dyn IoTrapHost,
    ) -> Result<(), PortError> {
        let Some((generation, local_id)) = unpack_local_port(port) else {
            return Err(PortError::BadArg);
        };
        let Some(slot) = self.slot_arc(local_id) else {
            return Err(PortError::BadArg);
        };

        let (
            next_gen,
            links,
            monitors,
            waiters,
            driver,
            ticket,
            owner_pid,
            sched_home,
            tracers,
            flushing,
        ) = {
            let mut inner = lock_mutex(&slot.inner);
            let sched_home = inner.sched_home;
            if !inner.alive || inner.generation != generation {
                return Err(PortError::BadArg);
            }
            if inner.connected_owner != caller_pid.0 {
                return Err(PortError::NotOwner);
            }
            inner.alive = false;
            // Like `terminate`, a driver with eligible queued output keeps writing
            // it out before the port stops: it stays installed and the slot stays
            // listed until its [`PortTable::finish_close`]. A driver without
            // eligible output stops now and discards it.
            let flushing = inner.driver.as_ref().filter(|d| d.flush()).cloned();
            let closing = flushing.is_some();
            inner.closing = closing;
            inner.close_start_in_progress = closing;
            inner.finish_close_pending = false;
            let tracers = core::mem::take(&mut inner.tracers);
            if closing {
                // Defer `{Port, closed}` until `finish_close` retires this
                // generation after queued output drains (`io.c:3528-3538`).
                inner.pending_close_ack = Some((caller_pid, atom_closed));
                inner.pending_close_trace = PortTraceEvent::new(
                    port,
                    &tracers,
                    port_trace::flags::SEND,
                    port_trace::ATOM_SEND,
                    || {
                        vec![
                            port_trace::word(RawWord::atom(atom_closed)),
                            port_trace::word(caller_pid),
                        ]
                    },
                );
            } else {
                inner.pending_close_ack = None;
                inner.pending_close_trace = None;
            }
            let next_gen = if closing {
                inner.generation
            } else {
                bump_gen(inner.generation)
            };
            inner.generation = next_gen;
            inner.busy = false;
            if !inner.closing {
                inner.pending_output_bytes = 0;
                inner.pending_queue.clear();
            }
            inner.inbound_queue.clear();
            inner.inbound_bytes = 0;
            let links = core::mem::take(&mut inner.links);
            let monitors = core::mem::take(&mut inner.monitors);
            let waiters: Vec<u64> = inner.busy_waiters.drain(..).collect();
            let driver = if closing { None } else { inner.driver.take() };
            let ticket = inner.active_write_ticket.take();
            let owner_pid = RawWord(inner.connected_owner);
            slot.sync_probe(&inner);
            (
                next_gen, links, monitors, waiters, driver, ticket, owner_pid, sched_home, tracers,
                flushing,
            )
        };

        if driver.is_some() {
            write_rw(&self.dir).free_slots.push((local_id, next_gen));
        }

        if let Some(drv) = driver.as_ref().or(flushing.as_ref()) {
            drv.abort_pending_controls(&tracers);
        }
        // `Port ! {Owner, close}`: `call_deliver_port_exit` reports the request,
        // then the port reports its close and the `closed` reply (the bare atom).
        trace_receive(host, port, &tracers, caller_pid, || {
            port_trace::word(RawWord::atom(port_trace::ATOM_CLOSE))
        });
        if let Some(drv) = driver {
            drv.close();
        }
        if let Some(tid) = ticket {
            let owner_home = owner_pid.as_pid().map(|(h, _, _)| h).unwrap_or(sched_home);
            host.complete_io_trap(tid, port, owner_pid, owner_home);
        }
        trace(
            host,
            port,
            &tracers,
            port_trace::flags::PORTS,
            port_trace::ATOM_CLOSED,
            || vec![port_trace::word(RawWord::atom(atom_normal))],
        );
        if flushing.is_none() {
            trace_send(host, port, &tracers, caller_pid, || {
                port_trace::word(RawWord::atom(atom_closed))
            });
        }
        for linked_raw in links {
            host.deliver_port_exit(RawWord(linked_raw), port, atom_normal);
        }
        let normal = DetachedTerm::immediate(RawWord::atom(atom_normal));
        for m in monitors {
            host.deliver_port_down(RawWord(m.watcher), m.monitor_ref, port, m.name, &normal);
        }
        for waiter_raw in waiters {
            host.resume_busy_waiter(RawWord(waiter_raw), port);
        }
        if flushing.is_some() {
            self.complete_close_start(port, generation, local_id, &slot, host);
        } else {
            host.deliver_port_status(caller_pid, port, atom_closed);
        }
        Ok(())
    }

    /// Propagates a linked process termination across any ports linked to `dead_pid`
    /// (`erts_deliver_port_exit` semantics: closes the port with `reason` if
    /// `dead_pid == connected_owner` or `reason` is not `normal`; otherwise removes `dead_pid`
    /// from `links` and keeps the port alive).
    pub fn on_linked_process_exit(
        &self,
        dead_pid: RawWord,
        reason: &DetachedTerm,
        host: &dyn IoTrapHost,
    ) -> usize {
        let slots: Vec<Arc<PortSlot>> = {
            let dir = read_rw(&self.dir);
            dir.slots.clone()
        };
        let reason_is_normal = reason.as_atom() == Some(ATOM_NORMAL);
        let mut closed_count = 0usize;
        for slot in slots {
            let (port, closes, tracers) = {
                let mut inner = lock_mutex(&slot.inner);
                if !inner.alive {
                    continue;
                }
                let before_len = inner.links.len();
                inner.links.retain(|&p| p != dead_pid.0);
                if inner.links.len() == before_len {
                    continue;
                }
                let closes = inner.connected_owner == dead_pid.0 || !reason_is_normal;
                let port = pack_local_port(inner.generation, inner.local_id);
                (port, closes, inner.tracers.clone())
            };
            // `call_deliver_port_exit` reports the broken link's exit as a close request,
            // whether or not it closes the port.
            trace_receive(host, port, &tracers, dead_pid, || {
                port_trace::word(RawWord::atom(port_trace::ATOM_CLOSE))
            });
            if closes && self.close_port_with_reason(port, reason, host).is_ok() {
                closed_count = closed_count.saturating_add(1);
            }
        }
        closed_count
    }

    /// Synchronous nonblocking `port_command(Port, Data, Flags)`:
    /// - Fast path (`pending_output_bytes == 0` and `Completed`) executes inline with `0` trap tickets
    ///   and delivers immediate `{inet_reply, Port, ok}` when configured.
    /// - `Partial`/`WouldBlock` records `pending_output_bytes += remaining` (zero double-counting),
    ///   registers an `IoTrapTicket`, and wakes only `owner_home` on drain completion.
    /// - `PORT_CMD_FLAG_NOSUSPEND` returns `BusyFalse` when busy; `PORT_CMD_FLAG_FORCE` enqueues in
    ///   FIFO order without suspending.
    ///
    /// `data` is `None` for iodata the caller could not flatten. `packet` is the
    /// `{packet, N}` header width, or `0`. OTP's `erts_port_output` (`io.c`) checks
    /// for an exiting or busy port first, then the iodata (`badarg`). The driver then
    /// receives the command (the `'receive'` trace). A command too long for its
    /// packet header fails the port with `einval` (`sys_drivers.c` `outputv`).
    /// A command that fits its header but exceeds the byte limit is rejected
    /// before framing or receive tracing.
    #[allow(clippy::too_many_arguments)]
    pub fn port_command(
        &self,
        port: RawWord,
        caller_pid: RawWord,
        data: Option<&[u8]>,
        packet: u8,
        flags: u32,
        host: &dyn IoTrapHost,
    ) -> Result<PortCmdResult, PortError> {
        let Some((generation, local_id)) = unpack_local_port(port) else {
            return Err(PortError::BadArg);
        };
        let Some(slot) = self.slot_arc(local_id) else {
            return Err(PortError::BadArg);
        };

        let mut close_reason: Option<u32> = None;
        let mut exited: Option<(Retired, DriverExit)> = None;
        let mut staged_trap: Option<IoTrapTicket> = None;
        let mut send_sync_inet_reply = false;
        let mut inner = lock_mutex(&slot.inner);
        let outcome = 'out: {
            let sched_home = inner.sched_home;
            if !inner.alive || inner.generation != generation {
                return Err(PortError::BadArg);
            }
            if inner.busy && (flags & PORT_CMD_FLAG_FORCE) == 0 {
                if (flags & PORT_CMD_FLAG_NOSUSPEND) != 0 {
                    return Ok(PortCmdResult::BusyFalse);
                }
                if !inner.busy_waiters.contains(&caller_pid.0) {
                    inner.busy_waiters.push_back(caller_pid.0);
                }
                slot.sync_probe(&inner);
                return Ok(PortCmdResult::BusySuspend);
            }
            let Some(data) = data else {
                return Err(PortError::BadArg);
            };
            if !matches!(packet, 0 | 1 | 2 | 4) {
                return Err(PortError::BadArg);
            }
            let header = packet_header(packet, data.len());
            if let Some((_, start)) = header
                && inner
                    .pending_output_bytes
                    .saturating_add(data.len())
                    .saturating_add(4 - start)
                    > self.max_buffer_bytes
            {
                return Err(PortError::SystemLimit);
            }
            // The driver receives the command before it writes a byte, so the
            // `'receive'` event precedes anything the write makes the child send
            // back (`call_driver_output`). Delivering it under the slot lock is
            // safe: a call's trace sink never does port I/O synchronously.
            let received = PortTraceEvent::new(
                port,
                &inner.tracers,
                port_trace::flags::RECEIVE,
                port_trace::ATOM_RECEIVE,
                || {
                    vec![port_trace::tuple_term(&[
                        port_trace::word(caller_pid),
                        port_trace::tuple_term(&[
                            port_trace::word(RawWord::atom(port_trace::ATOM_COMMAND)),
                            port_trace::binary_term(data),
                        ]),
                    ])]
                },
            );
            if let Some(event) = received {
                host.deliver_port_trace(event);
            }
            let Some((header, start)) = header else {
                close_reason = Some(ATOM_EINVAL);
                break 'out Ok(PortCmdResult::SyncOk);
            };
            let framed;
            let data = if start == header.len() {
                data
            } else {
                let header = header.get(start..).unwrap_or_default();
                let mut bytes = Vec::with_capacity(header.len() + data.len());
                bytes.extend_from_slice(header);
                bytes.extend_from_slice(data);
                framed = bytes;
                framed.as_slice()
            };
            let wants_inet_reply = inner.emit_inet_reply || (flags & PORT_CMD_FLAG_INET_REPLY) != 0;

            if inner.pending_queue.is_empty() {
                self.try_or_queue_write_locked(
                    &slot,
                    &mut inner,
                    port,
                    sched_home,
                    caller_pid,
                    data,
                    wants_inet_reply,
                    &mut staged_trap,
                    &mut send_sync_inet_reply,
                    &mut close_reason,
                    &mut exited,
                    host,
                )
            } else {
                // Append behind queued work, including when `FORCE` bypassed a busy port.
                let ticket_id = match inner.active_write_ticket {
                    Some(id) => id,
                    None => {
                        let id = self.next_ticket_id.fetch_add(1, Ordering::Relaxed);
                        inner.active_write_ticket = Some(id);
                        let owner_pid = RawWord(inner.connected_owner);
                        let owner_home =
                            owner_pid.as_pid().map(|(h, _, _)| h).unwrap_or(sched_home);
                        staged_trap = Some(IoTrapTicket {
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
                    started: false,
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

        if let Some(ticket) = staged_trap {
            host.register_io_trap(ticket);
        }
        drop(inner);
        if let Some((retired, exit)) = exited {
            self.publish_retired(port, &slot, retired, &exit.reason, host, exit.last);
        }
        if let Some(reason) = close_reason {
            let _ = self.close_port(port, reason, host);
        }
        if send_sync_inet_reply {
            host.deliver_inet_reply(caller_pid, port, true, None);
        }
        outcome
    }

    #[allow(clippy::too_many_arguments)]
    fn try_or_queue_write_locked(
        &self,
        slot: &PortSlot,
        inner: &mut PortSlotInner,
        port: RawWord,
        sched_home: u16,
        caller_pid: RawWord,
        data: &[u8],
        wants_inet_reply: bool,
        staged_trap: &mut Option<IoTrapTicket>,
        send_sync_inet_reply: &mut bool,
        close_reason: &mut Option<u32>,
        exited: &mut Option<(Retired, DriverExit)>,
        host: &dyn IoTrapHost,
    ) -> Result<PortCmdResult, PortError> {
        let (write_res, busy) = match inner.driver.as_ref() {
            Some(drv) => (
                drv.command_from(caller_pid, data, &inner.tracers, host),
                drv.output_busy(),
            ),
            None => return Err(PortError::BadArg),
        };
        match write_res {
            SyncWriteOutcome::Completed => {
                inner.output_bytes = inner.output_bytes.saturating_add(data.len() as u64);
                inner.output_msgs = inner.output_msgs.saturating_add(1);
                inner.busy |= busy;
                slot.sync_probe(inner);
                *send_sync_inet_reply = wants_inet_reply;
                Ok(PortCmdResult::SyncOk)
            }
            SyncWriteOutcome::Partial { written } => {
                let written = written.min(data.len());
                let rem = data.get(written..).unwrap_or(&[]);
                inner.output_bytes = inner.output_bytes.saturating_add(written as u64);
                inner.output_msgs = inner.output_msgs.saturating_add(1);
                inner.pending_output_bytes = inner.pending_output_bytes.saturating_add(rem.len());
                inner.pending_queue.push_back(PendingChunk {
                    bytes: rem.to_vec(),
                    offset: 0,
                    caller_pid,
                    started: true,
                    emit_inet_reply: wants_inet_reply,
                });
                if inner.pending_output_bytes >= inner.high_watermark {
                    inner.busy = true;
                }
                let ticket_id = self.next_ticket_id.fetch_add(1, Ordering::Relaxed);
                inner.active_write_ticket = Some(ticket_id);
                let owner_pid = RawWord(inner.connected_owner);
                let owner_home = owner_pid.as_pid().map(|(h, _, _)| h).unwrap_or(sched_home);
                *staged_trap = Some(IoTrapTicket {
                    ticket_id,
                    port_word: port,
                    owner_pid,
                    sched_home: owner_home,
                    interest: IoInterest::Write,
                });
                slot.sync_probe(inner);
                Ok(PortCmdResult::QueuedAsync {
                    ticket_id,
                    pending_bytes: inner.pending_output_bytes,
                })
            }
            SyncWriteOutcome::WouldBlock => {
                inner.output_msgs = inner.output_msgs.saturating_add(1);
                inner.pending_output_bytes = inner.pending_output_bytes.saturating_add(data.len());
                inner.pending_queue.push_back(PendingChunk {
                    bytes: data.to_vec(),
                    offset: 0,
                    caller_pid,
                    started: true,
                    emit_inet_reply: wants_inet_reply,
                });
                if inner.pending_output_bytes >= inner.high_watermark {
                    inner.busy = true;
                }
                let ticket_id = self.next_ticket_id.fetch_add(1, Ordering::Relaxed);
                inner.active_write_ticket = Some(ticket_id);
                let owner_pid = RawWord(inner.connected_owner);
                let owner_home = owner_pid.as_pid().map(|(h, _, _)| h).unwrap_or(sched_home);
                *staged_trap = Some(IoTrapTicket {
                    ticket_id,
                    port_word: port,
                    owner_pid,
                    sched_home: owner_home,
                    interest: IoInterest::Write,
                });
                slot.sync_probe(inner);
                Ok(PortCmdResult::QueuedAsync {
                    ticket_id,
                    pending_bytes: inner.pending_output_bytes,
                })
            }
            // The driver failed the port while taking the command, which was still
            // delivered: `port_command/2` answers `true`.
            SyncWriteOutcome::Closed(r) => {
                *close_reason = Some(if r == 0 { self.atom_closed } else { r });
                Ok(PortCmdResult::SyncOk)
            }
            SyncWriteOutcome::Exited(exit) => {
                inner.output_msgs = inner.output_msgs.saturating_add(1);
                let retired = Self::retire_locked(slot, inner, false, exit.unlink_owner);
                *exited = Some((retired, exit));
                Ok(PortCmdResult::SyncOk)
            }
        }
    }

    /// Reactor readiness callback draining queued outbound writes in strict FIFO order,
    /// resuming FIFO `busy_waiters` when the remaining bytes reach zero or fall
    /// below the low watermark. The byte ceiling bounds queued bytes. Each pass
    /// can call the driver for every queued command while holding the slot lock.
    /// Ticket completion wakes the scheduler encoded in the owner PID sampled
    /// at retirement, or the port's home if the slot has no PID owner.
    pub fn on_io_writable(&self, port: RawWord, host: &dyn IoTrapHost) -> Result<usize, PortError> {
        let Some((generation, local_id)) = unpack_local_port(port) else {
            return Err(PortError::BadArg);
        };
        let Some(slot) = self.slot_arc(local_id) else {
            return Err(PortError::BadArg);
        };

        let mut flushed_bytes = 0usize;
        let mut completed_replies = Vec::new();
        let mut resumed_waiters: Vec<RawWord> = Vec::new();
        let mut completed_ticket: Option<(u64, RawWord, u16)> = None;
        let mut close_reason: Option<u32> = None;
        let was_closing;

        {
            let mut inner = lock_mutex(&slot.inner);
            let sched_home = inner.sched_home;
            if !(inner.alive || inner.closing) || inner.generation != generation {
                return Err(PortError::BadArg);
            }
            was_closing = inner.closing;
            loop {
                let PortSlotInner {
                    pending_queue,
                    driver,
                    tracers,
                    ..
                } = &mut *inner;
                let (Some(front), Some(drv)) = (pending_queue.front_mut(), driver.as_ref()) else {
                    break;
                };
                let caller = if front.started {
                    RawWord::NIL
                } else {
                    front.caller_pid
                };
                let write_res = drv.command_from(caller, front.remaining(), tracers, host);
                front.started = true;
                match write_res {
                    SyncWriteOutcome::Completed => {
                        if let Some(chunk) = inner.pending_queue.pop_front() {
                            let rem_len = chunk.remaining().len();
                            inner.output_bytes = inner.output_bytes.saturating_add(rem_len as u64);
                            inner.pending_output_bytes =
                                inner.pending_output_bytes.saturating_sub(rem_len);
                            flushed_bytes = flushed_bytes.saturating_add(rem_len);
                            if chunk.emit_inet_reply {
                                completed_replies.push(chunk.caller_pid);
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
                    // See `SyncWriteOutcome::Exited`: a queueing driver ends its
                    // port with `Closed`.
                    SyncWriteOutcome::Exited(_) => {
                        debug_assert!(false, "a driver whose output the table queues exited");
                        close_reason = Some(self.atom_closed);
                        break;
                    }
                }
            }

            if inner.busy
                && (inner.pending_output_bytes == 0
                    || inner.pending_output_bytes < inner.low_watermark)
            {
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

        // Staged replies and waiters are released before any driver-requested close.
        for caller_pid in completed_replies {
            host.deliver_inet_reply(caller_pid, port, true, None);
        }
        for waiter_pid in resumed_waiters {
            host.resume_busy_waiter(waiter_pid, port);
        }
        if let Some((tid, owner_pid, owner_home)) = completed_ticket {
            host.complete_io_trap(tid, port, owner_pid, owner_home);
        }
        if let Some(reason) = close_reason {
            if was_closing {
                self.finish_close(port, host);
            } else {
                let _ = self.close_port(port, reason, host);
            }
            return Err(PortError::Closed);
        }
        Ok(flushed_bytes)
    }

    /// Transfers port ownership (`erlang:port_connect/2` / `gen_tcp:controlling_process`) to
    /// `new_owner_pid`. As in OTP, any process may set the owner. With the slot
    /// locked, it enqueues any new reciprocal link, commits the owner and link
    /// in the slot, and takes the inbound packets eligible under `active_mode`.
    /// After unlocking it emits the connect traces, delivers the captured batch
    /// to the new owner, and wakes an already linked active owner if the batch is empty.
    pub fn connect_owner(
        &self,
        port: RawWord,
        caller_pid: RawWord,
        new_owner_pid: RawWord,
        host: &dyn IoTrapHost,
    ) -> Result<(), PortError> {
        let Some((generation, local_id)) = unpack_local_port(port) else {
            return Err(PortError::BadArg);
        };
        let Some((new_owner_home, _, _)) = new_owner_pid.as_pid() else {
            return Err(PortError::BadArg);
        };
        let Some(slot) = self.slot_arc(local_id) else {
            return Err(PortError::BadArg);
        };

        let target_seq = {
            let mut inner = lock_mutex(&slot.inner);
            if !inner.alive || inner.generation != generation {
                return Err(PortError::BadArg);
            }
            let newly_linked = !inner.links.contains(&new_owner_pid.0);
            if newly_linked {
                if !host.deliver_port_link(new_owner_pid, port) {
                    return Err(PortError::BadArg);
                }
                inner.links.push(new_owner_pid.0);
            }
            inner.connected_owner = new_owner_pid.0;
            let (staged_packets, format, had_active) =
                Self::collect_active_inbound_locked(&mut inner);
            slot.sync_probe(&inner);
            if newly_linked
                && let Some(ev) = PortTraceEvent::new(
                    port,
                    &inner.tracers,
                    port_trace::flags::PORTS,
                    port_trace::ATOM_GETTING_LINKED,
                    || vec![port_trace::word(new_owner_pid)],
                )
            {
                push_delivery_effect(&mut inner, PortDeliveryEffect::Trace(ev));
            }
            // `port_sig_connect` reports the request and, for the BIF, the
            // `{Port, connected}` reply it does not send.
            if let Some(ev) = PortTraceEvent::new(
                port,
                &inner.tracers,
                port_trace::flags::RECEIVE,
                port_trace::ATOM_RECEIVE,
                || {
                    vec![port_trace::tuple_term(&[
                        port_trace::word(caller_pid),
                        connect_request(new_owner_pid),
                    ])]
                },
            ) {
                push_delivery_effect(&mut inner, PortDeliveryEffect::Trace(ev));
            }
            if let Some(ev) = PortTraceEvent::new(
                port,
                &inner.tracers,
                port_trace::flags::SEND,
                port_trace::ATOM_SEND,
                || {
                    vec![
                        port_trace::tuple_term(&[
                            port_trace::word(port),
                            port_trace::word(RawWord::atom(port_trace::ATOM_CONNECTED)),
                        ]),
                        port_trace::word(caller_pid),
                    ]
                },
            ) {
                push_delivery_effect(&mut inner, PortDeliveryEffect::Trace(ev));
            }
            let delivered = staged_packets.len();
            for pkt in staged_packets {
                stage_data_delivery(&mut inner, port, new_owner_pid, format, pkt);
            }
            if delivered == 0 && !newly_linked && had_active {
                push_delivery_effect(&mut inner, PortDeliveryEffect::WakeHome(new_owner_home));
            }
            inner.delivery_enqueued_seq
        };
        slot.drain_deliveries(target_seq, host);
        Ok(())
    }

    /// Transfers port ownership via OTP message-signal protocol (`Port ! {Owner, {connect, NewOwner}}`):
    /// updates `connected_owner` without modifying links, delivers `{Port, connected}` to `caller_pid`,
    /// and drains any eligible active inbound packets to `new_owner_pid`.
    pub fn port_connect_msg(
        &self,
        port: RawWord,
        caller_pid: RawWord,
        new_owner_pid: RawWord,
        atom_connected: u32,
        host: &dyn IoTrapHost,
    ) -> Result<(), PortError> {
        let Some((generation, local_id)) = unpack_local_port(port) else {
            return Err(PortError::BadArg);
        };
        let Some((new_owner_home, _, _)) = new_owner_pid.as_pid() else {
            return Err(PortError::BadArg);
        };
        let Some(slot) = self.slot_arc(local_id) else {
            return Err(PortError::BadArg);
        };

        let target_seq = {
            let mut inner = lock_mutex(&slot.inner);
            if !inner.alive || inner.generation != generation {
                return Err(PortError::BadArg);
            }
            if inner.connected_owner != caller_pid.0 {
                return Err(PortError::NotOwner);
            }
            inner.connected_owner = new_owner_pid.0;
            let (staged_packets, format, had_active) =
                Self::collect_active_inbound_locked(&mut inner);
            slot.sync_probe(&inner);
            if let Some(ev) = PortTraceEvent::new(
                port,
                &inner.tracers,
                port_trace::flags::RECEIVE,
                port_trace::ATOM_RECEIVE,
                || {
                    vec![port_trace::tuple_term(&[
                        port_trace::word(caller_pid),
                        connect_request(new_owner_pid),
                    ])]
                },
            ) {
                push_delivery_effect(&mut inner, PortDeliveryEffect::Trace(ev));
            }
            if let Some(ev) = PortTraceEvent::new(
                port,
                &inner.tracers,
                port_trace::flags::SEND,
                port_trace::ATOM_SEND,
                || {
                    vec![
                        port_trace::tuple_term(&[
                            port_trace::word(port),
                            port_trace::word(RawWord::atom(atom_connected)),
                        ]),
                        port_trace::word(caller_pid),
                    ]
                },
            ) {
                push_delivery_effect(&mut inner, PortDeliveryEffect::Trace(ev));
            }
            push_delivery_effect(
                &mut inner,
                PortDeliveryEffect::Status {
                    target: caller_pid,
                    port,
                    status_atom: atom_connected,
                },
            );
            let delivered = staged_packets.len();
            for pkt in staged_packets {
                stage_data_delivery(&mut inner, port, new_owner_pid, format, pkt);
            }
            if delivered == 0 && had_active {
                push_delivery_effect(&mut inner, PortDeliveryEffect::WakeHome(new_owner_home));
            }
            inner.delivery_enqueued_seq
        };
        slot.drain_deliveries(target_seq, host);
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
        let Some((generation, local_id)) = unpack_local_port(port) else {
            return Err(PortError::BadArg);
        };
        let Some(slot) = self.slot_arc(local_id) else {
            return Err(PortError::BadArg);
        };

        let target_seq = {
            let mut inner = lock_mutex(&slot.inner);
            let sched_home = inner.sched_home;
            if !inner.alive || inner.generation != generation {
                return Err(PortError::BadArg);
            }
            if inner.connected_owner != caller_pid.0 {
                return Err(PortError::NotOwner);
            }
            let had_buffered = !inner.inbound_queue.is_empty();
            inner.active_mode = mode;
            let owner_pid = RawWord(inner.connected_owner);
            let owner_home = owner_pid.as_pid().map(|(h, _, _)| h).unwrap_or(sched_home);
            let (staged_packets, format, _) = Self::collect_active_inbound_locked(&mut inner);
            slot.sync_probe(&inner);
            let delivered = staged_packets.len();
            for pkt in staged_packets {
                stage_data_delivery(&mut inner, port, owner_pid, format, pkt);
            }
            if delivered == 0 && had_buffered && mode != ActiveMode::Passive {
                push_delivery_effect(&mut inner, PortDeliveryEffect::WakeHome(owner_home));
            }
            inner.delivery_enqueued_seq
        };
        slot.drain_deliveries(target_seq, host);
        Ok(())
    }

    /// Pushes an inbound packet from the OS/driver into `port`.
    /// When active, stages delivery for `connected_owner` and delivers after releasing `slot.inner`;
    /// when passive, buffers into `inbound_queue` (bounded by `MAX_PORT_BUFFER_BYTES`).
    pub fn push_inbound_packet(
        &self,
        port: RawWord,
        data: &[u8],
        host: &dyn IoTrapHost,
    ) -> Result<(), PortError> {
        let Some((generation, local_id)) = unpack_local_port(port) else {
            return Err(PortError::BadArg);
        };
        let Some(slot) = self.slot_arc(local_id) else {
            return Err(PortError::BadArg);
        };

        let target_seq = {
            let mut inner = lock_mutex(&slot.inner);
            if !inner.alive || inner.generation != generation {
                return Err(PortError::BadArg);
            }
            if inner.inbound_bytes.saturating_add(data.len()) > self.max_buffer_bytes {
                return Err(PortError::SystemLimit);
            }
            inner.input_bytes = inner.input_bytes.saturating_add(data.len() as u64);
            inner.input_msgs = inner.input_msgs.saturating_add(1);

            let owner_pid = RawWord(inner.connected_owner);
            let format = inner.packet_format;

            let (prior_packets, send_direct) = match inner.active_mode {
                ActiveMode::Passive => {
                    inner.inbound_bytes = inner.inbound_bytes.saturating_add(data.len());
                    inner.inbound_queue.push_back(data.to_vec());
                    slot.sync_probe(&inner);
                    return Ok(());
                }
                ActiveMode::True => {
                    let (staged, _, _) = Self::collect_active_inbound_locked(&mut inner);
                    slot.sync_probe(&inner);
                    (staged, true)
                }
                ActiveMode::Once | ActiveMode::Count(_) => {
                    inner.inbound_bytes = inner.inbound_bytes.saturating_add(data.len());
                    inner.inbound_queue.push_back(data.to_vec());
                    let (staged, _, _) = Self::collect_active_inbound_locked(&mut inner);
                    slot.sync_probe(&inner);
                    (staged, false)
                }
            };
            for pkt in prior_packets {
                stage_data_delivery(&mut inner, port, owner_pid, format, pkt);
            }
            if send_direct {
                stage_data_delivery(&mut inner, port, owner_pid, format, data.to_vec());
            }
            inner.delivery_enqueued_seq
        };
        slot.drain_deliveries(target_seq, host);
        Ok(())
    }

    /// Stages and delivers a pre-built inbound port message (such as list-mode
    /// `{Port, {data, List}}`, line-mode `{Port, {data, {eol | noeol, Data}}}`,
    /// or `{Port, {exit_status, Code}}`) through this port's ordered per-port
    /// delivery sequence.
    ///
    /// Captures `connected_owner` and active trace sessions atomically under
    /// `slot.inner` and drains in slot-commit order so owner transfer
    /// (`port_connect` / `{Port, connected}`) and inbound data cannot reorder.
    /// When `account_input_bytes` is `Some(n)`, accounts `n` into `input_bytes`
    /// and increments `input_msgs`.
    pub fn push_inbound_message(
        &self,
        port: RawWord,
        account_input_bytes: Option<usize>,
        payload: DetachedTerm,
        host: &dyn IoTrapHost,
    ) -> Result<(), PortError> {
        let Some((generation, local_id)) = unpack_local_port(port) else {
            return Err(PortError::BadArg);
        };
        let Some(slot) = self.slot_arc(local_id) else {
            return Err(PortError::BadArg);
        };
        let target_seq = {
            let mut inner = lock_mutex(&slot.inner);
            if !inner.alive || inner.generation != generation {
                return Err(PortError::BadArg);
            }
            if let Some(n) = account_input_bytes {
                inner.input_bytes = inner.input_bytes.saturating_add(n as u64);
                inner.input_msgs = inner.input_msgs.saturating_add(1);
            }
            let owner_pid = RawWord(inner.connected_owner);
            if let Some(event) = PortTraceEvent::new(
                port,
                &inner.tracers,
                port_trace::flags::SEND,
                port_trace::ATOM_SEND,
                || vec![payload.clone(), port_trace::word(owner_pid)],
            ) {
                push_delivery_effect(&mut inner, PortDeliveryEffect::Trace(event.data_send()));
            }
            push_delivery_effect(
                &mut inner,
                PortDeliveryEffect::Message {
                    owner: owner_pid,
                    port,
                    payload,
                },
            );
            inner.delivery_enqueued_seq
        };
        slot.drain_deliveries(target_seq, host);
        Ok(())
    }

    /// Stages and delivers `{Port, StatusAtom}` (such as `{Port, eof}`) to the
    /// port's current `connected_owner` through the per-port delivery sequence.
    pub fn push_inbound_status(
        &self,
        port: RawWord,
        status_atom: u32,
        host: &dyn IoTrapHost,
    ) -> Result<(), PortError> {
        let Some((generation, local_id)) = unpack_local_port(port) else {
            return Err(PortError::BadArg);
        };
        let Some(slot) = self.slot_arc(local_id) else {
            return Err(PortError::BadArg);
        };
        let target_seq = {
            let mut inner = lock_mutex(&slot.inner);
            if !inner.alive || inner.generation != generation {
                return Err(PortError::BadArg);
            }
            let owner_pid = RawWord(inner.connected_owner);
            if let Some(event) = PortTraceEvent::new(
                port,
                &inner.tracers,
                port_trace::flags::SEND,
                port_trace::ATOM_SEND,
                || {
                    vec![
                        port_trace::tuple_term(&[
                            port_trace::word(port),
                            port_trace::word(RawWord::atom(status_atom)),
                        ]),
                        port_trace::word(owner_pid),
                    ]
                },
            ) {
                push_delivery_effect(&mut inner, PortDeliveryEffect::Trace(event));
            }
            push_delivery_effect(
                &mut inner,
                PortDeliveryEffect::Status {
                    target: owner_pid,
                    port,
                    status_atom,
                },
            );
            inner.delivery_enqueued_seq
        };
        slot.drain_deliveries(target_seq, host);
        Ok(())
    }

    fn collect_active_inbound_locked(
        inner: &mut PortSlotInner,
    ) -> (Vec<Vec<u8>>, PortPacketFormat, bool) {
        let mut staged = Vec::new();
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
                    staged.push(pkt);
                }
                ActiveMode::Once => {
                    let Some(pkt) = inner.inbound_queue.pop_front() else {
                        break;
                    };
                    inner.inbound_bytes = inner.inbound_bytes.saturating_sub(pkt.len());
                    inner.active_mode = ActiveMode::Passive;
                    staged.push(pkt);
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
                    staged.push(pkt);
                }
            }
        }
        (staged, format, is_active)
    }

    /// Dequeues one buffered packet in `ActiveMode::Passive`.
    pub fn recv_passive(
        &self,
        port: RawWord,
        caller_pid: RawWord,
    ) -> Result<Option<Vec<u8>>, PortError> {
        let Some((generation, local_id)) = unpack_local_port(port) else {
            return Err(PortError::BadArg);
        };
        let Some(slot) = self.slot_arc(local_id) else {
            return Err(PortError::BadArg);
        };
        let mut inner = lock_mutex(&slot.inner);
        if !inner.alive || inner.generation != generation {
            return Err(PortError::BadArg);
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

    /// Bidirectionally links `pid <-> port` (`erlang:link/1`).
    ///
    /// On a closed/stale port, returns [`PortError::NoProc`] without emitting
    /// signals: the `link/1` BIF handles raising `noproc` or delivering
    /// `{'EXIT', Port, noproc}` to a trapping caller. On a live port, admits
    /// the reciprocal link through `host` under the slot lock before mutating
    /// `inner.links`, returning [`PortError::NoProc`] if the host refuses
    /// delivery to `pid`.
    pub fn link_port(
        &self,
        port: RawWord,
        pid: RawWord,
        host: &dyn IoTrapHost,
    ) -> Result<(), PortError> {
        let Some((generation, local_id)) = unpack_local_port(port) else {
            return Err(PortError::BadArg);
        };
        if pid.as_pid().is_none() {
            return Err(PortError::BadArg);
        }
        // A closed port sends no signal: the `link/1` BIF raises `noproc`, or hands a trapping
        // caller its own `{'EXIT', Port, noproc}`.
        let Some(slot) = self.slot_arc(local_id) else {
            return Err(PortError::NoProc);
        };
        let tracers = {
            let mut inner = lock_mutex(&slot.inner);
            if !inner.alive || inner.generation != generation {
                return Err(PortError::NoProc);
            }
            if !host.deliver_port_link(pid, port) {
                return Err(PortError::NoProc);
            }
            if inner.links.contains(&pid.0) {
                Vec::new()
            } else {
                inner.links.push(pid.0);
                inner.tracers.clone()
            }
        };
        // `port_link`: only a new link is reported.
        trace(
            host,
            port,
            &tracers,
            port_trace::flags::PORTS,
            port_trace::ATOM_GETTING_LINKED,
            || vec![port_trace::word(pid)],
        );
        Ok(())
    }

    /// Bidirectionally unlinks `pid <-> port` (`erlang:unlink/1`).
    pub fn unlink_port(
        &self,
        port: RawWord,
        pid: RawWord,
        host: &dyn IoTrapHost,
    ) -> Result<(), PortError> {
        let Some((generation, local_id)) = unpack_local_port(port) else {
            return Err(PortError::BadArg);
        };
        if pid.as_pid().is_none() {
            return Err(PortError::BadArg);
        }
        let mut tracers = Vec::new();
        if let Some(slot) = self.slot_arc(local_id) {
            let mut inner = lock_mutex(&slot.inner);
            if inner.alive && inner.generation == generation {
                let before = inner.links.len();
                inner.links.retain(|&p| p != pid.0);
                if inner.links.len() != before {
                    tracers = inner.tracers.clone();
                }
            }
        }
        host.deliver_port_unlink(pid, port);
        // `port_unlink`: only a removed link is reported.
        trace(
            host,
            port,
            &tracers,
            port_trace::flags::PORTS,
            port_trace::ATOM_GETTING_UNLINKED,
            || vec![port_trace::word(pid)],
        );
        Ok(())
    }

    /// Registers the target-side port monitor by `mon_ref_id`; `name` is the registered
    /// name the caller monitored by, or `0`. If `Port` is already closed, stale, or
    /// unknown, immediately delivers `{'DOWN', Ref, port, Object, noproc}` and returns
    /// `false`.
    ///
    /// Actor callers must also record origin ownership in `Actor::outbound_monitors`
    /// (prefer [`Self::monitor_port_ref`], which updates both sides atomically) so
    /// delayed port `DOWN` signals are not suppressed by demonitor filtering.
    pub fn monitor_port(
        &self,
        port: RawWord,
        watcher_pid: RawWord,
        mon_ref_id: u64,
        name: u32,
        host: &dyn IoTrapHost,
    ) -> bool {
        let slot = unpack_local_port(port)
            .and_then(|(generation, local_id)| Some((generation, self.slot_arc(local_id)?)));
        if let Some((generation, slot)) = slot {
            let mut inner = lock_mutex(&slot.inner);
            if inner.alive && inner.generation == generation {
                inner.monitors.push(PortMonitor {
                    watcher: watcher_pid.0,
                    monitor_ref: mon_ref_id,
                    name,
                });
                return true;
            }
        }
        let noproc = DetachedTerm::immediate(RawWord::atom(self.atom_noproc));
        host.deliver_port_down(watcher_pid, mon_ref_id, port, name, &noproc);
        false
    }

    /// Registers `erlang:monitor(port, Port)` using a caller-heap boxed `HDR_LOCAL_REF` `RawWord`
    /// and records origin ownership in `watcher`'s `outbound_monitors` so BEAM watchers accept the
    /// resulting `DOWN` signal (whether the port is live or already closed).
    pub fn monitor_port_ref(
        &self,
        port: RawWord,
        watcher: &mut Actor,
        ref_word: RawWord,
        host: &dyn IoTrapHost,
    ) -> Result<bool, PortError> {
        let Some(mon_ref_id) = read_local_ref_id(&watcher.exec.heap, ref_word) else {
            return Err(PortError::BadArg);
        };
        watcher.register_outbound_monitor(mon_ref_id, port);
        Ok(self.monitor_port(port, watcher.hot.pid, mon_ref_id, 0, host))
    }

    pub fn demonitor_port(&self, port: RawWord, watcher_pid: RawWord, mon_ref_id: u64) -> bool {
        let Some((generation, local_id)) = unpack_local_port(port) else {
            return false;
        };
        let Some(slot) = self.slot_arc(local_id) else {
            return false;
        };
        let mut inner = lock_mutex(&slot.inner);
        if !inner.alive || inner.generation != generation {
            return false;
        }
        let before = inner.monitors.len();
        inner
            .monitors
            .retain(|m| !(m.watcher == watcher_pid.0 && m.monitor_ref == mon_ref_id));
        inner.monitors.len() < before
    }

    /// Removes a port monitor identified by a caller-heap boxed `HDR_LOCAL_REF` (`ref_word`),
    /// retires its `outbound_monitors` origin entry on `watcher`, and when `flush` is `true`,
    /// flushes any matching unread `'DOWN'` 5-tuple from `watcher.exec.mailbox`.
    pub fn demonitor_port_flush(
        &self,
        port: RawWord,
        watcher: &mut Actor,
        ref_word: RawWord,
        flush: bool,
    ) -> Result<bool, PortError> {
        let Some(mon_ref_id) = read_local_ref_id(&watcher.exec.heap, ref_word) else {
            return Err(PortError::BadArg);
        };
        let _ = watcher.remove_outbound_monitor(mon_ref_id);
        let removed = self.demonitor_port(port, watcher.hot.pid, mon_ref_id);
        let flushed = if flush {
            let flushed_mbox = flush_monitor_down_from_mailbox(watcher, mon_ref_id);
            if !flushed_mbox && !removed {
                watcher.mark_monitor_flushed(mon_ref_id);
            }
            flushed_mbox
        } else {
            false
        };
        Ok(removed || flushed)
    }

    /// `erlang:trace(Port, How, Flags)` for one session; `None` for a closed port.
    pub fn set_tracing(
        &self,
        port: RawWord,
        session: Option<i64>,
        on: bool,
        mask: u32,
        tracer: RawWord,
        tracer_alive: impl Fn(RawWord) -> bool,
    ) -> Option<Result<(), port_trace::AlreadyTraced>> {
        let (generation, local_id) = unpack_local_port(port)?;
        let slot = self.slot_arc(local_id)?;
        let mut inner = lock_mutex(&slot.inner);
        if !inner.alive || inner.generation != generation {
            return None;
        }
        let res =
            port_trace::set_tracing(&mut inner.tracers, session, on, mask, tracer, tracer_alive);
        slot.sync_probe(&inner);
        Some(res)
    }

    /// The sessions tracing a live port.
    pub fn tracing(&self, port: RawWord) -> Option<Vec<PortTracer>> {
        let (generation, local_id) = unpack_local_port(port)?;
        let slot = self.slot_arc(local_id)?;
        let inner = lock_mutex(&slot.inner);
        (inner.alive && inner.generation == generation).then(|| inner.tracers.clone())
    }

    /// Stops a destroyed session's tracing of every port.
    pub fn clear_session_tracing(&self, session: i64) {
        let slots = read_rw(&self.dir).slots.clone();
        for slot in slots {
            let mut inner = lock_mutex(&slot.inner);
            if inner.tracers.iter().any(|t| t.session == Some(session)) {
                inner.tracers.retain(|t| t.session != Some(session));
                slot.sync_probe(&inner);
            }
        }
    }

    /// An exit signal from `from` (`erlang:exit(Port, Reason)`), which
    /// `call_deliver_port_exit` reports to a `'receive'` tracer as a close request.
    pub fn exit_port(
        &self,
        port: RawWord,
        from: RawWord,
        reason: &DetachedTerm,
        host: &dyn IoTrapHost,
    ) -> Result<(), PortError> {
        self.trace_receive(
            port,
            from,
            || port_trace::word(RawWord::atom(port_trace::ATOM_CLOSE)),
            host,
        );
        self.close_port_with_reason(port, reason, host)
    }

    /// `trace_port_receive` for a request the port host handles before the table sees it.
    pub fn trace_receive(
        &self,
        port: RawWord,
        caller: RawWord,
        request: impl FnOnce() -> DetachedTerm,
        host: &dyn IoTrapHost,
    ) {
        if !self.lookup_probe(port).is_traced() {
            return;
        }
        if let Some(tracers) = self.tracing(port) {
            trace_receive(host, port, &tracers, caller, request);
        }
    }

    /// `trace_port_send` for a message the port host sends.
    pub fn trace_send(
        &self,
        port: RawWord,
        to: RawWord,
        msg: impl FnOnce() -> DetachedTerm,
        host: &dyn IoTrapHost,
    ) {
        if !self.lookup_probe(port).is_traced() {
            return;
        }
        if let Some(tracers) = self.tracing(port) {
            trace_send(host, port, &tracers, to, msg);
        }
    }

    /// [`PortTable::trace_send`] from a session snapshot a driver captured while this
    /// table held the port, where `tracing()` would re-enter the held slot. The
    /// snapshot is current for the hold: `set_tracing` takes the same hold, and an
    /// untraced snapshot reports nothing.
    pub fn trace_send_snapshot(
        &self,
        port: RawWord,
        to: RawWord,
        tracers: &[PortTracer],
        host: &dyn IoTrapHost,
        msg: impl FnOnce() -> DetachedTerm,
    ) {
        trace_send(host, port, tracers, to, msg);
    }

    /// `trace_sched_ports`: `{trace, Port, in | out, 0}` as the port starts
    /// (`in`) or ends (`out`) a scheduled execution, for `running_ports` tracers.
    pub fn trace_scheduled(&self, port: RawWord, running: bool, host: &dyn IoTrapHost) {
        if !self.lookup_probe(port).is_traced() {
            return;
        }
        if let Some(tracers) = self.tracing(port) {
            let what = if running {
                port_trace::ATOM_IN
            } else {
                port_trace::ATOM_OUT
            };
            trace(
                host,
                port,
                &tracers,
                port_trace::flags::SCHED_PORTS,
                what,
                || vec![port_trace::word(RawWord::small(0))],
            );
        }
    }

    /// `trace_port_send` for inbound data the port host delivers, which is not
    /// traced once its receiver has exited.
    pub fn trace_data(
        &self,
        port: RawWord,
        to: RawWord,
        msg: impl FnOnce() -> DetachedTerm,
        host: &dyn IoTrapHost,
    ) {
        if !self.lookup_probe(port).is_traced() {
            return;
        }
        let Some(tracers) = self.tracing(port) else {
            return;
        };
        let event = PortTraceEvent::new(
            port,
            &tracers,
            port_trace::flags::SEND,
            port_trace::ATOM_SEND,
            || vec![msg(), port_trace::word(to)],
        );
        if let Some(event) = event {
            host.deliver_port_trace(event.data_send());
        }
    }

    pub fn port_info(&self, port: RawWord) -> Option<PortInfo> {
        let (generation, local_id) = unpack_local_port(port)?;
        let slot = self.slot_arc(local_id)?;
        let inner = lock_mutex(&slot.inner);
        if !(inner.alive || inner.closing) || inner.generation != generation {
            return None;
        }
        Some(PortInfo {
            port,
            sched_home: inner.sched_home,
            generation: inner.generation,
            local_id: inner.local_id,
            connected_owner: RawWord(inner.connected_owner),
            links: inner.links.iter().copied().map(RawWord).collect(),
            monitored_by: inner.monitors.iter().map(|m| RawWord(m.watcher)).collect(),
            monitors: inner
                .driver
                .as_ref()
                .map_or_else(Vec::new, |driver| driver.monitors()),
            input_bytes: inner.input_bytes,
            output_bytes: inner.output_bytes,
            input_msgs: inner.input_msgs,
            output_msgs: inner.output_msgs,
            pending_output_bytes: inner
                .driver
                .as_ref()
                .and_then(|d| d.queue_size())
                .unwrap_or(inner.pending_output_bytes),
            high_watermark: inner.high_watermark,
            low_watermark: inner.low_watermark,
            busy: inner.busy,
            active_mode: inner.active_mode,
            busy_waiter_count: inner.busy_waiters.len(),
        })
    }

    /// `port_control/3` for a caller that waits for the reply in place.
    pub fn port_control(
        &self,
        port: RawWord,
        caller: RawWord,
        cmd: u32,
        data: &[u8],
        host: &dyn IoTrapHost,
    ) -> Result<Vec<u8>, PortError> {
        let (drv, _, tracers) = self.driver_control_start(port, caller, cmd, data, host)?;
        let reply = drv
            .control_from(caller, cmd, data)
            .map_err(|_| PortError::BadArg)?;
        Self::trace_control_reply(port, &tracers, caller, &reply, host);
        Ok(reply)
    }

    /// `port_control/3` for a process that can park. The driver traces the
    /// reply to a parked call.
    pub fn port_control_start(
        &self,
        port: RawWord,
        caller: RawWord,
        cmd: u32,
        data: &[u8],
        host: &dyn IoTrapHost,
    ) -> Result<PortControlStart, PortError> {
        let (drv, return_binary, tracers) =
            self.driver_control_start(port, caller, cmd, data, host)?;
        match drv.control_or_defer(caller, cmd, data, &tracers) {
            DriverControl::Ready(reply) => {
                let reply = reply.map_err(|_| PortError::BadArg)?;
                Self::trace_control_reply(port, &tracers, caller, &reply, host);
                Ok(PortControlStart::Ready {
                    reply,
                    return_binary,
                })
            }
            DriverControl::Deferred { request_id } => {
                Ok(PortControlStart::Parked(PortControlTicket {
                    request_id,
                    return_binary,
                }))
            }
        }
    }

    /// `erts_port_control` (`io.c`): a traced port reports the request as
    /// `'receive'` `{Caller, {control, {Cmd, Data}}}` and its reply as `send`
    /// `{Port, {control, Reply}}` to the caller. (No driver DREAM implements has
    /// OTP's `call` callback, so `port_call/3` reports nothing.)
    ///
    /// Returns the driver, whether it answers binaries, and the port's trace
    /// sessions, all read from the live port at once.
    fn driver_control_start(
        &self,
        port: RawWord,
        caller: RawWord,
        cmd: u32,
        data: &[u8],
        host: &dyn IoTrapHost,
    ) -> Result<(Arc<PortDriverKind>, bool, Vec<PortTracer>), PortError> {
        let Some((generation, local_id)) = unpack_local_port(port) else {
            return Err(PortError::BadArg);
        };
        let Some(slot) = self.slot_arc(local_id) else {
            return Err(PortError::BadArg);
        };
        let (drv, return_binary, tracers) = {
            let inner = lock_mutex(&slot.inner);
            if !inner.alive || inner.generation != generation {
                return Err(PortError::BadArg);
            }
            let Some(drv) = inner.driver.as_ref().map(Arc::clone) else {
                return Err(PortError::BadArg);
            };
            let return_binary = drv.control_returns_binary();
            (drv, return_binary, inner.tracers.clone())
        };
        trace_receive(host, port, &tracers, caller, || {
            port_trace::tuple_term(&[
                port_trace::word(RawWord::atom(ATOM_CONTROL)),
                port_trace::tuple_term(&[
                    port_trace::word(RawWord::small(i64::from(cmd))),
                    port_trace::binary_term(data),
                ]),
            ])
        });
        Ok((drv, return_binary, tracers))
    }

    /// Reports the `reply` of a `port_control/3` call to `tracers`.
    fn trace_control_reply(
        port: RawWord,
        tracers: &[PortTracer],
        caller: RawWord,
        reply: &[u8],
        host: &dyn IoTrapHost,
    ) {
        if let Some(event) = control_reply_event(port, tracers, caller, reply) {
            host.deliver_port_trace(event);
        }
    }

    /// Sets or clears `port`'s busy state for a driver that queues its own output
    /// (`set_busy_port/2`). Clearing it resumes the processes suspended on the port.
    pub fn set_port_busy(&self, port: RawWord, busy: bool, host: &dyn IoTrapHost) {
        let Some((generation, local_id)) = unpack_local_port(port) else {
            return;
        };
        let Some(slot) = self.slot_arc(local_id) else {
            return;
        };
        let waiters: Vec<u64> = {
            let mut inner = lock_mutex(&slot.inner);
            if !inner.alive || inner.generation != generation {
                return;
            }
            inner.busy = busy;
            let waiters = if busy {
                Vec::new()
            } else {
                inner.busy_waiters.drain(..).collect()
            };
            slot.sync_probe(&inner);
            waiters
        };
        for waiter in waiters {
            host.resume_busy_waiter(RawWord(waiter), port);
        }
    }

    /// Whether `port`'s driver accepts `port_command(Port, Data, [force])`.
    pub fn port_supports_force(&self, port: RawWord) -> bool {
        let Some((generation, local_id)) = unpack_local_port(port) else {
            return false;
        };
        let Some(slot) = self.slot_arc(local_id) else {
            return false;
        };
        let inner = lock_mutex(&slot.inner);
        inner.alive
            && inner.generation == generation
            && inner
                .driver
                .as_ref()
                .is_some_and(|driver| driver.soft_busy())
    }

    pub fn port_call(&self, port: RawWord, cmd: u32, data: &[u8]) -> Result<Vec<u8>, PortError> {
        let Some((generation, local_id)) = unpack_local_port(port) else {
            return Err(PortError::BadArg);
        };
        let Some(slot) = self.slot_arc(local_id) else {
            return Err(PortError::BadArg);
        };
        let drv = {
            let inner = lock_mutex(&slot.inner);
            if !inner.alive || inner.generation != generation {
                return Err(PortError::BadArg);
            }
            let Some(drv) = inner.driver.as_ref().map(Arc::clone) else {
                return Err(PortError::BadArg);
            };
            drv
        };
        drv.call(cmd, data).map_err(|_| PortError::BadArg)
    }
}

#[cfg(test)]
mod terminal_tests {
    use super::*;

    struct CloseWhenUnlocked<'a> {
        table: &'a PortTable,
        local: LocalIoTrapHost,
    }

    impl CloseWhenUnlocked<'_> {
        fn close_when_unlocked(&self, port: RawWord) {
            let (_, id) = unpack_local_port(port).unwrap();
            let slot = self.table.slot_arc(id).unwrap();
            if let Ok(guard) = slot.inner.try_lock() {
                drop(guard);
                self.table
                    .close_port(port, ATOM_NORMAL, &self.local)
                    .unwrap();
            }
        }
    }

    impl IoTrapHost for CloseWhenUnlocked<'_> {
        fn register_io_trap(&self, ticket: IoTrapTicket) {
            self.close_when_unlocked(ticket.port_word);
            self.local.register_io_trap(ticket);
        }

        fn deliver_port_link(&self, pid: RawWord, port: RawWord) -> bool {
            self.close_when_unlocked(port);
            self.local.deliver_port_link(pid, port)
        }

        fn complete_io_trap(&self, id: u64, port: RawWord, pid: RawWord, home: u16) {
            self.local.complete_io_trap(id, port, pid, home);
        }

        fn wake_home(&self, _: u16) {}
        fn deliver_inet_reply(&self, _: RawWord, _: RawWord, _: bool, _: Option<u32>) {}
        fn deliver_port_data(&self, _: RawWord, _: RawWord, _: PortPacketFormat, _: &[u8]) {}
        fn deliver_port_down(&self, _: RawWord, _: u64, _: RawWord, _: u32, _: &DetachedTerm) {}
        fn deliver_port_exit(&self, _: RawWord, _: RawWord, _: u32) {}
        fn deliver_port_unlink(&self, _: RawWord, _: RawWord) {}
        fn deliver_port_status(&self, _: RawWord, _: RawWord, _: u32) {}
        fn resume_busy_waiter(&self, _: RawWord, _: RawWord) {}
        fn deliver_port_trace(&self, _: PortTraceEvent) {}
    }

    #[test]
    fn port_write_ticket_is_registered_before_close_can_retire_it() {
        let table = PortTable::new(1, 64, ATOM_NORMAL, ATOM_NORMAL);
        let host = CloseWhenUnlocked {
            table: &table,
            local: LocalIoTrapHost::new(1),
        };
        let owner = RawWord::local_pid(0, 0, 1);
        let driver = Arc::new(TcpSocketSimDriver::new());
        driver.set_would_block(true);
        let port = table
            .open_port(
                0,
                owner,
                PortDriverKind::TcpSocketSim(driver),
                PortConfig::default(),
                &host.local,
            )
            .unwrap();
        assert!(matches!(
            table.port_command(port, owner, Some(b"data"), 0, 0, &host),
            Ok(PortCmdResult::QueuedAsync { .. })
        ));
        if table.port_info(port).is_some() {
            table.close_port(port, ATOM_NORMAL, &host).unwrap();
        }
        assert_eq!(host.local.active_trap_count(), 0);
    }

    #[test]
    fn port_connect_publishes_its_link_before_close_can_retire_the_port() {
        let table = PortTable::new(1, 64, ATOM_NORMAL, ATOM_NORMAL);
        let host = CloseWhenUnlocked {
            table: &table,
            local: LocalIoTrapHost::new(1),
        };
        let owner = RawWord::local_pid(0, 0, 1);
        let new_owner = RawWord::local_pid(0, 0, 2);
        let port = table
            .open_port(
                0,
                owner,
                PortDriverKind::TcpSocketSim(Arc::new(TcpSocketSimDriver::new())),
                PortConfig::default(),
                &host.local,
            )
            .unwrap();
        assert_eq!(table.connect_owner(port, owner, new_owner, &host), Ok(()));
        assert_eq!(table.port_info(port).unwrap().connected_owner, new_owner);
        table.close_port(port, ATOM_NORMAL, &host.local).unwrap();
        assert!(host.local.take_events().iter().any(
            |e| matches!(e, LocalPortEvent::PortExit { linked_pid, .. } if *linked_pid == new_owner)
        ));
    }

    struct RejectLinkHost {
        local: LocalIoTrapHost,
    }

    impl IoTrapHost for RejectLinkHost {
        fn register_io_trap(&self, t: IoTrapTicket) {
            self.local.register_io_trap(t);
        }
        fn complete_io_trap(&self, id: u64, port: RawWord, pid: RawWord, home: u16) {
            self.local.complete_io_trap(id, port, pid, home);
        }
        fn wake_home(&self, h: u16) {
            self.local.wake_home(h);
        }
        fn deliver_inet_reply(&self, p: RawWord, port: RawWord, ok: bool, err: Option<u32>) {
            self.local.deliver_inet_reply(p, port, ok, err);
        }
        fn deliver_port_data(&self, o: RawWord, p: RawWord, f: PortPacketFormat, d: &[u8]) {
            self.local.deliver_port_data(o, p, f, d);
        }
        fn deliver_port_down(&self, w: RawWord, r: u64, p: RawWord, n: u32, reason: &DetachedTerm) {
            self.local.deliver_port_down(w, r, p, n, reason);
        }
        fn deliver_port_exit(&self, l: RawWord, p: RawWord, r: u32) {
            self.local.deliver_port_exit(l, p, r);
        }
        fn deliver_port_link(&self, _pid: RawWord, _port: RawWord) -> bool {
            false
        }
        fn deliver_port_unlink(&self, pid: RawWord, port: RawWord) {
            self.local.deliver_port_unlink(pid, port);
        }
        fn deliver_port_status(&self, t: RawWord, p: RawWord, s: u32) {
            self.local.deliver_port_status(t, p, s);
        }
        fn resume_busy_waiter(&self, w: RawWord, p: RawWord) {
            self.local.resume_busy_waiter(w, p);
        }
        fn deliver_port_trace(&self, e: PortTraceEvent) {
            self.local.deliver_port_trace(e);
        }
    }

    #[test]
    fn open_port_and_link_port_reject_when_reciprocal_link_is_refused() {
        let table = PortTable::new(1, 64, ATOM_NORMAL, ATOM_NORMAL);
        let reject = RejectLinkHost {
            local: LocalIoTrapHost::new(1),
        };
        let owner = RawWord::local_pid(0, 0, 1);
        let other = RawWord::local_pid(0, 0, 2);

        // open_port must fail and release its slot if deliver_port_link fails.
        assert_eq!(
            table.open_port(
                0,
                owner,
                PortDriverKind::TcpSocketSim(Arc::new(TcpSocketSimDriver::new())),
                PortConfig::default(),
                &reject,
            ),
            Err(PortError::NoProc)
        );
        assert_eq!(table.live_port_count(), 0);

        // Slot was returned to the free list so a valid open still succeeds within max_ports=1.
        let port = table
            .open_port(
                0,
                owner,
                PortDriverKind::TcpSocketSim(Arc::new(TcpSocketSimDriver::new())),
                PortConfig::default(),
                &reject.local,
            )
            .expect("slot reclaimed after failed open");

        // link_port must fail without mutating inner.links when deliver_port_link returns false.
        assert_eq!(
            table.link_port(port, other, &reject),
            Err(PortError::NoProc)
        );
        assert_eq!(table.port_info(port).unwrap().links, vec![owner]);
    }

    #[test]
    fn port_command_rejects_unsupported_packet_widths() {
        let table = PortTable::new(1, 64, ATOM_NORMAL, ATOM_NORMAL);
        let host = LocalIoTrapHost::new(1);
        let owner = RawWord::local_pid(0, 0, 1);
        let port = table
            .open_port(
                0,
                owner,
                PortDriverKind::TcpSocketSim(Arc::new(TcpSocketSimDriver::new())),
                PortConfig::default(),
                &host,
            )
            .unwrap();
        for invalid in [3u8, 5, 8, 255] {
            assert_eq!(
                table.port_command(port, owner, Some(b"hi"), invalid, 0, &host),
                Err(PortError::BadArg),
                "width {invalid}"
            );
            assert!(table.port_info(port).is_some(), "port stays open on BadArg");
        }
        assert!(matches!(
            table.port_command(port, owner, Some(b"hi"), 4, 0, &host),
            Ok(PortCmdResult::SyncOk)
        ));
    }

    #[test]
    fn port_command_queues_fifo_when_pending_bytes_exist() {
        let table = PortTable::new(1, 64, ATOM_NORMAL, ATOM_NORMAL);
        let host = LocalIoTrapHost::new(1);
        let owner = RawWord::local_pid(0, 0, 1);
        let drv = Arc::new(TcpSocketSimDriver::new());
        drv.set_would_block(true);
        let port = table
            .open_port(
                0,
                owner,
                PortDriverKind::TcpSocketSim(Arc::clone(&drv)),
                PortConfig {
                    high_watermark: 32,
                    low_watermark: 16,
                    ..PortConfig::default()
                },
                &host,
            )
            .unwrap();
        let r1 = table
            .port_command(port, owner, Some(b"aaaa"), 0, 0, &host)
            .unwrap();
        assert!(matches!(
            r1,
            PortCmdResult::QueuedAsync {
                pending_bytes: 4,
                ..
            }
        ));
        // Second non-busy command while pending > 0 must enqueue FIFO, not drop bytes.
        let r2 = table
            .port_command(port, owner, Some(b"bbbbbb"), 0, 0, &host)
            .unwrap();
        assert!(matches!(
            r2,
            PortCmdResult::QueuedAsync {
                pending_bytes: 10,
                ..
            }
        ));
        assert_eq!(table.port_info(port).unwrap().pending_output_bytes, 10);

        drv.set_would_block(false);
        assert_eq!(table.on_io_writable(port, &host).unwrap(), 10);
        assert_eq!(drv.take_written_bytes(), b"aaaabbbbbb");
        assert_eq!(table.port_info(port).unwrap().pending_output_bytes, 0);
    }

    #[test]
    fn lookup_probe_observes_consistent_generation_and_owner_under_reuse() {
        let table = Arc::new(PortTable::new(1, 64, ATOM_NORMAL, ATOM_NORMAL));
        let host = Arc::new(LocalIoTrapHost::new(1));
        let owner_a = RawWord::local_pid(0, 0, 1);
        let owner_b = RawWord::local_pid(0, 0, 2);
        let latest_a_port = Arc::new(AtomicU64::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let mut readers = Vec::new();
        for _ in 0..3 {
            let table = Arc::clone(&table);
            let latest_a_port = Arc::clone(&latest_a_port);
            let stop = Arc::clone(&stop);
            readers.push(std::thread::spawn(move || {
                let mut alive_hits = 0usize;
                while !stop.load(Ordering::Relaxed) {
                    let raw = latest_a_port.load(Ordering::Acquire);
                    if raw == 0 {
                        continue;
                    }
                    let probe = table.lookup_probe(RawWord(raw));
                    if probe.is_alive() {
                        assert_eq!(
                            probe.connected_owner, owner_a.0,
                            "lookup_probe paired owner_a's generation with another owner"
                        );
                        alive_hits += 1;
                    }
                }
                alive_hits
            }));
        }
        for _ in 0..4_096 {
            let pa = table
                .open_port(
                    0,
                    owner_a,
                    PortDriverKind::TcpSocketSim(Arc::new(TcpSocketSimDriver::new())),
                    PortConfig::default(),
                    host.as_ref(),
                )
                .unwrap();
            latest_a_port.store(pa.0, Ordering::Release);
            std::thread::yield_now();
            table.close_port(pa, ATOM_NORMAL, host.as_ref()).unwrap();

            let pb = table
                .open_port(
                    0,
                    owner_b,
                    PortDriverKind::TcpSocketSim(Arc::new(TcpSocketSimDriver::new())),
                    PortConfig::default(),
                    host.as_ref(),
                )
                .unwrap();
            let probe = table.lookup_probe(pb);
            assert!(probe.is_alive());
            assert_eq!(probe.connected_owner, owner_b.0);
            table.close_port(pb, ATOM_NORMAL, host.as_ref()).unwrap();
        }
        stop.store(true, Ordering::Relaxed);
        let total_hits: usize = readers.into_iter().map(|h| h.join().unwrap()).sum();
        assert!(total_hits > 0, "readers must observe live owner_a ports");
    }

    #[test]
    fn reentrant_trace_callback_can_call_set_active_mode_without_deadlock() {
        struct ReentrantTraceHost<'a> {
            table: &'a PortTable,
            local: LocalIoTrapHost,
            new_owner: RawWord,
            reentered: AtomicBool,
        }
        impl IoTrapHost for ReentrantTraceHost<'_> {
            fn register_io_trap(&self, t: IoTrapTicket) {
                self.local.register_io_trap(t);
            }
            fn complete_io_trap(&self, id: u64, port: RawWord, pid: RawWord, home: u16) {
                self.local.complete_io_trap(id, port, pid, home);
            }
            fn wake_home(&self, h: u16) {
                self.local.wake_home(h);
            }
            fn deliver_inet_reply(&self, p: RawWord, port: RawWord, ok: bool, err: Option<u32>) {
                self.local.deliver_inet_reply(p, port, ok, err);
            }
            fn deliver_port_data(&self, o: RawWord, p: RawWord, f: PortPacketFormat, d: &[u8]) {
                self.local.deliver_port_data(o, p, f, d);
            }
            fn deliver_port_down(
                &self,
                w: RawWord,
                r: u64,
                p: RawWord,
                n: u32,
                reason: &DetachedTerm,
            ) {
                self.local.deliver_port_down(w, r, p, n, reason);
            }
            fn deliver_port_exit(&self, l: RawWord, p: RawWord, r: u32) {
                self.local.deliver_port_exit(l, p, r);
            }
            fn deliver_port_link(&self, pid: RawWord, port: RawWord) -> bool {
                self.local.deliver_port_link(pid, port)
            }
            fn deliver_port_unlink(&self, pid: RawWord, port: RawWord) {
                self.local.deliver_port_unlink(pid, port);
            }
            fn deliver_port_status(&self, t: RawWord, p: RawWord, s: u32) {
                self.local.deliver_port_status(t, p, s);
            }
            fn resume_busy_waiter(&self, w: RawWord, p: RawWord) {
                self.local.resume_busy_waiter(w, p);
            }
            fn deliver_port_trace(&self, e: PortTraceEvent) {
                let port = e.port;
                let what = e.what;
                self.local.deliver_port_trace(e);
                if what == port_trace::ATOM_RECEIVE && !self.reentered.swap(true, Ordering::AcqRel)
                {
                    // Re-entering `set_active_mode` on the same port from a trace callback must
                    // not deadlock and must deliver buffered data strictly after `{Port, connected}`.
                    self.table
                        .set_active_mode(port, self.new_owner, ActiveMode::True, self)
                        .expect("re-entrant set_active_mode succeeds");
                }
            }
        }

        let table = PortTable::new(1, 64, ATOM_NORMAL, ATOM_NORMAL);
        let owner_a = RawWord::local_pid(0, 0, 1);
        let owner_b = RawWord::local_pid(1, 0, 2);
        let tracer = RawWord::local_pid(0, 0, 99);
        let host = ReentrantTraceHost {
            table: &table,
            local: LocalIoTrapHost::new(2),
            new_owner: owner_b,
            reentered: AtomicBool::new(false),
        };
        let port = table
            .open_port(
                0,
                owner_a,
                PortDriverKind::TcpSocketSim(Arc::new(TcpSocketSimDriver::new())),
                PortConfig::default(),
                &host,
            )
            .unwrap();
        table
            .push_inbound_packet(port, b"buffered_for_b", &host)
            .unwrap();
        table
            .set_tracing(
                port,
                None,
                true,
                port_trace::flags::RECEIVE | port_trace::flags::SEND,
                tracer,
                |_| true,
            )
            .unwrap()
            .unwrap();
        let _ = host.local.take_events();

        table
            .port_connect_msg(port, owner_a, owner_b, 99, &host)
            .unwrap();
        assert!(host.reentered.load(Ordering::Acquire));

        let events = host.local.take_events();
        let status_pos = events
            .iter()
            .position(|e| matches!(e, LocalPortEvent::PortStatus { target_pid, status_atom: 99, .. } if *target_pid == owner_a))
            .expect("former owner received connected status");
        let data_pos = events
            .iter()
            .position(|e| matches!(e, LocalPortEvent::PortData { target_pid, data, .. } if *target_pid == owner_b && data == b"buffered_for_b"))
            .expect("new owner received buffered packet after re-entrant set_active_mode");
        assert!(
            status_pos < data_pos,
            "connected status must precede packets staged by re-entrant set_active_mode: {events:?}"
        );
    }

    #[test]
    fn inbound_packet_before_owner_transfer_delivers_before_connected_status() {
        struct DelayedDataHost {
            local: LocalIoTrapHost,
            entered_tx: Mutex<Option<std::sync::mpsc::Sender<()>>>,
            release_rx: Mutex<Option<std::sync::mpsc::Receiver<()>>>,
        }
        impl IoTrapHost for DelayedDataHost {
            fn register_io_trap(&self, t: IoTrapTicket) {
                self.local.register_io_trap(t);
            }
            fn complete_io_trap(&self, id: u64, port: RawWord, pid: RawWord, home: u16) {
                self.local.complete_io_trap(id, port, pid, home);
            }
            fn wake_home(&self, h: u16) {
                self.local.wake_home(h);
            }
            fn deliver_inet_reply(&self, p: RawWord, port: RawWord, ok: bool, err: Option<u32>) {
                self.local.deliver_inet_reply(p, port, ok, err);
            }
            fn deliver_port_data(&self, o: RawWord, p: RawWord, f: PortPacketFormat, d: &[u8]) {
                if let Some(tx) = self.entered_tx.lock().unwrap().take() {
                    let _ = tx.send(());
                }
                if let Some(rx) = self.release_rx.lock().unwrap().take() {
                    let _ = rx.recv_timeout(std::time::Duration::from_secs(2));
                }
                self.local.deliver_port_data(o, p, f, d);
            }
            fn deliver_port_down(
                &self,
                w: RawWord,
                r: u64,
                p: RawWord,
                n: u32,
                reason: &DetachedTerm,
            ) {
                self.local.deliver_port_down(w, r, p, n, reason);
            }
            fn deliver_port_exit(&self, l: RawWord, p: RawWord, r: u32) {
                self.local.deliver_port_exit(l, p, r);
            }
            fn deliver_port_link(&self, pid: RawWord, port: RawWord) -> bool {
                self.local.deliver_port_link(pid, port)
            }
            fn deliver_port_unlink(&self, pid: RawWord, port: RawWord) {
                self.local.deliver_port_unlink(pid, port);
            }
            fn deliver_port_status(&self, t: RawWord, p: RawWord, s: u32) {
                self.local.deliver_port_status(t, p, s);
            }
            fn resume_busy_waiter(&self, w: RawWord, p: RawWord) {
                self.local.resume_busy_waiter(w, p);
            }
            fn deliver_port_trace(&self, e: PortTraceEvent) {
                self.local.deliver_port_trace(e);
            }
        }
        let table = Arc::new(PortTable::new(1, 64, ATOM_NORMAL, ATOM_NORMAL));
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let host = Arc::new(DelayedDataHost {
            local: LocalIoTrapHost::new(2),
            entered_tx: Mutex::new(Some(entered_tx)),
            release_rx: Mutex::new(Some(release_rx)),
        });
        let owner_a = RawWord::local_pid(0, 0, 1);
        let owner_b = RawWord::local_pid(1, 0, 2);
        let port = table
            .open_port(
                0,
                owner_a,
                PortDriverKind::TcpSocketSim(Arc::new(TcpSocketSimDriver::new())),
                PortConfig {
                    active_mode: ActiveMode::True,
                    ..PortConfig::default()
                },
                host.as_ref(),
            )
            .unwrap();
        let _ = host.local.take_events();

        let t_in = {
            let table = Arc::clone(&table);
            let host = Arc::clone(&host);
            std::thread::spawn(move || {
                table
                    .push_inbound_packet(port, b"before_transfer", host.as_ref())
                    .unwrap();
            })
        };
        entered_rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .expect("inbound delivery entered");
        let t_xfer = {
            let table = Arc::clone(&table);
            let host = Arc::clone(&host);
            std::thread::spawn(move || {
                table
                    .port_connect_msg(port, owner_a, owner_b, 99, host.as_ref())
                    .unwrap();
            })
        };
        // Give the transfer thread a brief moment to contend on delivery_lock, then release data.
        std::thread::sleep(std::time::Duration::from_millis(15));
        let _ = release_tx.send(());
        t_in.join().unwrap();
        t_xfer.join().unwrap();

        let events = host.local.take_events();
        let data_pos = events
            .iter()
            .position(|e| matches!(e, LocalPortEvent::PortData { target_pid, data, .. } if *target_pid == owner_a && data == b"before_transfer"))
            .expect("former owner received packet");
        let status_pos = events
            .iter()
            .position(|e| matches!(e, LocalPortEvent::PortStatus { target_pid, status_atom: 99, .. } if *target_pid == owner_a))
            .expect("former owner received connected status");
        assert!(
            data_pos < status_pos,
            "data for former owner must precede connected status: {events:?}"
        );
    }

    #[test]
    fn port_reservation_stays_invisible_until_publish_and_releases_on_drop() {
        let table = PortTable::new(1, 64, ATOM_NORMAL, ATOM_NORMAL);
        let host = LocalIoTrapHost::new(1);
        let owner = RawWord::local_pid(0, 0, 1);

        let reservation = table.reserve_port(0, owner).expect("reserve slot");
        let reserved_port = reservation.port();

        // Capacity is reserved, so a second open/reserve hits SystemLimit.
        assert_eq!(
            table.reserve_port(0, owner).err(),
            Some(PortError::SystemLimit)
        );

        // Unpublished slot must stay invisible to ports/0, probe, port_info, and exit/close.
        assert!(table.live_ports().is_empty());
        assert!(!table.lookup_probe(reserved_port).is_alive());
        assert!(table.port_info(reserved_port).is_none());
        let kill = DetachedTerm::immediate(RawWord::atom(ATOM_NORMAL));
        assert_eq!(
            table.close_port_now(reserved_port, &kill, &host),
            Err(PortError::BadArg)
        );

        // Dropping an unpublished reservation releases capacity silently with no events.
        drop(reservation);
        assert!(host.take_events().is_empty());
        assert_eq!(table.live_port_count(), 0);

        // Re-reserving and publishing makes the port visible and linked.
        let reservation2 = table.reserve_port(0, owner).expect("re-reserve slot");
        let port = reservation2
            .publish(
                PortDriverKind::TcpSocketSim(Arc::new(TcpSocketSimDriver::new())),
                PortConfig::default(),
                &host,
            )
            .expect("publish reserved port");
        assert_eq!(table.live_ports(), vec![port]);
        assert!(table.lookup_probe(port).is_alive());
        table.close_port(port, ATOM_NORMAL, &host).expect("close");
    }

    #[test]
    fn inbound_message_before_owner_transfer_delivers_before_connected_status() {
        struct DelayedMsgHost {
            local: LocalIoTrapHost,
            entered_tx: Mutex<Option<std::sync::mpsc::Sender<()>>>,
            release_rx: Mutex<Option<std::sync::mpsc::Receiver<()>>>,
        }
        impl IoTrapHost for DelayedMsgHost {
            fn register_io_trap(&self, t: IoTrapTicket) {
                self.local.register_io_trap(t);
            }
            fn complete_io_trap(&self, id: u64, port: RawWord, pid: RawWord, home: u16) {
                self.local.complete_io_trap(id, port, pid, home);
            }
            fn wake_home(&self, h: u16) {
                self.local.wake_home(h);
            }
            fn deliver_inet_reply(&self, p: RawWord, port: RawWord, ok: bool, err: Option<u32>) {
                self.local.deliver_inet_reply(p, port, ok, err);
            }
            fn deliver_port_data(&self, o: RawWord, p: RawWord, f: PortPacketFormat, d: &[u8]) {
                self.local.deliver_port_data(o, p, f, d);
            }
            fn deliver_port_message(&self, o: RawWord, p: RawWord, payload: DetachedTerm) {
                if let Some(tx) = self.entered_tx.lock().unwrap().take() {
                    let _ = tx.send(());
                }
                if let Some(rx) = self.release_rx.lock().unwrap().take() {
                    let _ = rx.recv_timeout(std::time::Duration::from_secs(2));
                }
                self.local.deliver_port_message(o, p, payload);
            }
            fn deliver_port_down(
                &self,
                w: RawWord,
                r: u64,
                p: RawWord,
                n: u32,
                reason: &DetachedTerm,
            ) {
                self.local.deliver_port_down(w, r, p, n, reason);
            }
            fn deliver_port_exit(&self, l: RawWord, p: RawWord, r: u32) {
                self.local.deliver_port_exit(l, p, r);
            }
            fn deliver_port_link(&self, pid: RawWord, port: RawWord) -> bool {
                self.local.deliver_port_link(pid, port)
            }
            fn deliver_port_unlink(&self, pid: RawWord, port: RawWord) {
                self.local.deliver_port_unlink(pid, port);
            }
            fn deliver_port_status(&self, t: RawWord, p: RawWord, s: u32) {
                self.local.deliver_port_status(t, p, s);
            }
            fn resume_busy_waiter(&self, w: RawWord, p: RawWord) {
                self.local.resume_busy_waiter(w, p);
            }
            fn deliver_port_trace(&self, e: PortTraceEvent) {
                self.local.deliver_port_trace(e);
            }
        }
        let table = Arc::new(PortTable::new(1, 64, ATOM_NORMAL, ATOM_NORMAL));
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let host = Arc::new(DelayedMsgHost {
            local: LocalIoTrapHost::new(2),
            entered_tx: Mutex::new(Some(entered_tx)),
            release_rx: Mutex::new(Some(release_rx)),
        });
        let owner_a = RawWord::local_pid(0, 0, 1);
        let owner_b = RawWord::local_pid(1, 0, 2);
        let port = table
            .open_port(
                0,
                owner_a,
                PortDriverKind::TcpSocketSim(Arc::new(TcpSocketSimDriver::new())),
                PortConfig {
                    active_mode: ActiveMode::True,
                    ..PortConfig::default()
                },
                host.as_ref(),
            )
            .unwrap();
        let _ = host.local.take_events();

        let t_in = {
            let table = Arc::clone(&table);
            let host = Arc::clone(&host);
            std::thread::spawn(move || {
                table
                    .push_inbound_message(
                        port,
                        Some(5),
                        DetachedTerm::immediate(RawWord::small(1)),
                        host.as_ref(),
                    )
                    .unwrap();
            })
        };
        entered_rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .expect("inbound message entered drain");

        let t_connect = {
            let table = Arc::clone(&table);
            let host = Arc::clone(&host);
            std::thread::spawn(move || {
                table
                    .port_connect_msg(port, owner_a, owner_b, 99, host.as_ref())
                    .unwrap();
            })
        };
        std::thread::sleep(std::time::Duration::from_millis(20));
        let _ = release_tx.send(());
        t_in.join().unwrap();
        t_connect.join().unwrap();

        let events = host.local.take_events();
        let msg_pos = events
            .iter()
            .position(|e| matches!(e, LocalPortEvent::PortMessage { target_pid, .. } if *target_pid == owner_a))
            .expect("former owner received message");
        let status_pos = events
            .iter()
            .position(|e| matches!(e, LocalPortEvent::PortStatus { target_pid, status_atom: 99, .. } if *target_pid == owner_a))
            .expect("former owner received connected status");
        assert!(
            msg_pos < status_pos,
            "list/line message for former owner must precede connected status: {events:?}"
        );
        let info = table.port_info(port).unwrap();
        assert_eq!(info.input_bytes, 5);
        assert_eq!(info.input_msgs, 1);
    }

    /// A driver's last messages before `driver_exit` reach their receivers
    /// after the port stops answering lookups and before any exit signal.
    #[test]
    fn exit_port_after_retires_the_port_before_its_last_messages() {
        type Events = Arc<Mutex<Vec<String>>>;
        struct ClosingDriver(Events);
        impl PortDriver for ClosingDriver {
            fn driver_name(&self) -> &'static str {
                "exit_test"
            }
            fn try_write_now(&self, _data: &[u8]) -> SyncWriteOutcome {
                SyncWriteOutcome::Completed
            }
            fn control(&self, _command: u32, _data: &[u8]) -> Result<Vec<u8>, u32> {
                Ok(Vec::new())
            }
            fn call(&self, _command: u32, _data: &[u8]) -> Result<Vec<u8>, u32> {
                Ok(Vec::new())
            }
            fn close(&self) {
                self.0.lock().unwrap().push("drv_close".into());
            }
        }
        struct RecordingHost(Events);
        impl RecordingHost {
            fn push(&self, event: String) {
                self.0.lock().unwrap().push(event);
            }
        }
        impl IoTrapHost for RecordingHost {
            fn register_io_trap(&self, _: IoTrapTicket) {}
            fn complete_io_trap(&self, _: u64, _: RawWord, _: RawWord, _: u16) {}
            fn wake_home(&self, _: u16) {}
            fn deliver_inet_reply(&self, _: RawWord, _: RawWord, _: bool, _: Option<u32>) {}
            fn deliver_port_data(&self, pid: RawWord, _: RawWord, _: PortPacketFormat, d: &[u8]) {
                self.push(format!("data {:?} {d:?}", pid.as_pid()));
            }
            fn deliver_port_message(&self, pid: RawWord, _: RawWord, _: DetachedTerm) {
                self.push(format!("message {:?}", pid.as_pid()));
            }
            fn deliver_port_down(
                &self,
                pid: RawWord,
                _: u64,
                _: RawWord,
                _: u32,
                _: &DetachedTerm,
            ) {
                self.push(format!("down {:?}", pid.as_pid()));
            }
            fn deliver_port_exit(&self, pid: RawWord, _: RawWord, _: u32) {
                self.push(format!("exit {:?}", pid.as_pid()));
            }
            fn deliver_port_link(&self, _: RawWord, _: RawWord) -> bool {
                true
            }
            fn deliver_port_unlink(&self, pid: RawWord, _: RawWord) {
                self.push(format!("unlink {:?}", pid.as_pid()));
            }
            fn deliver_port_status(&self, _: RawWord, _: RawWord, _: u32) {}
            fn resume_busy_waiter(&self, _: RawWord, _: RawWord) {}
            fn deliver_port_trace(&self, event: PortTraceEvent) {
                let what = match event.what {
                    port_trace::ATOM_GETTING_UNLINKED => "getting_unlinked",
                    port_trace::ATOM_CLOSED => "closed",
                    port_trace::ATOM_SEND => "send",
                    _ => "other",
                };
                self.push(format!("trace {what}"));
            }
        }

        let events: Events = Arc::default();
        let host = RecordingHost(Arc::clone(&events));
        let table = PortTable::new(1, 64, ATOM_NORMAL, ATOM_NORMAL);
        let owner = RawWord::local_pid(0, 0, 1);
        let linked = RawWord::local_pid(0, 0, 2);
        let watcher = RawWord::local_pid(0, 0, 3);
        let tracer = RawWord::local_pid(0, 0, 4);
        let port = table
            .open_port(
                0,
                owner,
                PortDriverKind::Custom(Box::new(ClosingDriver(Arc::clone(&events)))),
                PortConfig::default(),
                &host,
            )
            .unwrap();
        table.link_port(port, linked, &host).unwrap();
        assert!(table.monitor_port(port, watcher, 7, 0, &host));
        let flags = port_trace::flags::PORTS | port_trace::flags::SEND;
        assert_eq!(
            table.set_tracing(port, None, true, flags, tracer, |_| true),
            Some(Ok(()))
        );
        events.lock().unwrap().clear();

        let reason = DetachedTerm::immediate(RawWord::atom(ATOM_NORMAL));
        table
            .exit_port_after(port, &reason, true, &host, |words| {
                assert!(
                    table.port_info(port).is_none(),
                    "port still answers port_info"
                );
                assert!(table.lookup_probe(port).connected_owner == 0);
                assert_eq!(words.owner(), owner);
                assert_eq!(
                    words.tracers().len(),
                    1,
                    "the session snapshot traces the last messages"
                );
                host.push("last".into());
                words.message(DetachedTerm::immediate(RawWord::atom(ATOM_NORMAL)));
                words.data(b"x");
            })
            .unwrap();

        assert_eq!(
            *events.lock().unwrap(),
            [
                "last".to_string(),
                "trace send".into(),
                format!("message {:?}", owner.as_pid()),
                "trace send".into(),
                format!("data {:?} [120]", owner.as_pid()),
                format!("unlink {:?}", owner.as_pid()),
                "trace getting_unlinked".into(),
                "drv_close".into(),
                "trace closed".into(),
                format!("exit {:?}", linked.as_pid()),
                format!("down {:?}", watcher.as_pid()),
            ]
        );

        // A port that is already gone sends nothing more.
        let mut ran = false;
        assert_eq!(
            table.exit_port_after(port, &reason, true, &host, |_| ran = true),
            Err(PortError::BadArg)
        );
        assert!(!ran);
    }

    #[test]
    fn a_port_closed_at_once_retires_its_driver_while_still_live() {
        struct RetiringDriver {
            table: std::sync::Weak<PortTable>,
            port: Arc<AtomicU64>,
            events: Arc<Mutex<Vec<(&'static str, bool)>>>,
        }
        impl RetiringDriver {
            fn saw(&self, event: &'static str) {
                let port = RawWord(self.port.load(Ordering::Relaxed));
                let table = self.table.upgrade().unwrap();
                let live = table.lookup_probe(port).is_alive();
                self.events.lock().unwrap().push((event, live));
            }
        }
        impl PortDriver for RetiringDriver {
            fn driver_name(&self) -> &'static str {
                "retiring_test"
            }
            fn try_write_now(&self, _data: &[u8]) -> SyncWriteOutcome {
                SyncWriteOutcome::Completed
            }
            fn control(&self, _command: u32, _data: &[u8]) -> Result<Vec<u8>, u32> {
                Ok(Vec::new())
            }
            fn call(&self, _command: u32, _data: &[u8]) -> Result<Vec<u8>, u32> {
                Ok(Vec::new())
            }
            fn abort_pending_controls(&self, _tracers: &[PortTracer]) {
                self.saw("abort");
            }
            fn flush(&self) -> bool {
                self.saw("flush");
                false
            }
            fn retire(&self) {
                self.saw("retire");
            }
            fn close(&self) {
                self.saw("close");
            }
        }

        let host = LocalIoTrapHost::new(1);
        let table = Arc::new(PortTable::new(1, 64, ATOM_NORMAL, 77));
        let normal = DetachedTerm::immediate(RawWord::atom(ATOM_NORMAL));
        for (now, first) in [(true, "retire"), (false, "flush")] {
            let (port, events) = (Arc::new(AtomicU64::new(0)), Arc::default());
            let driver = RetiringDriver {
                table: Arc::downgrade(&table),
                port: Arc::clone(&port),
                events: Arc::clone(&events),
            };
            let driver = PortDriverKind::Custom(Box::new(driver));
            let owner = RawWord::local_pid(0, 0, 1);
            let opened = table
                .open_port(0, owner, driver, PortConfig::default(), &host)
                .unwrap();
            port.store(opened.0, Ordering::Relaxed);
            let closed = if now {
                table.close_port_now(opened, &normal, &host)
            } else {
                table.close_port_with_reason(opened, &normal, &host)
            };
            assert_eq!(closed, Ok(()));
            let seen = events.lock().unwrap().clone();
            assert_eq!(seen, [(first, true), ("abort", false), ("close", false)]);
        }
    }

    #[test]
    fn deferred_port_closed_strictly_follows_close_start_effects_and_driver_close() {
        struct FlushingDriver {
            events: Arc<Mutex<Vec<&'static str>>>,
            flush_started: std::sync::mpsc::Sender<()>,
        }
        impl PortDriver for FlushingDriver {
            fn driver_name(&self) -> &'static str {
                "flushing_test"
            }
            fn try_write_now(&self, _data: &[u8]) -> SyncWriteOutcome {
                SyncWriteOutcome::Completed
            }
            fn control(&self, _command: u32, _data: &[u8]) -> Result<Vec<u8>, u32> {
                Ok(Vec::new())
            }
            fn call(&self, _command: u32, _data: &[u8]) -> Result<Vec<u8>, u32> {
                Ok(Vec::new())
            }
            fn flush(&self) -> bool {
                let _ = self.flush_started.send(());
                true
            }
            fn close(&self) {
                self.events.lock().unwrap().push("drv_close");
            }
        }

        struct OrderingHost {
            events: Arc<Mutex<Vec<&'static str>>>,
            finish_done_rx: Mutex<Option<std::sync::mpsc::Receiver<()>>>,
        }
        impl IoTrapHost for OrderingHost {
            fn register_io_trap(&self, _ticket: IoTrapTicket) {}
            fn complete_io_trap(&self, _id: u64, _port: RawWord, _pid: RawWord, _home: u16) {
                self.events.lock().unwrap().push("complete_io_trap");
            }
            fn wake_home(&self, _sched_home: u16) {}
            fn deliver_inet_reply(
                &self,
                _target_pid: RawWord,
                _port_word: RawWord,
                _ok: bool,
                _err_atom: Option<u32>,
            ) {
            }
            fn deliver_port_data(
                &self,
                _target_pid: RawWord,
                _port_word: RawWord,
                _format: PortPacketFormat,
                _data: &[u8],
            ) {
            }
            fn deliver_port_down(
                &self,
                _watcher_pid: RawWord,
                _monitor_ref_id: u64,
                _port_word: RawWord,
                _name: u32,
                _reason: &DetachedTerm,
            ) {
                self.events.lock().unwrap().push("down");
            }
            fn deliver_port_exit(&self, _linked_pid: RawWord, _port_word: RawWord, _reason: u32) {
                // Wait for the background flusher thread to invoke `finish_close`
                // while `port_close_msg` is mid-way through close-start effects.
                if let Some(rx) = self.finish_done_rx.lock().unwrap().take() {
                    let _ = rx.recv_timeout(std::time::Duration::from_secs(2));
                }
                self.events.lock().unwrap().push("exit");
            }
            fn deliver_port_link(&self, _pid: RawWord, _port_word: RawWord) -> bool {
                true
            }
            fn deliver_port_unlink(&self, _pid: RawWord, _port_word: RawWord) {}
            fn deliver_port_status(
                &self,
                _target_pid: RawWord,
                _port_word: RawWord,
                _status_atom: u32,
            ) {
                self.events.lock().unwrap().push("port_closed_status");
            }
            fn resume_busy_waiter(&self, _waiter_pid: RawWord, _port_word: RawWord) {
                self.events.lock().unwrap().push("resume_busy_waiter");
            }
            fn deliver_port_trace(&self, event: PortTraceEvent) {
                let tag = match event.what {
                    port_trace::ATOM_RECEIVE => "trace_receive",
                    port_trace::ATOM_CLOSED => "trace_closed",
                    port_trace::ATOM_SEND => "trace_send_closed",
                    _ => "trace_other",
                };
                self.events.lock().unwrap().push(tag);
            }
        }

        let events = Arc::new(Mutex::new(Vec::new()));
        let (flush_tx, flush_rx) = std::sync::mpsc::channel();
        let (finish_done_tx, finish_done_rx) = std::sync::mpsc::channel();
        let host = Arc::new(OrderingHost {
            events: Arc::clone(&events),
            finish_done_rx: Mutex::new(Some(finish_done_rx)),
        });
        let table = Arc::new(PortTable::new(2, 64, ATOM_NORMAL, 77));
        let owner = RawWord::local_pid(0, 0, 1);
        let watcher = RawWord::local_pid(0, 0, 2);
        let tracer = RawWord::local_pid(0, 0, 3);
        let port = table
            .open_port(
                0,
                owner,
                PortDriverKind::Custom(Box::new(FlushingDriver {
                    events: Arc::clone(&events),
                    flush_started: flush_tx,
                })),
                PortConfig::default(),
                host.as_ref(),
            )
            .unwrap();
        assert!(table.monitor_port(port, watcher, 42, 0, host.as_ref()));
        let all_flags =
            port_trace::flags::PORTS | port_trace::flags::SEND | port_trace::flags::RECEIVE;
        assert_eq!(
            table.set_tracing(port, None, true, all_flags, tracer, |_| true),
            Some(Ok(()))
        );

        // Background flusher waits until `d.flush()` fires inside `port_close_msg`,
        // then immediately invokes `finish_close` before close-start effects finish.
        let flusher = {
            let table = Arc::clone(&table);
            let host = Arc::clone(&host);
            std::thread::spawn(move || {
                flush_rx
                    .recv_timeout(std::time::Duration::from_secs(2))
                    .expect("flush started");
                table.finish_close(port, host.as_ref());
                let _ = finish_done_tx.send(());
            })
        };

        table
            .port_close_msg(port, owner, ATOM_NORMAL, 77, host.as_ref())
            .expect("port_close_msg");
        flusher.join().unwrap();

        let recorded = events.lock().unwrap().clone();
        assert_eq!(
            recorded,
            vec![
                "trace_receive",
                "trace_closed",
                "exit",
                "down",
                "drv_close",
                "trace_send_closed",
                "port_closed_status",
            ],
            "close-start effects and drv.close() must strictly precede deferred {{Port, closed}}"
        );
        assert!(table.port_info(port).is_none());
    }
}
