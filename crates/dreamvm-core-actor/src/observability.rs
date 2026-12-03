//! Single-gate observability bitmask (`gate_bits`), always-on per-scheduler `2 MiB`
//! (`65,536 × 32 B`) `FlightRing` black-box flight recorder, 4-bucket `ActorWaitProfile`,
//! and crash-frozen `IncidentId(u64)` registry (`100%` `#![forbid(unsafe_code)]`).

use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::collections::VecDeque;
use std::sync::{Mutex, OnceLock};

use dreamvm_core_word::RawWord;

/// Default per-scheduler `FlightRing` slot count (`65,536 × 32 B == 2 MiB`).
pub const DEFAULT_SCHED_FLIGHT_RING_SLOTS: usize = 65_536;

/// Per-actor observability and continuation gate flags stored in `ActorHot.gates` (`0x0C`).
pub mod gate_bits {
    /// Actor has parked caller frames on `ColdSuspendedState::caller_frames`.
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
    SliceOverrun = 11,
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
            11 => Self::SliceOverrun,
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
            Self::SliceOverrun => "slice_overrun",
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

/// What the captured flight history can establish about an incident's senders.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub enum RecentSendersStatus {
    /// At least one sender event targeting `crashed_pid` was captured in the ring window.
    Found,
    /// The captured history was complete and contained no sender events for the actor.
    #[default]
    NoneWithinFullHistory,
    /// No sender was found in the captured history, which may have omitted events.
    /// `window_ns` describes the recorded time span, and `earliest_seq` is the first
    /// observed sequence (zero if no event was observed).
    InconclusiveWindowExhausted { window_ns: u64, earliest_seq: u64 },
}

impl RecentSendersStatus {
    #[must_use]
    pub fn verdict_label(&self) -> String {
        match *self {
            Self::Found => "found".to_string(),
            Self::NoneWithinFullHistory => "none (complete FlightRing history)".to_string(),
            Self::InconclusiveWindowExhausted { window_ns, .. } => {
                let secs = (window_ns as f64) / 1_000_000_000.0;
                format!("inconclusive (incomplete FlightRing history, recorded span {secs:.2}s)")
            }
        }
    }

    #[must_use]
    pub const fn is_inconclusive(&self) -> bool {
        matches!(self, Self::InconclusiveWindowExhausted { .. })
    }
}

/// 64-bit armed causal request token (`gate_bits::SEQ_CAUSAL`, `0 B` heap when unarmed).
///
/// Propagates automatically across local/cross-scheduler `send`, `spawn`, polyglot Rust
/// homes, and DREAM-to-DREAM distribution with a 64-bit Lamport `serial` (`serial + 1` per hop),
/// downgrading to 27-bit wire `seq_trace` *only* on external C-BEAM edges.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct CausalToken {
    pub context_id: u64,
    pub serial: u64,
    pub ingress_tag: u32,
    pub flags: u16,
    pub origin_ts_ns: u64,
    pub origin_pid: RawWord,
    pub parent_pid: RawWord,
}

/// Minted context IDs stay below this bound, the positive small-integer range,
/// so `dreamvm:context/1` returns each one as a BEAM integer that
/// `dreamvm:context_info/1` accepts back unchanged.
pub const CONTEXT_ID_LIMIT: u64 = 1 << 60;

/// The first context ID a [`CausalContextRegistry`] mints.
pub const FIRST_CONTEXT_ID: u64 = 0x0F3A_0000_0000_0001;

pub const CAUSAL_FLAG_CRASH_REPORT: u16 = 1 << 0;
pub const CAUSAL_FLAG_SAMPLE_OTEL: u16 = 1 << 1;

impl CausalToken {
    #[must_use]
    pub const fn new_ingress(
        context_id: u64,
        ingress_tag: u32,
        flags: u16,
        origin_pid: RawWord,
        origin_ts_ns: u64,
    ) -> Self {
        Self {
            context_id,
            serial: 0,
            ingress_tag,
            flags,
            origin_ts_ns,
            origin_pid,
            parent_pid: origin_pid,
        }
    }

    /// Produces the child/hop token with `serial + 1` and `parent_pid = sender_pid`.
    #[inline]
    #[must_use]
    pub const fn next_hop(&self, sender_pid: RawWord) -> Self {
        Self {
            context_id: self.context_id,
            serial: self.serial.saturating_add(1),
            ingress_tag: self.ingress_tag,
            flags: self.flags,
            origin_ts_ns: self.origin_ts_ns,
            origin_pid: self.origin_pid,
            parent_pid: sender_pid,
        }
    }

    /// Downgrades this 64-bit [`CausalToken`] to OTP's 27-bit wire `seq_trace` tuple
    /// `(flags, label_27bit, serial_27bit)` strictly at external C-BEAM distribution edges.
    #[inline]
    #[must_use]
    pub const fn to_external_seq_trace_27bit(&self) -> (u8, u32, u32) {
        const MASK_27: u64 = (1 << 27) - 1;
        (
            (self.flags & 0xFF) as u8,
            (self.context_id & MASK_27) as u32,
            (self.serial & MASK_27) as u32,
        )
    }
}

/// One recorded cross-actor hop within a [`CausalContextRecord`].
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct CausalHopSnapshot {
    pub serial: u64,
    pub from_pid: RawWord,
    pub to_pid: RawWord,
    pub ts_ns: u64,
    pub note: String,
}

/// Live or post-mortem summary of an armed `context_id` (`dreamvm:context_info/1`).
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct CausalContextRecord {
    pub context_id: u64,
    pub ingress_tag: u32,
    pub ingress_label: String,
    pub flags: u16,
    pub origin_pid: RawWord,
    pub origin_ts_ns: u64,
    pub max_serial: u64,
    pub hops: Vec<CausalHopSnapshot>,
}

/// Optional MFA ingress rule armed via `dreamvm debug arm-context` / `dreamvm_debug:arm_context`.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct CausalIngressRule {
    pub mod_atom: u32,
    pub fun_atom: u32,
    pub arity: Option<u8>,
    pub ingress_tag: u32,
    pub ingress_label: String,
    pub flags: u16,
    pub expires_at_ns: u64,
}

/// Bounded per-VM registry of active `CausalToken` contexts and ingress auto-arming rules.
pub struct CausalContextRegistry {
    next_context_id: AtomicU64,
    context_id_stride: AtomicU64,
    has_rules: std::sync::atomic::AtomicBool,
    rules: Mutex<Vec<CausalIngressRule>>,
    contexts: Mutex<Vec<CausalContextRecord>>,
}

impl Default for CausalContextRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl CausalContextRegistry {
    /// Maximum number of retained context records (bounds record count, not
    /// caller string byte sizes).
    pub const MAX_RETAINED_CONTEXTS: usize = 256;
    /// Maximum number of retained hops per context (bounds hop count, not
    /// caller note byte sizes).
    pub const MAX_HOPS_PER_CONTEXT: usize = 64;

    #[must_use]
    pub const fn new() -> Self {
        Self {
            next_context_id: AtomicU64::new(FIRST_CONTEXT_ID),
            context_id_stride: AtomicU64::new(1),
            has_rules: std::sync::atomic::AtomicBool::new(false),
            rules: Mutex::new(Vec::new()),
            contexts: Mutex::new(Vec::new()),
        }
    }

