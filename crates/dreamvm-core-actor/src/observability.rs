//! Single-gate observability bitmask (`gate_bits`), always-on per-scheduler `2 MiB`
//! (`65,536 × 32 B`) `FlightRing` black-box flight recorder, 4-bucket `ActorWaitProfile`,
//! and crash-frozen `IncidentId(u64)` registry (`100%` `#![forbid(unsafe_code)]`).

use core::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use dreamvm_core_word::RawWord;

/// Default per-scheduler `FlightRing` slot count (`65,536 × 32 B == 2 MiB`).
pub const DEFAULT_SCHED_FLIGHT_RING_SLOTS: usize = 65_536;

/// Per-actor observability and continuation gate flags stored in `ActorHot.gates` (`0x0C`).
pub mod gate_bits {
    /// Actor has a parked Rust `SuspendedContinuation` underneath an active `BeamHome` frame.
    pub const SUSPENDED_CONT: u32 = 1 << 0;
    /// Call-entry tracing active on this actor.
    pub const TRACE_CALLS: u32 = 1 << 1;
    /// Process lifecycle (`spawn`, `exit`, `link`) tracing active.
    pub const TRACE_PROCS: u32 = 1 << 2;
    /// Message `send` / `recv` tracing active.
    pub const TRACE_SEND_RECV: u32 = 1 << 3;
    /// Shadow stack frames maintained across tail calls.
    pub const SHADOW_STACK: u32 = 1 << 4;
    /// Breakpoint trap armed.
    pub const DEBUG_BREAK: u32 = 1 << 5;
    /// Causal sequence token propagation (`seq_trace`).
    pub const SEQ_CAUSAL: u32 = 1 << 6;
    /// GenServer state-lineage capture armed.
    pub const STATE_LINEAGE: u32 = 1 << 7;
    /// Exclude actor from native JIT entry (`force interpreter`).
    pub const JIT_EXCLUDE: u32 = 1 << 8;
    /// Record `32 B` `FlightEvent`s into the scheduler's `FlightRing`.
    pub const FLIGHT_RING: u32 = 1 << 9;
    /// Scheduling (`running`, `running_procs`, `exiting`) tracing active.
    pub const TRACE_RUNNING: u32 = 1 << 10;

    /// Combined mask tested in a single instruction to check if per-actor trace/flight gates are active.
    pub const FLIGHT_ACTIVE_MASK: u32 = FLIGHT_RING | TRACE_PROCS | TRACE_SEND_RECV | TRACE_CALLS;

    /// Gates that require interpreter execution (`JIT_EXCLUDE` must stay raised while any is armed).
    pub const INTERP_REQUIRED_MASK: u32 = TRACE_CALLS | SHADOW_STACK | DEBUG_BREAK | STATE_LINEAGE;
}

/// Discriminant for `32 B` `FlightEvent` records (`Call` is intentionally excluded from `FlightRing`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum FlightKind {
    Empty = 0,
    SchedIn = 1,
    SchedOut = 2,
    Send = 3,
    Recv = 4,
    Spawn = 5,
    Exit = 6,
    Link = 7,
    Gc = 8,
    BoundaryCross = 9,
    Dirty = 10,
}

impl FlightKind {
    #[inline(always)]
    #[must_use]
    pub const fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::SchedIn,
            2 => Self::SchedOut,
            3 => Self::Send,
            4 => Self::Recv,
            5 => Self::Spawn,
            6 => Self::Exit,
            7 => Self::Link,
            8 => Self::Gc,
            9 => Self::BoundaryCross,
            10 => Self::Dirty,
            _ => Self::Empty,
        }
    }

    #[inline(always)]
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Empty => "empty",
            Self::SchedIn => "sched_in",
            Self::SchedOut => "sched_out",
            Self::Send => "send",
            Self::Recv => "recv",
            Self::Spawn => "spawn",
            Self::Exit => "exit",
            Self::Link => "link",
            Self::Gc => "gc",
            Self::BoundaryCross => "boundary_cross",
            Self::Dirty => "dirty",
        }
    }
}

