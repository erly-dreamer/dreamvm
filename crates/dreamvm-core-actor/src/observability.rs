//! Single-gate observability bitmask (`gate_bits`) and lock-free `32 B` `FlightRing`
//! black-box flight recorder (`06-determinism-observability-and-oracle-preservation.md`).
//!
//! - When `actor.hot.gates == 0` (production default), the hot scheduler/interpreter path
//!   executes a single `u32` mask test (`0` branches taken, `0` atomic RMWs).
//! - When `gate_bits::FLIGHT_RING` is armed, events are written into a power-of-two ring of
//!   `[AtomicU64; 4]` (`32 B`) slots using a monotonic `AtomicU64` sequence (`0` locks,
//!   `0` heap allocations, `100%` `#![forbid(unsafe_code)]`).

use core::sync::atomic::{AtomicU64, Ordering};

use dreamvm_core_word::RawWord;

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

    /// Combined mask tested in a single instruction to check if flight recording is active.
    pub const FLIGHT_ACTIVE_MASK: u32 = FLIGHT_RING | TRACE_PROCS | TRACE_SEND_RECV | TRACE_CALLS;
}

/// Discriminant for `32 B` `FlightEvent` records.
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
}

impl FlightKind {
    #[inline(always)]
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
            _ => Self::Empty,
        }
    }
}

/// Exact **32-byte** (`0.5` cache line) black-box flight-recorder entry.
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

/// Wait-free power-of-two `32 B`-slot black-box event ring (`100%` `#![forbid(unsafe_code)]`).
pub struct FlightRing {
    slots: Box<[AtomicFlightSlot]>,
    mask: usize,
    write_seq: AtomicU64,
}

impl Default for FlightRing {
    fn default() -> Self {
        Self::with_capacity_pow2(256)
    }
}

impl FlightRing {
    pub fn with_capacity_pow2(capacity: usize) -> Self {
        let cap = capacity.next_power_of_two().max(16);
        let slots: Vec<AtomicFlightSlot> = (0..cap)
            .map(|_| AtomicFlightSlot {
                words: [
                    AtomicU64::new(0),
                    AtomicU64::new(0),
                    AtomicU64::new(0),
                    AtomicU64::new(0),
                ],
            })
            .collect();
        Self {
            slots: slots.into_boxed_slice(),
            mask: cap - 1,
            write_seq: AtomicU64::new(1),
        }
    }

    #[inline(always)]
    pub fn capacity(&self) -> usize {
        self.mask + 1
    }

    /// Wait-free O(1) flight event append (`1` `fetch_add` + `4` atomic stores, `0` locks).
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
        let seq = self.write_seq.fetch_add(1, Ordering::Relaxed);
        let packed = (FlightEvent {
            seq,
            actor_pid,
            peer_or_aux,
            reductions,
            sched_id,
            kind,
            home_tag,
        })
        .pack_words();
        let slot = &self.slots[(seq as usize) & self.mask];
        // Mark in-progress (`0`), write payload words, then publish `seq` with `Release`.
        slot.words[0].store(0, Ordering::Relaxed);
        slot.words[1].store(packed[1], Ordering::Relaxed);
        slot.words[2].store(packed[2], Ordering::Relaxed);
        slot.words[3].store(packed[3], Ordering::Relaxed);
        slot.words[0].store(packed[0], Ordering::Release);
        seq
    }

    /// Returns all coherent recorded events ordered monotonically by `seq`.
    pub fn snapshot(&self) -> Vec<FlightEvent> {
        let mut out = Vec::with_capacity(self.slots.len());
        for slot in &*self.slots {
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

    /// Extracts a crash-time `IncidentSnapshot` listing recent unique senders (`Send` events
    /// whose `peer_or_aux == crashed_pid.0`) and all recent events involving `crashed_pid`.
    pub fn extract_incident(&self, crashed_pid: RawWord) -> IncidentSnapshot {
        let events = self.snapshot();
        let mut recent_senders = Vec::new();
        let mut actor_events = Vec::new();
        for ev in events.into_iter().rev() {
            if ev.kind == FlightKind::Send && ev.peer_or_aux == crashed_pid.0 {
                if !recent_senders.contains(&ev.actor_pid) {
                    recent_senders.push(ev.actor_pid);
                }
                actor_events.push(ev);
            } else if ev.actor_pid == crashed_pid {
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