    /// Sets the next context ID and per-mint stride for this registry (used by
    /// multi-node simulators so distinct node ordinals never collide even across
    /// arbitrary mint counts).
    pub fn set_next_context_id(&self, next_id: u64) {
        self.set_context_id_stream(next_id, 1);
    }

    /// Configures a deterministic `(start_id, stride)` stream for minted context IDs.
    ///
    /// # Panics
    ///
    /// When `next_id` is `0` or not below [`CONTEXT_ID_LIMIT`].
    pub fn set_context_id_stream(&self, next_id: u64, stride: u64) {
        assert!(
            (1..CONTEXT_ID_LIMIT).contains(&next_id),
            "a context ID is a positive BEAM small integer"
        );
        self.context_id_stride
            .store(stride.max(1), Ordering::Relaxed);
        self.next_context_id.store(next_id, Ordering::Relaxed);
    }

    #[inline(always)]
    #[must_use]
    pub fn has_ingress_rules(&self) -> bool {
        self.has_rules.load(Ordering::Relaxed)
    }

    /// Mints a fresh 64-bit [`CausalToken`] and registers its origin in [`Self`].
    pub fn mint_context(
        &self,
        ingress_label: impl Into<String>,
        ingress_tag: u32,
        flags: u16,
        origin_pid: RawWord,
        origin_ts_ns: u64,
    ) -> CausalToken {
        let stride = self.context_id_stride.load(Ordering::Relaxed);
        // A stream that reaches the limit starts over at the first ID rather
        // than minting `0` or an ID BEAM cannot read back.
        let advance = |cid: u64| match cid.checked_add(stride) {
            Some(next) if next < CONTEXT_ID_LIMIT => next,
            _ => FIRST_CONTEXT_ID,
        };
        let cid = self
            .next_context_id
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |cid| {
                Some(advance(cid))
            })
            .unwrap_or(FIRST_CONTEXT_ID);
        let tok = CausalToken::new_ingress(cid, ingress_tag, flags, origin_pid, origin_ts_ns);
        self.register_token(&tok, ingress_label.into());
        tok
    }

    /// Ensures `tok` is recorded in [`Self`] (for externally supplied or cross-node `context_id`s).
    pub fn register_token(&self, tok: &CausalToken, ingress_label: String) {
        let mut guard = self
            .contexts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(existing) = guard.iter_mut().find(|c| {
            c.context_id == tok.context_id
                && c.origin_pid == tok.origin_pid
                && c.origin_ts_ns == tok.origin_ts_ns
        }) {
            existing.max_serial = existing.max_serial.max(tok.serial);
            if existing.ingress_label.is_empty() && !ingress_label.is_empty() {
                existing.ingress_label = ingress_label;
            }
            return;
        }
        if guard.len() >= Self::MAX_RETAINED_CONTEXTS {
            guard.remove(0);
        }
        guard.push(CausalContextRecord {
            context_id: tok.context_id,
            ingress_tag: tok.ingress_tag,
            ingress_label,
            flags: tok.flags,
            origin_pid: tok.origin_pid,
            origin_ts_ns: tok.origin_ts_ns,
            max_serial: tok.serial,
            hops: Vec::new(),
        });
    }

    pub fn record_hop(
        &self,
        tok: &CausalToken,
        from_pid: RawWord,
        to_pid: RawWord,
        ts_ns: u64,
        note: impl Into<String>,
    ) {
        // Convert caller text before acquiring the lock or mutating retained state.
        let note = note.into();
        let mut guard = self
            .contexts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(rec) = guard.iter_mut().find(|c| {
            c.context_id == tok.context_id
                && c.origin_pid == tok.origin_pid
                && c.origin_ts_ns == tok.origin_ts_ns
        }) {
            rec.max_serial = rec.max_serial.max(tok.serial);
            if rec.hops.len() >= Self::MAX_HOPS_PER_CONTEXT {
                rec.hops.remove(0);
            }
            rec.hops.push(CausalHopSnapshot {
                serial: tok.serial,
                from_pid,
                to_pid,
                ts_ns,
                note,
            });
        } else {
            if guard.len() >= Self::MAX_RETAINED_CONTEXTS {
                guard.remove(0);
            }
            guard.push(CausalContextRecord {
                context_id: tok.context_id,
                ingress_tag: tok.ingress_tag,
                ingress_label: String::new(),
                flags: tok.flags,
                origin_pid: tok.origin_pid,
                origin_ts_ns: tok.origin_ts_ns,
                max_serial: tok.serial,
                hops: vec![CausalHopSnapshot {
                    serial: tok.serial,
                    from_pid,
                    to_pid,
                    ts_ns,
                    note,
                }],
            });
        }
    }

    #[must_use]
    pub fn get(&self, context_id: u64) -> Option<CausalContextRecord> {
        let guard = self
            .contexts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.iter().find(|c| c.context_id == context_id).cloned()
    }

    /// Looks up the context matching `tok`'s full `(context_id, origin_pid, origin_ts_ns)`
    /// identity so colliding numeric IDs from distinct origins never cross-attach hops.
    #[must_use]
    pub fn get_for_token(&self, tok: &CausalToken) -> Option<CausalContextRecord> {
        let guard = self
            .contexts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .iter()
            .find(|c| {
                c.context_id == tok.context_id
                    && c.origin_pid == tok.origin_pid
                    && c.origin_ts_ns == tok.origin_ts_ns
            })
            .cloned()
    }

    #[must_use]
    pub fn recent(&self) -> Vec<CausalContextRecord> {
        self.contexts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub fn arm_ingress_rule(&self, rule: CausalIngressRule) {
        let mut guard = self
            .rules
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.retain(|r| {
            !(r.mod_atom == rule.mod_atom && r.fun_atom == rule.fun_atom && r.arity == rule.arity)
        });
        if guard.len() >= 64 {
            guard.remove(0);
        }
        guard.push(rule);
        self.has_rules.store(true, Ordering::Release);
    }

    pub fn clear_ingress_rules(&self) {
        let mut guard = self
            .rules
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.clear();
        self.has_rules.store(false, Ordering::Release);
    }

    #[must_use]
    pub fn match_and_mint(
        &self,
        mod_atom: u32,
        fun_atom: u32,
        arity: u8,
        caller_pid: RawWord,
        now_ns: u64,
    ) -> Option<CausalToken> {
        if !self.has_ingress_rules() {
            return None;
        }
        let matched = {
            let mut guard = self
                .rules
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.retain(|r| r.expires_at_ns == 0 || now_ns <= r.expires_at_ns);
            if guard.is_empty() {
                self.has_rules.store(false, Ordering::Release);
                return None;
            }
            guard
                .iter()
                .find(|r| {
                    r.mod_atom == mod_atom
                        && r.fun_atom == fun_atom
                        && r.arity.is_none_or(|a| a == arity)
                })
                .map(|r| (r.ingress_label.clone(), r.ingress_tag, r.flags))
        }?;
        Some(self.mint_context(matched.0, matched.1, matched.2, caller_pid, now_ns))
    }
}

/// Bounded ring capacity for [`StateLineageRing`] (`gate_bits::STATE_LINEAGE`, `0 B` when unarmed).
pub const STATE_LINEAGE_CAP: usize = 16;