/// Explicit deschedule classification carried on `FlightKind::SchedOut` events to separate
/// `run_queue_wait`, `receive_wait`, and `trap_offload_wait` without ambiguity.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
#[repr(u8)]
pub enum DescheduleReason {
    #[default]
    None = 0,
    /// Preempted after exhausting reduction budget (enters `run_queue_wait`).
    Preempt = 1,
    /// Parked waiting on selective/FIFO mailbox delivery or timer timeout (`receive_wait`).
    RecvWait = 2,
    /// Parked on async I/O, dirty NIF pool, code op, or native async/thread offload (`trap_offload_wait`).
    TrapOffload = 3,
    /// Cooperative yield (`erlang:yield/0` or runnable slice handoff -> `run_queue_wait`).
    Yield = 4,
    /// Process terminated (`normal` or abnormal exit).
    Exited = 5,
}

impl DescheduleReason {
    #[inline(always)]
    #[must_use]
    pub const fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Preempt,
            2 => Self::RecvWait,
            3 => Self::TrapOffload,
            4 => Self::Yield,
            5 => Self::Exited,
            _ => Self::None,
        }
    }

    #[inline(always)]
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Preempt => "preempt",
            Self::RecvWait => "recv_wait",
            Self::TrapOffload => "trap_offload",
            Self::Yield => "yield",
            Self::Exited => "exited",
        }
    }
}

/// Four mutually exclusive wall-clock / virtual-clock lifetime buckets per actor.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
#[repr(u8)]
pub enum WaitBucket {
    #[default]
    RunQueueWait = 0,
    Executing = 1,
    ReceiveWait = 2,
    TrapOffloadWait = 3,
    Exited = 4,
}

impl WaitBucket {
    #[inline(always)]
    #[must_use]
    pub const fn from_u8(v: u8) -> Self {
        match v {
            0 => Self::RunQueueWait,
            1 => Self::Executing,
            2 => Self::ReceiveWait,
            3 => Self::TrapOffloadWait,
            _ => Self::Exited,
        }
    }
}

/// Cumulative 4-bucket wait profile snapshot for one actor (in nanoseconds).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct ActorWaitProfile {
    pub executing_ns: u64,
    pub run_queue_wait_ns: u64,
    pub receive_wait_ns: u64,
    pub trap_offload_wait_ns: u64,
}

/// Exact **32-byte** (`0.5` cache line) black-box flight-recorder entry.
///
/// `home_tag` packs `HomeTag` in bits `0..4` and [`DescheduleReason`] in bits `4..8`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(C)]
pub struct FlightEvent {
    pub seq: u64,
    pub actor_pid: RawWord,
    pub peer_or_aux: u64,
    pub reductions: u32,
    pub sched_id: u16,
    pub kind: FlightKind,
    pub home_tag: u8,
}

const _: () = assert!(core::mem::size_of::<FlightEvent>() == 32);

impl FlightEvent {
    #[inline(always)]
    #[must_use]
    pub const fn pack_home_and_reason(home_tag: u8, reason: DescheduleReason) -> u8 {
        (home_tag & 0x0F) | ((reason as u8) << 4)
    }

    #[inline(always)]
    #[must_use]
    pub const fn home_tag_raw(self) -> u8 {
        self.home_tag & 0x0F
    }

    #[inline(always)]
    #[must_use]
    pub const fn deschedule_reason(self) -> DescheduleReason {
        DescheduleReason::from_u8(self.home_tag >> 4)
    }

    #[inline(always)]
    fn pack_words(self) -> [u64; 4] {
        let w3 = (self.reductions as u64)
            | ((self.sched_id as u64) << 32)
            | ((self.kind as u64) << 48)
            | ((self.home_tag as u64) << 56);
        [self.seq, self.actor_pid.0, self.peer_or_aux, w3]
    }

    #[inline(always)]
    fn unpack_words(w: [u64; 4]) -> Self {
        Self {
            seq: w[0],
            actor_pid: RawWord(w[1]),
            peer_or_aux: w[2],
            reductions: w[3] as u32,
            sched_id: (w[3] >> 32) as u16,
            kind: FlightKind::from_u8((w[3] >> 48) as u8),
            home_tag: (w[3] >> 56) as u8,
        }
    }
}

#[repr(C)]
struct AtomicFlightSlot {
    words: [AtomicU64; 4],
}

const _: () = assert!(core::mem::size_of::<AtomicFlightSlot>() == 32);

/// Crash-time diagnostic bundle extracted from `FlightRing` without stopping healthy actors.
#[derive(Clone, Debug)]
pub struct IncidentSnapshot {
    pub crashed_pid: RawWord,
    pub recent_senders: Vec<RawWord>,
    pub actor_events: Vec<FlightEvent>,
}

/// Monotonic per-VM incident correlation identifier stamped on abnormal exits and crashdumps.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct IncidentId(pub u64);

/// Frozen post-mortem incident record retrievable via `dreamvm:incident_info/1`.
#[derive(Clone, Debug)]
pub struct IncidentRecord {
    pub id: IncidentId,
    pub timestamp_ns: u64,
    pub crashed_pid: RawWord,
    pub sched_id: u16,
    pub exit_reason: String,
    pub recent_senders: Vec<RawWord>,
    pub actor_events: Vec<FlightEvent>,
    pub wait_profile: ActorWaitProfile,
    pub native_backtrace: Option<String>,
    pub inspected_state: Option<String>,
}

/// Bounded per-VM registry of crash-frozen [`IncidentRecord`]s (`dreamvm:incident_info/1`).
pub struct IncidentRegistry {
    next_id: AtomicU64,
    records: Mutex<Vec<IncidentRecord>>,
}

impl Default for IncidentRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl IncidentRegistry {
    pub const MAX_RETAINED_INCIDENTS: usize = 64;

    #[must_use]
    pub const fn new() -> Self {
        Self {
            next_id: AtomicU64::new(1),
            records: Mutex::new(Vec::new()),
        }
    }

    pub fn record_incident(
        &self,
        timestamp_ns: u64,
        crashed_pid: RawWord,
        sched_id: u16,
        exit_reason: String,
        snapshot: IncidentSnapshot,
        wait_profile: ActorWaitProfile,
        native_backtrace: Option<String>,
        inspected_state: Option<String>,
    ) -> IncidentId {
        let id = IncidentId(self.next_id.fetch_add(1, Ordering::Relaxed));
        let mut guard = self
            .records
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.len() >= Self::MAX_RETAINED_INCIDENTS {
            guard.remove(0);
        }
        guard.push(IncidentRecord {
            id,
            timestamp_ns,
            crashed_pid,
            sched_id,
            exit_reason,
            recent_senders: snapshot.recent_senders,
            actor_events: snapshot.actor_events,
            wait_profile,
            native_backtrace,
            inspected_state,
        });
        id
    }

    #[must_use]
    pub fn get(&self, id: IncidentId) -> Option<IncidentRecord> {
        let guard = self
            .records
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.iter().find(|r| r.id == id).cloned()
    }