/// One state-mutating transition recorded when `post_state_digest != pre_state_digest`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct StateLineageEntry {
    pub sender_pid: RawWord,
    pub msg_summary_hash: u64,
    pub pre_state_digest: u64,
    pub post_state_digest: u64,
    pub ts_ns: u64,
}

/// 16-slot ring inside `ColdSuspendedState` tracking which inbound messages mutated actor state.
#[derive(Clone, Debug)]
pub struct StateLineageRing {
    entries: [Option<StateLineageEntry>; STATE_LINEAGE_CAP],
    cursor: usize,
    total_transitions: u64,
    pub last_state_digest: Option<u64>,
    pub pending_sender_pid: RawWord,
    pub pending_msg_hash: u64,
}

impl Default for StateLineageRing {
    fn default() -> Self {
        Self::new()
    }
}

impl StateLineageRing {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            entries: [None; STATE_LINEAGE_CAP],
            cursor: 0,
            total_transitions: 0,
            last_state_digest: None,
            pending_sender_pid: RawWord::NIL,
            pending_msg_hash: 0,
        }
    }

    /// Records the sender & structural summary hash of the message currently being handled.
    #[inline]
    pub fn note_inbound_message(&mut self, sender_pid: RawWord, msg_summary_hash: u64) {
        self.pending_sender_pid = sender_pid;
        self.pending_msg_hash = msg_summary_hash;
    }

    /// Seeds the initial baseline state digest before any message turn runs.
    #[inline]
    pub fn seed_baseline_if_unset(&mut self, digest: u64) {
        if self.last_state_digest.is_none() {
            self.last_state_digest = Some(digest);
        }
    }

    /// Compares `post_state_digest` against `pre_state_digest` (`last_state_digest`), appending
    /// a [`StateLineageEntry`] iff the state digest changed (`post != pre`).
    #[inline]
    pub fn record_if_changed(
        &mut self,
        pre_override: Option<u64>,
        post_state_digest: u64,
        ts_ns: u64,
    ) -> bool {
        let Some(pre) = pre_override.or(self.last_state_digest) else {
            self.last_state_digest = Some(post_state_digest);
            return false;
        };
        self.last_state_digest = Some(post_state_digest);
        if pre == post_state_digest {
            return false;
        }
        self.entries[self.cursor] = Some(StateLineageEntry {
            sender_pid: self.pending_sender_pid,
            msg_summary_hash: self.pending_msg_hash,
            pre_state_digest: pre,
            post_state_digest,
            ts_ns,
        });
        self.cursor = (self.cursor + 1) % STATE_LINEAGE_CAP;
        self.total_transitions = self.total_transitions.saturating_add(1);
        true
    }

    #[inline]
    #[must_use]
    pub const fn total_transitions(&self) -> u64 {
        self.total_transitions
    }

    /// Returns recorded transitions ordered oldest-to-newest (`<= 16` items).
    #[must_use]
    pub fn ordered_entries(&self) -> Vec<StateLineageEntry> {
        let mut out = Vec::with_capacity(STATE_LINEAGE_CAP);
        for offset in 0..STATE_LINEAGE_CAP {
            let idx = (self.cursor + offset) % STATE_LINEAGE_CAP;
            if let Some(entry) = self.entries[idx] {
                out.push(entry);
            }
        }
        out
    }
}

/// Crash-time diagnostic bundle extracted from `FlightRing` without stopping healthy actors.
#[derive(Clone, Debug)]
pub struct IncidentSnapshot {
    pub crashed_pid: RawWord,
    pub recent_senders: Vec<RawWord>,
    pub recent_senders_status: RecentSendersStatus,
    pub actor_events: Vec<FlightEvent>,
}

/// Monotonic per-VM incident correlation identifier stamped on abnormal exits and crashdumps.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct IncidentId(pub u64);

/// Human-readable snapshot of one [`ShadowFrame`] attached to an [`IncidentRecord`].
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ShadowFrameSnapshot {
    pub mfa: String,
    pub file: Option<String>,
    pub line: u32,
    pub repeats: u32,
}

/// Attributed operator or agent triage note stamped onto an [`IncidentRecord`].
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct IncidentAnnotation {
    pub principal: String,
    pub summary: String,
    pub proposed_next_steps: Vec<String>,
    pub timestamp_ns: u64,
}

/// Additional causal, lineage, and mailbox provenance attached to an [`IncidentRecord`].
#[derive(Clone, Debug, Default)]
pub struct IncidentProvenanceExtras {
    pub causal_token: Option<CausalToken>,
    pub causal_ingress: Option<String>,
    pub causal_hops: Vec<CausalHopSnapshot>,
    pub state_lineage: Vec<StateLineageEntry>,
    pub mailbox_heads: Vec<String>,
}

/// Frozen post-mortem incident record retrievable via `dreamvm:incident_info/1`.
#[derive(Clone, Debug)]
pub struct IncidentRecord {
    pub id: IncidentId,
    pub timestamp_ns: u64,
    pub crashed_pid: RawWord,
    pub sched_id: u16,
    pub exit_reason: String,
    pub fingerprint: u64,
    pub occurrence: u32,
    pub recent_senders: Vec<RawWord>,
    pub recent_senders_status: RecentSendersStatus,
    pub actor_events: Vec<FlightEvent>,
    pub wait_profile: ActorWaitProfile,
    pub native_backtrace: Option<String>,
    pub inspected_state: Option<String>,
    pub stitched_stack: Vec<String>,
    pub shadow_frames: Vec<ShadowFrameSnapshot>,
    pub shadow_dropped: u64,
    pub causal_token: Option<CausalToken>,
    pub causal_ingress: Option<String>,
    pub causal_hops: Vec<CausalHopSnapshot>,
    pub state_lineage: Vec<StateLineageEntry>,
    pub mailbox_heads: Vec<String>,
    pub annotations: Vec<IncidentAnnotation>,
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

    #[allow(clippy::too_many_arguments)]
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
        self.record_incident_ext(
            timestamp_ns,
            crashed_pid,
            sched_id,
            exit_reason,
            0,
            snapshot,
            wait_profile,
            native_backtrace,
            inspected_state,
            Vec::new(),
            Vec::new(),
            0,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record_incident_ext(
        &self,
        timestamp_ns: u64,
        crashed_pid: RawWord,
        sched_id: u16,
        exit_reason: String,
        fingerprint: u64,
        snapshot: IncidentSnapshot,
        wait_profile: ActorWaitProfile,
        native_backtrace: Option<String>,
        inspected_state: Option<String>,
        stitched_stack: Vec<String>,
        shadow_frames: Vec<ShadowFrameSnapshot>,
        shadow_dropped: u64,
    ) -> IncidentId {
        self.record_incident_full(
            timestamp_ns,
            crashed_pid,
            sched_id,
            exit_reason,
            fingerprint,
            snapshot,
            wait_profile,
            native_backtrace,
            inspected_state,
            stitched_stack,
            shadow_frames,
            shadow_dropped,
            IncidentProvenanceExtras::default(),
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record_incident_full(
        &self,
        timestamp_ns: u64,
        crashed_pid: RawWord,
        sched_id: u16,
        exit_reason: String,
        fingerprint: u64,
        snapshot: IncidentSnapshot,
        wait_profile: ActorWaitProfile,
        native_backtrace: Option<String>,
        inspected_state: Option<String>,
        stitched_stack: Vec<String>,
        shadow_frames: Vec<ShadowFrameSnapshot>,
        shadow_dropped: u64,
        extras: IncidentProvenanceExtras,
    ) -> IncidentId {
        let id = IncidentId(self.next_id.fetch_add(1, Ordering::Relaxed));
        let mut guard = self
            .records
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let prev_occ = if fingerprint != 0 {
            guard
                .iter()
                .rev()
                .find(|r| r.fingerprint == fingerprint)
                .map_or(0, |r| r.occurrence)
        } else {
            0
        };
        if guard.len() >= Self::MAX_RETAINED_INCIDENTS {
            guard.remove(0);
        }
        guard.push(IncidentRecord {
            id,
            timestamp_ns,
            crashed_pid,
            sched_id,
            exit_reason,
            fingerprint,
            occurrence: prev_occ.saturating_add(1),
            recent_senders: snapshot.recent_senders,
            recent_senders_status: snapshot.recent_senders_status,
            actor_events: snapshot.actor_events,
            wait_profile,
            native_backtrace,
            inspected_state,
            stitched_stack,
            shadow_frames,
            shadow_dropped,
            causal_token: extras.causal_token,
            causal_ingress: extras.causal_ingress,
            causal_hops: extras.causal_hops,
            state_lineage: extras.state_lineage,
            mailbox_heads: extras.mailbox_heads,
            annotations: Vec::new(),
        });
        id
    }

    /// Appends an attributed triage note to `id`, returning `true` if `id` exists.
    pub fn annotate(&self, id: IncidentId, note: IncidentAnnotation) -> bool {
        let mut guard = self
            .records
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(rec) = guard.iter_mut().find(|r| r.id == id) else {
            return false;
        };
        if rec.annotations.len() >= 16 {
            rec.annotations.remove(0);
        }
        rec.annotations.push(note);
        true
    }

    #[must_use]
    pub fn get(&self, id: IncidentId) -> Option<IncidentRecord> {
        let guard = self
            .records
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.iter().find(|r| r.id == id).cloned()
    }

    /// The most recently recorded incident.
    #[must_use]
    pub fn latest(&self) -> Option<IncidentRecord> {
        let guard = self
            .records
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.last().cloned()
    }

    #[must_use]
    pub fn recent(&self) -> Vec<IncidentRecord> {
        self.records
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

/// Number of `32 B` slots materialized per lazy `FlightRing` chunk (`256 × 32 B == 8 KiB`).
///
/// Materializing chunks on demand avoids faulting the entire `2 MiB` (`65,536` slots)
/// ring during short VM boots while preserving wait-free `O(1)` indexing and full
/// `65,536`-slot retention once active.
const FLIGHT_CHUNK_SLOTS: usize = 256;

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

/// Power-of-two `32 B`-slot black-box event ring (`100%` `#![forbid(unsafe_code)]`).
///
/// Per-scheduler rings (`DEFAULT_SCHED_FLIGHT_RING_SLOTS = 65,536` -> `2 MiB`) use
/// wait-free single-writer [`Self::record_local`] with a scheduler-owned `u64` cursor
/// (`0` atomic RMWs, `0` locks, `0` heap allocations once chunks are warm) and lazy
/// `8 KiB`-chunk materialization so offline schedulers consume `0 B` and short boots
/// fault only the chunks they actually write. Multi-writer [`Self::record`] /
/// [`Self::record_with_reason`] serialize slot publication via `shared_write_lock` so
/// wrapped writers never tear payload words.
pub struct FlightRing {
    chunks: Box<[OnceLock<Box<[AtomicFlightSlot]>>]>,
    chunk_shift: u32,
    chunk_mask: usize,
    chunk_len: usize,
    mask: usize,
    write_seq: AtomicU64,
    first_ts_ns: AtomicU64,
    last_ts_ns: AtomicU64,
    /// Serializes multi-writer [`Self::record_with_reason`] slot publication so
    /// wrapped writers never interleave payload stores into the same reusable
    /// slot. Single-writer [`Self::record_local`] and [`Self::snapshot`] never
    /// acquire this lock.
    shared_write_lock: Mutex<()>,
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
        let chunk_len = cap.min(FLIGHT_CHUNK_SLOTS);
        let chunk_count = cap / chunk_len;
        let mut chunks = Vec::with_capacity(chunk_count);
        chunks.resize_with(chunk_count, OnceLock::new);
        Self {
            chunks: chunks.into_boxed_slice(),
            chunk_shift: chunk_len.trailing_zeros(),
            chunk_mask: chunk_len - 1,
            chunk_len,
            mask: cap - 1,
            write_seq: AtomicU64::new(1),
            first_ts_ns: AtomicU64::new(0),
            last_ts_ns: AtomicU64::new(0),
            shared_write_lock: Mutex::new(()),
        }
    }

    #[inline(always)]
    #[must_use]
    pub const fn capacity(&self) -> usize {
        self.mask + 1
    }

    #[inline(always)]
    fn slot_at(&self, index: usize) -> &AtomicFlightSlot {
        let masked = index & self.mask;
        let chunk_idx = masked >> self.chunk_shift;
        let chunk = self.chunks[chunk_idx].get_or_init(|| alloc_flight_slots(self.chunk_len));
        &chunk[masked & self.chunk_mask]
    }

    #[cfg(test)]
    fn materialized_chunk_count(&self) -> usize {
        self.chunks.iter().filter(|c| c.get().is_some()).count()
    }

    /// Single-writer scheduler-local append (`0` `LOCK XADD` atomic RMWs, `0` locks, `0` allocs once warm).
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
        let slot = self.slot_at(seq as usize);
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
        slot.words[0].store(0, Ordering::Relaxed);
        core::sync::atomic::fence(Ordering::Release);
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

    /// Multi-writer O(1) flight event append serialized by the ring's shared
    /// write lock (single-writer callers should use [`Self::record_local`]).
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

    /// Multi-writer O(1) flight event append with exclusive slot publication
    /// ownership and explicit [`DescheduleReason`].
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
        let _guard = self
            .shared_write_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let seq = self.write_seq.fetch_add(1, Ordering::Relaxed);
        let slot = self.slot_at(seq as usize);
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
        slot.words[0].store(0, Ordering::Relaxed);
        core::sync::atomic::fence(Ordering::Release);
        slot.words[1].store(packed[1], Ordering::Relaxed);
        slot.words[2].store(packed[2], Ordering::Relaxed);
        slot.words[3].store(packed[3], Ordering::Relaxed);
        slot.words[0].store(packed[0], Ordering::Release);
        seq
    }

    /// Returns `(sequence_count, first_ts_ns, last_ts_ns)` for snapshot metadata.
    /// The count includes reserved shared-writer sequences and sequences outside
    /// retention. The timestamps describe local appends over the ring's lifetime.
    /// The first is zero if sequence one had no timestamp, and the last is the
    /// most recent nonzero timestamp. Shared appends supply neither timestamp.
    #[must_use]
    pub fn coverage_bounds(&self) -> (u64, u64, u64) {
        let written = self.write_seq.load(Ordering::Relaxed).saturating_sub(1);
        (
            written,
            self.first_ts_ns.load(Ordering::Relaxed),
            self.last_ts_ns.load(Ordering::Relaxed),
        )
    }

    /// Returns observed, coherently published events ordered by `seq`.
    /// A slot can be missed if a writer is publishing or replacing it.
    #[must_use]
    pub fn snapshot(&self) -> Vec<FlightEvent> {
        let mut out = Vec::new();
        for chunk_cell in &*self.chunks {
            let Some(slots) = chunk_cell.get() else {
                continue;
            };
            for slot in &**slots {
                let s1 = slot.words[0].load(Ordering::Acquire);
                if s1 == 0 {
                    continue;
                }
                let w1 = slot.words[1].load(Ordering::Relaxed);
                let w2 = slot.words[2].load(Ordering::Relaxed);
                let w3 = slot.words[3].load(Ordering::Relaxed);
                core::sync::atomic::fence(Ordering::Acquire);
                let s2 = slot.words[0].load(Ordering::Relaxed);
                if s1 == s2 {
                    let ev = FlightEvent::unpack_words([s1, w1, w2, w3]);
                    if ev.kind != FlightKind::Empty {
                        out.push(ev);
                    }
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
    /// whose `peer_or_aux == crashed_pid.0`) and all recent events involving `crashed_pid`,
    /// reporting `InconclusiveWindowExhausted` when no sender was found and the
    /// snapshot fails to cover every sequence through the sampled count.
    #[must_use]
    pub fn extract_incident(&self, crashed_pid: RawWord) -> IncidentSnapshot {
        let (written, first_ts, last_ts) = self.coverage_bounds();
        let window_ns = last_ts.saturating_sub(first_ts);
        let snap = self.snapshot();
        let incomplete = snap.len() as u64 != written
            || snap.iter().zip(1..).any(|(event, seq)| event.seq != seq);
        let earliest_seq = snap.first().map_or(0, |e| e.seq);
        Self::extract_incident_with_window(snap, crashed_pid, incomplete, window_ns, earliest_seq)
    }

    /// Extracts a crash-time [`IncidentSnapshot`] from a captured event window.
    /// The caller sets `history_incomplete` if capture can omit events, including
    /// events outside retention or slots missed during publication.
    #[must_use]
    pub fn extract_incident_with_window(
        events: Vec<FlightEvent>,
        crashed_pid: RawWord,
        history_incomplete: bool,
        window_ns: u64,
        earliest_seq: u64,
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
        let recent_senders_status = if !recent_senders.is_empty() {
            RecentSendersStatus::Found
        } else if history_incomplete {
            RecentSendersStatus::InconclusiveWindowExhausted {
                window_ns,
                earliest_seq,
            }
        } else {
            RecentSendersStatus::NoneWithinFullHistory
        };
        IncidentSnapshot {
            crashed_pid,
            recent_senders,
            recent_senders_status,
            actor_events,
        }
    }
}

// ============================================================================
// `ShadowRing` (`D1`), `BoundaryMarker` (`D6`), `RecentlyCrashedSet`, & Scoped Freezes (`D3`)
// ============================================================================

/// Default frozen entry-frame capacity in [`ShadowRing`] ("how did we enter?").
pub const SHADOW_HEAD_CAP: usize = 16;
/// Default rolling tail-frame capacity in [`ShadowRing`] ("what just happened?").
pub const SHADOW_TAIL_CAP: usize = 48;

/// One elided tail-call frame recorded when `gate_bits::SHADOW_STACK` is armed.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
#[repr(C)]
pub struct ShadowFrame {
    pub module_atom: u32,
    pub fun_atom: u32,
    pub arity: u16,
    /// Low bits of the code module ID exposed to diagnostic readers.
    pub mod_id_low16: u16,
    pub insn_pc: u32,
    pub repeat: u32,
    mod_id_high16: u16,
}

const _: () = assert!(core::mem::size_of::<ShadowFrame>() == 24);

impl ShadowFrame {
    /// Code module ID of the generation the frame was recorded in.
    #[inline]
    #[must_use]
    pub const fn mod_id(self) -> u32 {
        ((self.mod_id_high16 as u32) << 16) | self.mod_id_low16 as u32
    }

    #[inline(always)]
    #[must_use]
    const fn same_function_version(self, other: Self) -> bool {
        self.module_atom == other.module_atom
            && self.fun_atom == other.fun_atom
            && self.arity == other.arity
            && self.mod_id_low16 == other.mod_id_low16
            && self.mod_id_high16 == other.mod_id_high16
    }
}

/// Bounded tail-call log, allocated only when shadow-stack recording is armed.
#[derive(Clone, Debug)]
pub struct ShadowRing {
    pub head: Vec<ShadowFrame>,
    head_cap: usize,
    pub tail: VecDeque<ShadowFrame>,
    tail_cap: usize,
    pub dropped: u64,
    /// When `true` (explicit `dreamvm_debug:shadow_stack/2`), elided shadow frames are
    /// stitched directly into BEAM `try ... catch` stacktraces; when `false` (automatic
    /// post-crash background recording), frames are captured for `IncidentRecord`,
    /// `dreamvm:snapshot/1`, and `dreamvm_debug:shadow_stack/1` without altering pure-BEAM
    /// exception stacktrace terms.
    pub include_in_beam_stacktrace: bool,
}

impl Default for ShadowRing {
    fn default() -> Self {
        Self::new()
    }
}

impl ShadowRing {
    #[must_use]
    pub fn new() -> Self {
        Self::with_capacities_and_beam_trace(SHADOW_HEAD_CAP, SHADOW_TAIL_CAP, false)
    }

    #[must_use]
    pub fn with_capacities(head_cap: usize, tail_cap: usize) -> Self {
        Self::with_capacities_and_beam_trace(head_cap, tail_cap, true)
    }

    #[must_use]
    pub fn with_capacities_and_beam_trace(
        head_cap: usize,
        tail_cap: usize,
        include_in_beam_stacktrace: bool,
    ) -> Self {
        let hc = head_cap.clamp(1, 256);
        let tc = tail_cap.clamp(2, 512);
        Self {
            head: Vec::with_capacity(hc),
            head_cap: hc,
            tail: VecDeque::with_capacity(tc),
            tail_cap: tc,
            dropped: 0,
            include_in_beam_stacktrace,
        }
    }

    /// Records a tail-eliminated caller frame, collapsing self-recursion (`A -> A`) and
    /// two-step mutual recursion (`A -> B -> A -> B`) in `O(1)` constant space.
    #[inline]
    pub fn record_tail_call(
        &mut self,
        module_atom: u32,
        fun_atom: u32,
        arity: u16,
        mod_id: u32,
        insn_pc: u32,
    ) {
        let frame = ShadowFrame {
            module_atom,
            fun_atom,
            arity,
            mod_id_low16: mod_id as u16,
            mod_id_high16: (mod_id >> 16) as u16,
            insn_pc,
            repeat: 1,
        };
        // 1. Self-recursion (`A -> A`): increment `repeat` on the most recent frame.
        if let Some(last) = self.last_mut_frame()
            && last.same_function_version(frame)
        {
            last.repeat = last.repeat.saturating_add(1);
            last.insn_pc = insn_pc;
            return;
        }

        // 2. Mutual-recursion pair (`[..., A, B, A]` + incoming `B` -> `[..., A(r+1), B(r+1)]`).
        if self.try_collapse_mutual_pair(frame) {
            return;
        }

        if self.head.len() < self.head_cap {
            self.head.push(frame);
        } else {
            if self.tail.len() == self.tail_cap {
                self.tail.pop_front();
                self.dropped = self.dropped.saturating_add(1);
            }
            self.tail.push_back(frame);
        }
    }

    fn chronological_index(&self, rev_offset: usize) -> Option<usize> {
        (self.head.len() + self.tail.len()).checked_sub(1 + rev_offset)
    }

    fn get_chronological_mut(&mut self, rev_offset: usize) -> Option<&mut ShadowFrame> {
        let index = self.chronological_index(rev_offset)?;
        if let Some(tail_index) = index.checked_sub(self.head.len()) {
            self.tail.get_mut(tail_index)
        } else {
            self.head.get_mut(index)
        }
    }

    fn get_chronological(&self, rev_offset: usize) -> Option<ShadowFrame> {
        let index = self.chronological_index(rev_offset)?;
        if let Some(tail_index) = index.checked_sub(self.head.len()) {
            self.tail.get(tail_index).copied()
        } else {
            self.head.get(index).copied()
        }
    }

    fn last_mut_frame(&mut self) -> Option<&mut ShadowFrame> {
        self.get_chronological_mut(0)
    }

    fn try_collapse_mutual_pair(&mut self, incoming: ShadowFrame) -> bool {
        if self.dropped != 0 && self.tail.len() < 3 {
            return false;
        }
        // Pattern at end of chronological log: `[..., f2=A, f1=B, f0=A(repeat==1)]` + incoming `B`.
        let (Some(f0), Some(f1), Some(f2)) = (
            self.get_chronological(0),
            self.get_chronological(1),
            self.get_chronological(2),
        ) else {
            return false;
        };
        if f0.repeat == 1 && f0.same_function_version(f2) && f1.same_function_version(incoming) {
            if self.tail.pop_back().is_none() {
                self.head.pop();
            }
            // Now chronological end is `[..., f2=A, f1=B]`: increment both!
            if let Some(b_slot) = self.get_chronological_mut(0) {
                b_slot.repeat = b_slot.repeat.saturating_add(1);
                b_slot.insn_pc = incoming.insn_pc;
            }
            if let Some(a_slot) = self.get_chronological_mut(1) {
                a_slot.repeat = a_slot.repeat.saturating_add(1);
                a_slot.insn_pc = f0.insn_pc;
            }
            return true;
        }
        false
    }

    /// Returns `(head_oldest_first, dropped_middle_count, tail_oldest_first)`.
    #[must_use]
    pub fn ordered_frames(&self) -> (Vec<ShadowFrame>, u64, Vec<ShadowFrame>) {
        (
            self.head.clone(),
            self.dropped,
            self.tail.iter().copied().collect(),
        )
    }
}

/// Cross-language transition kind projected from `ColdSuspendedState::caller_frames`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum BoundaryKind {
    Nif = 1,
    Import = 2,
    Eval = 3,
    Service = 4,
    Callback = 5,
    Bif = 6,
}

impl BoundaryKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Nif => "nif",
            Self::Import => "import",
            Self::Eval => "eval",
            Self::Service => "service",
            Self::Callback => "callback",
            Self::Bif => "bif",
        }
    }
}

/// Compact `16 B` cross-language transition frame (`{dreamvm_boundary, Kind, Mfa}`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(C)]
pub struct BoundaryMarker {
    pub mod_atom: u32,
    pub fun_atom: u32,
    pub arity: u8,
    pub kind: BoundaryKind,
    pub home_tag: u8,
    pub suppress_in_beam_trace: bool,
    pub _pad: [u8; 4],
}

const _: () = assert!(core::mem::size_of::<BoundaryMarker>() == 16);

/// Key identifying a supervised/named worker across crashes (`RecentlyCrashedSet`).
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum RecentCrashKey {
    RegisteredName(u32),
    InitialMfa(u32, u32, u8),
}

#[derive(Clone, Copy, Debug)]
struct RecentCrashEntry {
    key: RecentCrashKey,
    crashes: u32,
    last_crash_ns: u64,
}

/// Bounded 64-entry set of recently crashed worker identities (`10 minute` default window).
pub(crate) struct RecentlyCrashedSet {
    entries: Mutex<Vec<RecentCrashEntry>>,
}

impl RecentlyCrashedSet {
    const MAX_ENTRIES: usize = 64;
    pub(crate) const DEFAULT_WINDOW_NS: u64 = 600_000_000_000; // 10 minutes

    #[must_use]
    pub(crate) const fn new() -> Self {
        Self {
            entries: Mutex::new(Vec::new()),
        }
    }

    pub(crate) fn record_crash(
        &self,
        key: RecentCrashKey,
        now_ns: u64,
        present: &AtomicBool,
    ) -> u32 {
        let mut guard = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.retain(|e| now_ns.saturating_sub(e.last_crash_ns) <= Self::DEFAULT_WINDOW_NS);
        let count = if let Some(existing) = guard.iter_mut().find(|e| e.key == key) {
            existing.crashes = existing.crashes.saturating_add(1);
            existing.last_crash_ns = now_ns;
            existing.crashes
        } else {
            if guard.len() >= Self::MAX_ENTRIES {
                guard.remove(0);
            }
            guard.push(RecentCrashEntry {
                key,
                crashes: 1,
                last_crash_ns: now_ns,
            });
            1
        };
        present.store(true, Ordering::Relaxed);
        count
    }

    #[must_use]
    pub(crate) fn matches(&self, key: RecentCrashKey, now_ns: u64, present: &AtomicBool) -> bool {
        let mut guard = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.retain(|e| now_ns.saturating_sub(e.last_crash_ns) <= Self::DEFAULT_WINDOW_NS);
        if guard.is_empty() {
            present.store(false, Ordering::Relaxed);
        }
        guard.iter().any(|e| e.key == key)
    }
}

/// Default mandatory auto-thaw timeout (`120s`) for `process` and `tree` debug freezes.
pub const DEFAULT_FREEZE_LEASE_MS: u64 = 120_000;

/// Debugger pause blast-radius scope (`unified-debugger.md` §3).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FreezeScope {
    /// Suspend only the hitting/target process (safe production default).
    Process,
    /// Suspend the transitive supervision/link subtree rooted at target.
    Tree,
    /// Pause non-system schedulers (gated strictly to `+D` dev mode).
    Node,
}

impl FreezeScope {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Process => "process",
            Self::Tree => "tree",
            Self::Node => "node",
        }
    }
}