    #[must_use]
    pub fn recent(&self) -> Vec<IncidentRecord> {
        self.records
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

fn alloc_flight_slots(cap: usize) -> Box<[AtomicFlightSlot]> {
    let mut slots = Vec::with_capacity(cap);
    slots.resize_with(cap, || AtomicFlightSlot {
        words: [
            AtomicU64::new(0),
            AtomicU64::new(0),
            AtomicU64::new(0),
            AtomicU64::new(0),
        ],
    });
    slots.into_boxed_slice()
}

/// Wait-free power-of-two `32 B`-slot black-box event ring (`100%` `#![forbid(unsafe_code)]`).
///
/// Per-scheduler rings (`DEFAULT_SCHED_FLIGHT_RING_SLOTS = 65,536` -> `2 MiB`) use
/// [`Self::record_local`] with a scheduler-owned `u64` cursor (`0` atomic RMWs, `0` locks,
/// `0` heap allocations after initialization) and lazy backing-slice materialization so
/// offline schedulers consume `0 B`.
pub struct FlightRing {
    slots: OnceLock<Box<[AtomicFlightSlot]>>,
    mask: usize,
    write_seq: AtomicU64,
    first_ts_ns: AtomicU64,
    last_ts_ns: AtomicU64,
}

impl Default for FlightRing {
    fn default() -> Self {
        Self::with_capacity_pow2(DEFAULT_SCHED_FLIGHT_RING_SLOTS)
    }
}

impl FlightRing {
    #[must_use]
    pub fn with_capacity_pow2(capacity: usize) -> Self {
        let cap = capacity.next_power_of_two().max(16);
        Self {
            slots: OnceLock::new(),
            mask: cap - 1,
            write_seq: AtomicU64::new(1),
            first_ts_ns: AtomicU64::new(0),
            last_ts_ns: AtomicU64::new(0),
        }
    }

    #[inline(always)]
    #[must_use]
    pub const fn capacity(&self) -> usize {
        self.mask + 1
    }

    #[inline(always)]
    fn ensure_slots(&self) -> &[AtomicFlightSlot] {
        self.slots.get_or_init(|| alloc_flight_slots(self.mask + 1))
    }

    /// Single-writer scheduler-local append (`0` `LOCK XADD` atomic RMWs, `0` locks, `0` allocs).
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    pub fn record_local(
        &self,
        local_seq: &mut u64,
        sched_id: u16,
        actor_pid: RawWord,
        home_tag: u8,
        reason: DescheduleReason,
        kind: FlightKind,
        reductions: u32,
        peer_or_aux: u64,
        now_ns: u64,
    ) -> u64 {
        let seq = *local_seq;
        *local_seq = seq.wrapping_add(1);
        let slots = self.ensure_slots();
        let packed = (FlightEvent {
            seq,
            actor_pid,
            peer_or_aux,
            reductions,
            sched_id,
            kind,
            home_tag: FlightEvent::pack_home_and_reason(home_tag, reason),
        })
        .pack_words();
        let slot = &slots[(seq as usize) & self.mask];
        slot.words[0].store(0, Ordering::Relaxed);
        slot.words[1].store(packed[1], Ordering::Relaxed);
        slot.words[2].store(packed[2], Ordering::Relaxed);
        slot.words[3].store(packed[3], Ordering::Relaxed);
        slot.words[0].store(packed[0], Ordering::Release);
        if seq == 1 && now_ns != 0 {
            self.first_ts_ns.store(now_ns, Ordering::Relaxed);
        }
        if now_ns != 0 {
            self.last_ts_ns.store(now_ns, Ordering::Relaxed);
        }
        self.write_seq.store(*local_seq, Ordering::Relaxed);
        seq
    }

    /// Multi-writer wait-free O(1) flight event append (`1` `fetch_add` + `4` stores).
    #[inline]
    pub fn record(
        &self,
        sched_id: u16,
        actor_pid: RawWord,
        home_tag: u8,
        kind: FlightKind,
        reductions: u32,
        peer_or_aux: u64,
    ) -> u64 {
        self.record_with_reason(
            sched_id,
            actor_pid,
            home_tag,
            DescheduleReason::None,
            kind,
            reductions,
            peer_or_aux,
        )
    }

    /// Multi-writer wait-free O(1) flight event append with explicit [`DescheduleReason`].
    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub fn record_with_reason(
        &self,
        sched_id: u16,
        actor_pid: RawWord,
        home_tag: u8,
        reason: DescheduleReason,
        kind: FlightKind,
        reductions: u32,
        peer_or_aux: u64,
    ) -> u64 {
        let seq = self.write_seq.fetch_add(1, Ordering::Relaxed);
        let slots = self.ensure_slots();
        let packed = (FlightEvent {
            seq,
            actor_pid,
            peer_or_aux,
            reductions,
            sched_id,
            kind,
            home_tag: FlightEvent::pack_home_and_reason(home_tag, reason),
        })
        .pack_words();
        let slot = &slots[(seq as usize) & self.mask];
        slot.words[0].store(0, Ordering::Relaxed);
        slot.words[1].store(packed[1], Ordering::Relaxed);
        slot.words[2].store(packed[2], Ordering::Relaxed);
        slot.words[3].store(packed[3], Ordering::Relaxed);
        slot.words[0].store(packed[0], Ordering::Release);
        seq
    }

    /// Returns `(total_written_events, first_ts_ns, last_ts_ns)` coverage metadata for snapshots.
    #[must_use]
    pub fn coverage_bounds(&self) -> (u64, u64, u64) {
        let written = self.write_seq.load(Ordering::Relaxed).saturating_sub(1);
        (
            written,
            self.first_ts_ns.load(Ordering::Relaxed),
            self.last_ts_ns.load(Ordering::Relaxed),
        )
    }

    /// Returns all coherent recorded events ordered monotonically by `seq`.
    #[must_use]
    pub fn snapshot(&self) -> Vec<FlightEvent> {
        let Some(slots) = self.slots.get() else {
            return Vec::new();
        };
        let mut out = Vec::with_capacity(slots.len().min(1024));
        for slot in &**slots {
            let s1 = slot.words[0].load(Ordering::Acquire);
            if s1 == 0 {
                continue;
            }
            let w1 = slot.words[1].load(Ordering::Relaxed);
            let w2 = slot.words[2].load(Ordering::Relaxed);
            let w3 = slot.words[3].load(Ordering::Relaxed);
            let s2 = slot.words[0].load(Ordering::Acquire);
            if s1 == s2 {
                let ev = FlightEvent::unpack_words([s1, w1, w2, w3]);
                if ev.kind != FlightKind::Empty {
                    out.push(ev);
                }
            }
        }
        out.sort_by_key(|e| e.seq);
        out
    }

    /// Returns at most the newest `limit` coherent events from this ring.
    #[must_use]
    pub fn snapshot_tail(&self, limit: usize) -> Vec<FlightEvent> {
        let mut all = self.snapshot();
        if all.len() > limit {
            all.drain(0..all.len() - limit);
        }
        all
    }

    /// Extracts a crash-time `IncidentSnapshot` listing recent unique senders (`Send` events
    /// whose `peer_or_aux == crashed_pid.0`) and all recent events involving `crashed_pid`.
    #[must_use]
    pub fn extract_incident(&self, crashed_pid: RawWord) -> IncidentSnapshot {
        Self::extract_incident_from_events(self.snapshot(), crashed_pid)
    }

    /// Extracts a crash-time [`IncidentSnapshot`] across a merged list of events from
    /// multiple per-scheduler rings.
    #[must_use]
    pub fn extract_incident_from_events(
        events: Vec<FlightEvent>,
        crashed_pid: RawWord,
    ) -> IncidentSnapshot {
        let mut recent_senders = Vec::new();
        let mut actor_events = Vec::new();
        for ev in events.into_iter().rev() {
            if ev.kind == FlightKind::Send && ev.peer_or_aux == crashed_pid.0 {
                if !recent_senders.contains(&ev.actor_pid) {
                    recent_senders.push(ev.actor_pid);
                }
                if actor_events.len() < 512 {
                    actor_events.push(ev);
                }
            } else if ev.actor_pid == crashed_pid && actor_events.len() < 512 {
                actor_events.push(ev);
            }
        }
        actor_events.reverse();
        IncidentSnapshot {
            crashed_pid,
            recent_senders,
            actor_events,
        }
    }
}