/// Active debugger freeze lease with mandatory auto-thaw deadline.
#[derive(Clone, Debug)]
pub struct FreezeLease {
    pub lease_id: u64,
    pub scope: FreezeScope,
    pub holder_pid: RawWord,
    pub frozen_pids: Vec<RawWord>,
    pub armed_at_ms: u64,
    pub expires_at_ms: u64,
}

/// Runtime guardrail notification for debugger operations.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct DebugGuardrailEvent {
    pub kind: &'static str,
    pub detail: String,
    pub remediation_verb: &'static str,
    pub timestamp_ms: u64,
}

/// VM-wide table of active scoped debugger freezes and auto-thaw guardrail events.
pub struct DebugFreezeTable {
    next_lease_id: AtomicU64,
    active_count: AtomicU64,
    leases: Mutex<Vec<FreezeLease>>,
    guardrails: Mutex<Vec<DebugGuardrailEvent>>,
}

impl Default for DebugFreezeTable {
    fn default() -> Self {
        Self::new()
    }
}

impl DebugFreezeTable {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            next_lease_id: AtomicU64::new(1),
            active_count: AtomicU64::new(0),
            leases: Mutex::new(Vec::new()),
            guardrails: Mutex::new(Vec::new()),
        }
    }

    #[inline(always)]
    #[must_use]
    pub fn has_active_leases(&self) -> bool {
        self.active_count.load(Ordering::Relaxed) != 0
    }

    pub fn register_lease(
        &self,
        scope: FreezeScope,
        holder_pid: RawWord,
        frozen_pids: Vec<RawWord>,
        now_ms: u64,
        lease_ms: u64,
    ) -> u64 {
        let id = self.next_lease_id.fetch_add(1, Ordering::Relaxed);
        let bounded_ms = if lease_ms == 0 {
            DEFAULT_FREEZE_LEASE_MS
        } else {
            lease_ms.min(600_000)
        };
        let mut guard = self
            .leases
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.push(FreezeLease {
            lease_id: id,
            scope,
            holder_pid,
            frozen_pids,
            armed_at_ms: now_ms,
            expires_at_ms: now_ms.saturating_add(bounded_ms),
        });
        self.active_count
            .store(guard.len() as u64, Ordering::Relaxed);
        id
    }

    pub fn thaw_lease(&self, lease_id: u64) -> Option<FreezeLease> {
        let mut guard = self
            .leases
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let pos = guard.iter().position(|l| l.lease_id == lease_id)?;
        let lease = guard.remove(pos);
        self.active_count
            .store(guard.len() as u64, Ordering::Relaxed);
        Some(lease)
    }

    /// Removes expired leases and reports their release. The caller routes the
    /// thaw signals. Each actor releases this hold when it processes its signal
    /// and resumes when all suspension holds have cleared.
    pub fn take_expired(&self, now_ms: u64) -> Vec<FreezeLease> {
        if !self.has_active_leases() {
            return Vec::new();
        }
        let mut guard = self
            .leases
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let expired: Vec<_> = guard
            .extract_if(.., |lease| now_ms >= lease.expires_at_ms)
            .collect();
        self.active_count
            .store(guard.len() as u64, Ordering::Relaxed);
        drop(guard);
        if !expired.is_empty() {
            let mut evs = self
                .guardrails
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for l in &expired {
                if evs.len() >= 64 {
                    evs.remove(0);
                }
                evs.push(DebugGuardrailEvent {
                    kind: "freeze_auto_thaw",
                    detail: format!(
                        "expired {} freeze lease #{} for {} actor(s) after {}ms",
                        l.scope.as_str(),
                        l.lease_id,
                        l.frozen_pids.len(),
                        l.expires_at_ms.saturating_sub(l.armed_at_ms),
                    ),
                    remediation_verb: "dreamvm debug thaw <lease_id>",
                    timestamp_ms: now_ms,
                });
            }
        }
        expired
    }

    pub fn record_guardrail(&self, event: DebugGuardrailEvent) {
        let mut evs = self
            .guardrails
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if evs.len() >= 64 {
            evs.remove(0);
        }
        evs.push(event);
    }

    #[must_use]
    pub fn active_leases(&self) -> Vec<FreezeLease> {
        self.leases
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    #[must_use]
    pub fn guardrail_events(&self) -> Vec<DebugGuardrailEvent> {
        self.guardrails
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flight_ring_incomplete_snapshot_cannot_prove_no_recent_senders() {
        let ring = FlightRing::with_capacity_pow2(16);
        let victim = RawWord::local_pid(0, 0, 1);
        let sender = RawWord::local_pid(0, 0, 2);
        ring.record(0, sender, 0, FlightKind::Send, 0, victim.0);
        ring.record(0, sender, 0, FlightKind::SchedOut, 0, 0);
        // Model a reserved slot whose publication the snapshot misses.
        ring.slot_at(1).words[0].store(0, Ordering::Relaxed);
        let snapshot = ring.extract_incident(victim);
        assert!(snapshot.recent_senders.is_empty());
        assert!(snapshot.recent_senders_status.is_inconclusive());
    }

    #[test]
    fn flight_ring_materializes_chunks_lazily_on_write() {
        let ring = FlightRing::with_capacity_pow2(DEFAULT_SCHED_FLIGHT_RING_SLOTS);
        assert_eq!(ring.capacity(), DEFAULT_SCHED_FLIGHT_RING_SLOTS);
        assert_eq!(ring.materialized_chunk_count(), 0);
        assert!(ring.snapshot().is_empty());
        assert_eq!(ring.materialized_chunk_count(), 0);

        let pid = RawWord::local_pid(0, 0, 1);
        let mut local_seq = 1u64;
        for _ in 0..10 {
            ring.record_local(
                &mut local_seq,
                0,
                pid,
                0,
                DescheduleReason::None,
                FlightKind::SchedOut,
                1,
                0,
                100,
            );
        }
        assert_eq!(
            ring.materialized_chunk_count(),
            1,
            "10 events must materialize only one 8 KiB chunk, not all 2 MiB"
        );
        assert_eq!(ring.snapshot().len(), 10);
    }

    #[test]
    fn shadow_ring_collapses_a_wrapped_pair_without_restoring_dropped_frames() {
        let mut ring = ShadowRing::with_capacities(1, 3);
        for fun in [0, 9, 1, 2, 1, 2] {
            ring.record_tail_call(1, fun, 0, 3, fun);
        }
        let (head, dropped, tail) = ring.ordered_frames();
        assert_eq!(head[0].fun_atom, 0);
        assert_eq!(dropped, 1);
        assert_eq!(
            tail.iter()
                .map(|f| (f.fun_atom, f.repeat))
                .collect::<Vec<_>>(),
            [(1, 2), (2, 2)]
        );

        ring.record_tail_call(1, 4, 0, 3, 0);
        let (_, dropped, tail) = ring.ordered_frames();
        assert_eq!(dropped, 1);
        assert_eq!(
            tail.iter().map(|f| f.fun_atom).collect::<Vec<_>>(),
            [1, 2, 4]
        );
    }

    #[test]
    fn shadow_ring_does_not_merge_frames_from_distinct_module_generations() {
        let mut ring = ShadowRing::with_capacities(1, 6);
        for (fun, generation, pc) in [
            (0, 2, 10),
            (0, 3, 20),
            (1, 2, 30),
            (0, 3, 40),
            (1, 3, 50),
            (1, 0x1_0003, 60),
        ] {
            ring.record_tail_call(1, fun, 0, generation, pc);
        }
        let (head, _, tail) = ring.ordered_frames();
        let sites = head
            .iter()
            .chain(&tail)
            .map(|f| (f.mod_id_low16, f.insn_pc, f.repeat));
        assert_eq!(
            sites.collect::<Vec<_>>(),
            [
                (2, 10, 1),
                (3, 20, 1),
                (2, 30, 1),
                (3, 40, 1),
                (3, 50, 1),
                (3, 60, 1)
            ]
        );
    }

    #[test]
    fn context_id_stream_wraps_before_the_small_integer_limit() {
        let reg = CausalContextRegistry::new();
        let pid = RawWord::local_pid(0, 0, 1);
        reg.set_context_id_stream(CONTEXT_ID_LIMIT - 1, 1);
        assert_eq!(
            reg.mint_context("a", 1, 0, pid, 1).context_id,
            CONTEXT_ID_LIMIT - 1
        );
        assert_eq!(
            reg.mint_context("b", 1, 0, pid, 2).context_id,
            FIRST_CONTEXT_ID
        );
    }

    #[test]
    fn causal_registries_mint_deterministically_and_isolate_colliding_external_origins() {
        let reg_a = CausalContextRegistry::new();
        let reg_b = CausalContextRegistry::new();
        let pid_a = RawWord::local_pid(0, 0, 1);
        let pid_b = RawWord::local_pid(0, 0, 2);
        let tok_a = reg_a.mint_context("node_a", 1, 0, pid_a, 100);
        let tok_b = reg_b.mint_context("node_b", 2, 0, pid_b, 200);
        // Independent registries start from the same deterministic per-registry counter.
        assert_eq!(tok_a.context_id, tok_b.context_id);

        // Multi-node namespaces set deterministically never collide.
        reg_b.set_next_context_id(0x0F3A_0000_0010_0001);
        let tok_b2 = reg_b.mint_context("node_b_2", 2, 0, pid_b, 201);
        assert_ne!(tok_a.context_id, tok_b2.context_id);

        // Even with an externally colliding numeric context_id, distinct origins do not merge
        // and `get_for_token` returns only the matching origin's record and hops.
        let ext_1 = CausalToken::new_ingress(777, 1, 0, pid_a, 10);
        let ext_2 = CausalToken::new_ingress(777, 2, 0, pid_b, 20);
        let reg_c = CausalContextRegistry::new();
        reg_c.register_token(&ext_1, "origin_1".into());
        reg_c.register_token(&ext_2, "origin_2".into());
        reg_c.record_hop(&ext_1, pid_a, pid_b, 11, "hop_origin_1");
        reg_c.record_hop(&ext_2, pid_b, pid_a, 21, "hop_origin_2");
        assert_eq!(reg_c.recent().len(), 2);

        let rec_1 = reg_c.get_for_token(&ext_1).expect("origin 1 record");
        assert_eq!(rec_1.ingress_label, "origin_1");
        assert_eq!(rec_1.hops.len(), 1);
        assert_eq!(rec_1.hops[0].note, "hop_origin_1");

        let rec_2 = reg_c.get_for_token(&ext_2).expect("origin 2 record");
        assert_eq!(rec_2.ingress_label, "origin_2");
        assert_eq!(rec_2.hops.len(), 1);
        assert_eq!(rec_2.hops[0].note, "hop_origin_2");
    }

    #[test]
    fn record_hop_converts_note_before_mutating_retained_state() {
        struct PanicNote;
        impl From<PanicNote> for String {
            fn from(_: PanicNote) -> Self {
                panic!("conversion failed")
            }
        }
        let reg = CausalContextRegistry::new();
        let pid = RawWord::local_pid(0, 0, 1);
        let mut tok = reg.mint_context("req", 1, 0, pid, 10);
        tok.serial = 99;
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            reg.record_hop(&tok, pid, pid, 20, PanicNote);
        }));
        assert!(res.is_err());
        let rec = reg.get(tok.context_id).expect("record preserved");
        assert_eq!(rec.max_serial, 0);
        assert!(rec.hops.is_empty());
    }

    #[test]
    fn shared_flight_ring_wraparound_publishes_coherent_records() {
        use std::sync::atomic::AtomicBool;
        use std::sync::{Arc, Barrier};
        let ring = Arc::new(FlightRing::with_capacity_pow2(16));
        let stop = Arc::new(AtomicBool::new(false));
        let writers = 24u16;
        let per_round = 256u64;
        let rounds = 32u64;
        let round_start = Arc::new(Barrier::new(usize::from(writers) + 1));
        let round_end = Arc::new(Barrier::new(usize::from(writers) + 1));
        let reader = {
            let ring = Arc::clone(&ring);
            let stop = Arc::clone(&stop);
            std::thread::spawn(move || {
                let mut observed = 0usize;
                while !stop.load(Ordering::Relaxed) {
                    for ev in ring.snapshot() {
                        let tid = ev.sched_id;
                        assert_eq!(ev.actor_pid, RawWord::local_pid(tid, 0, u32::from(tid) + 1));
                        assert_eq!(ev.reductions, u32::from(tid) + 100);
                        assert_eq!(
                            ev.peer_or_aux,
                            0xA000_0000_0000_0000_u64 | (u64::from(tid) << 32) | u64::from(tid)
                        );
                        observed += 1;
                    }
                }
                observed
            })
        };
        let mut handles = Vec::new();
        for tid in 0..writers {
            let ring = Arc::clone(&ring);
            let round_start = Arc::clone(&round_start);
            let round_end = Arc::clone(&round_end);
            handles.push(std::thread::spawn(move || {
                let pid = RawWord::local_pid(tid, 0, u32::from(tid) + 1);
                let aux = 0xA000_0000_0000_0000_u64 | (u64::from(tid) << 32) | u64::from(tid);
                for _ in 0..rounds {
                    round_start.wait();
                    for _ in 0..per_round {
                        ring.record_with_reason(
                            tid,
                            pid,
                            tid as u8,
                            DescheduleReason::None,
                            FlightKind::Send,
                            u32::from(tid) + 100,
                            aux,
                        );
                    }
                    round_end.wait();
                }
            }));
        }
        for round in 1..=rounds {
            round_start.wait();
            round_end.wait();
            let snap = ring.snapshot();
            assert_eq!(snap.len(), 16);
            let total = u64::from(writers) * per_round * round;
            let expected_seqs: Vec<u64> = ((total - 15)..=total).collect();
            let actual_seqs: Vec<u64> = snap.iter().map(|e| e.seq).collect();
            assert_eq!(
                actual_seqs, expected_seqs,
                "round {round}: shared writers must publish the newest 16 contiguous sequences without stale wrap overwrites"
            );
            for ev in snap {
                let tid = ev.sched_id;
                assert_eq!(ev.actor_pid, RawWord::local_pid(tid, 0, u32::from(tid) + 1));
                assert_eq!(ev.reductions, u32::from(tid) + 100);
                assert_eq!(
                    ev.peer_or_aux,
                    0xA000_0000_0000_0000_u64 | (u64::from(tid) << 32) | u64::from(tid)
                );
            }
        }
        for h in handles {
            h.join().expect("writer finished");
        }
        stop.store(true, Ordering::Relaxed);
        let observed = reader.join().expect("reader finished");
        assert!(observed > 0, "reader must observe live snapshots");
    }
}
