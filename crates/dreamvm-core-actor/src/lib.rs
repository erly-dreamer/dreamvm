#![forbid(unsafe_code)]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

//! # `dreamvm-core-actor` (Layer 13)
//!
//! The `native-processes` feature enables Rust service and grain protocols,
//! including the GenServer and substrate APIs and the supervisor child-spec
//! vocabulary. The default `beam`
//! feature also enables BEAM execution homes and code loading support.
//!
//! Cache-line-split unified `Actor`:
//! - Exact **`128 B` `#[repr(C, align(64))] ActorHot`** (`2 × 64 B` cache lines) +
//!   **`<= 512 B` `ActorColdExec`**, driving both BEAM bytecode and Rust `AsyncActorBody`
//!   homes under one `Pid`!
//! - **`16 B` `#[repr(C)] TurnOutcome`** (`ScalarPair(u64, u64)` returned in `(rax, rdx)`
//!   with zero `sret` spills).
//! - **`32 B` `TimerEntry` `LocalTimerWheel`** (generational-token indexed cancel;
//!   hint renewal scans the mask and every stored entry of each non-empty bucket,
//!   canceled slots included, and takes a `select_unpredictable` min).
//! - **`MailboxQueue`** with `O(1)` `recv_mark` / `recv_set` selective-receive cursors.
//! - **`ActorTable`** borrows sender and receiver together through
//!   [`PagedActorSlots::get_disjoint_mut`] for same-scheduler send, link and monitor.

#[cfg(test)]
extern crate self as dreamvm_core_actor;

use core::hint::select_unpredictable;
use core::num::NonZeroU32;
use core::sync::atomic::{AtomicU32, Ordering};
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

#[cfg(feature = "beam")]
use dreamvm_core_code::{CallFrame, CatchFrame, CodeModule, Opcode};
use dreamvm_core_heap::literal_pool::ActiveLiteralArea;
use dreamvm_core_heap::{MinorGcStats, OriginAlloc, OverflowScratch, Processes, RegionOwner};
use dreamvm_core_word::{ATOM_PROCESS, ERR_SENTINEL_TAG, RawWord};

#[cfg(feature = "native-processes")]
pub mod genserver;
#[cfg(feature = "native-processes")]
pub mod substrate;
#[cfg(all(test, feature = "native-processes"))]
#[path = "../tests/support/substrate_conformance/mod.rs"]
pub(crate) mod substrate_conformance;
#[cfg(feature = "native-processes")]
pub mod supervisor;

/// A process's reductions per time slice (`CONTEXT_REDS`, erl_vm.h): the
/// budget every scheduler turn starts from.
pub const CONTEXT_REDS: u32 = 4000;

/// Per-VM scheduling slice policy governing reduction preemption and JIT loop/call checks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SlicePreemptionPolicy {
    /// Preemptive scheduling with a positive per-turn reduction budget (`4_000` by default).
    /// Can be tuned dynamically at runtime via [`SliceBudgetHandle::set_reductions`].
    Preemptive(NonZeroU32),
    /// Fixed per-VM cooperative execution mode: elides JIT call/backedge reduction checks at
    /// compile time and seeds actor turns with `u32::MAX` reductions while preserving explicit
    /// yields (`receive` wait, `erlang:yield/0`, BIF traps, and process exit).
    Cooperative,
}

impl Default for SlicePreemptionPolicy {
    #[inline]
    fn default() -> Self {
        Self::Preemptive(const { NonZeroU32::new(CONTEXT_REDS).unwrap() })
    }
}

impl SlicePreemptionPolicy {
    /// Whether this policy disables implicit reduction-exhaustion yields.
    #[inline]
    #[must_use]
    pub const fn is_cooperative(self) -> bool {
        matches!(self, Self::Cooperative)
    }

    /// Initial per-turn reduction budget (`u32::MAX` for [`Self::Cooperative`]).
    #[inline]
    #[must_use]
    pub const fn turn_budget(self) -> u32 {
        match self {
            Self::Preemptive(n) => n.get(),
            Self::Cooperative => u32::MAX,
        }
    }
}

/// Error returned when [`SliceBudgetHandle::set_reductions`] is called on a handle created
/// with immutable [`SlicePreemptionPolicy::Cooperative`] codegen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CooperativePolicyImmutableError;

impl core::fmt::Display for CooperativePolicyImmutableError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("cannot dynamically set reductions on an immutable Cooperative VM policy")
    }
}

impl core::error::Error for CooperativePolicyImmutableError {}

/// Shared, zero-hot-loop-overhead atomic handle for a VM's [`SlicePreemptionPolicy`].
///
/// Encoding in `AtomicU32`:
/// - `0`: immutable [`SlicePreemptionPolicy::Cooperative`] (`load_turn_budget() -> u32::MAX`)
/// - `1..=u32::MAX`: [`SlicePreemptionPolicy::Preemptive`] (`load_turn_budget() -> n`)
#[derive(Clone, Debug)]
pub struct SliceBudgetHandle {
    raw: Arc<AtomicU32>,
}

impl Default for SliceBudgetHandle {
    #[inline]
    fn default() -> Self {
        Self::default_preemptive()
    }
}

impl SliceBudgetHandle {
    /// Creates a handle initialized to `policy`.
    #[must_use]
    pub fn new(policy: SlicePreemptionPolicy) -> Self {
        let encoded = match policy {
            SlicePreemptionPolicy::Cooperative => 0,
            SlicePreemptionPolicy::Preemptive(n) => n.get(),
        };
        Self {
            raw: Arc::new(AtomicU32::new(encoded)),
        }
    }

    /// Creates a default preemptive handle (`4_000` reductions per turn).
    #[must_use]
    pub fn default_preemptive() -> Self {
        Self::new(SlicePreemptionPolicy::default())
    }

    /// Creates an immutable cooperative handle (`0` internal encoding -> `u32::MAX` turn budget).
    #[must_use]
    pub fn cooperative() -> Self {
        Self::new(SlicePreemptionPolicy::Cooperative)
    }

    /// Returns `true` when this handle was created with [`SlicePreemptionPolicy::Cooperative`].
    #[inline(always)]
    #[must_use]
    pub fn is_cooperative(&self) -> bool {
        self.raw.load(Ordering::Relaxed) == 0
    }

    /// Loads the active per-turn reduction budget with `Ordering::Relaxed` (`0` inner-loop cost).
    #[inline(always)]
    #[must_use]
    pub fn load_turn_budget(&self) -> u32 {
        let v = self.raw.load(Ordering::Relaxed);
        if v == 0 { u32::MAX } else { v }
    }

    /// Alias returning the active context reduction budget (`u32::MAX` when cooperative).
    #[inline(always)]
    #[must_use]
    pub fn context_reductions(&self) -> u32 {
        self.load_turn_budget()
    }

    /// Reads the current [`SlicePreemptionPolicy`] snapshot.
    #[inline]
    #[must_use]
    pub fn policy(&self) -> SlicePreemptionPolicy {
        match NonZeroU32::new(self.raw.load(Ordering::Relaxed)) {
            Some(n) => SlicePreemptionPolicy::Preemptive(n),
            None => SlicePreemptionPolicy::Cooperative,
        }
    }

    /// Atomically updates the preemptive slice reduction budget while the VM is running.
    ///
    /// Returns `Err(CooperativePolicyImmutableError)` if this handle was created with
    /// [`SlicePreemptionPolicy::Cooperative`] (since cooperative JIT artifacts elide reduction
    /// checks at compile time).
    #[inline]
    pub fn set_reductions(&self, reds: NonZeroU32) -> Result<(), CooperativePolicyImmutableError> {
        if self.raw.load(Ordering::Relaxed) == 0 {
            return Err(CooperativePolicyImmutableError);
        }
        self.raw.store(reds.get(), Ordering::Relaxed);
        Ok(())
    }
}

/// X registers BEAM code may address (OTP `MAX_REG`): the size of a scheduler's [`XRegFile`].
pub const MAX_X_REGS: usize = 1024;

/// X registers kept inline in [`ActorHot::x`]; the rest of a process's live window sits in
/// [`ActorColdExec::x_ext`].
pub const INLINE_X_REGS: usize = 6;

#[cfg(feature = "beam")]
const _: () = assert!(MAX_X_REGS == dreamvm_core_code::MAX_X_REGS);

/// A process's saved `X6..` registers ([`ActorColdExec::x_ext`]).
pub type XExt = Box<[RawWord], OriginAlloc<Processes>>;

/// One scheduler's X register file, shared by every process that scheduler runs.
///
/// As in C BEAM, a running process uses the scheduler's registers and saves only its live
/// window between turns ([`XRegFile::load`] / [`XRegFile::save`]). The file is sized for
/// the largest register OTP allows, so code indexing it with a validated register number
/// needs no bounds check, while an idle process stores no more than it uses.
///
/// Invariant between turns: every register from `X6` up is `nil`. A turn may therefore
/// widen its window without clearing anything, and [`XRegFile::save`] restores the
/// invariant by clearing the window it saved.
pub struct XRegFile(Box<[RawWord; MAX_X_REGS], OriginAlloc<Processes>>);

impl XRegFile {
    pub fn new() -> Self {
        Self(Box::new_in(
            [RawWord::nil(); MAX_X_REGS],
            OriginAlloc::new(),
        ))
    }

    #[inline(always)]
    pub fn regs(&mut self) -> &mut [RawWord; MAX_X_REGS] {
        &mut self.0
    }

    /// Starts a turn: copies a process's saved window (`ActorHot::x` and `x_ext`) into the
    /// file and returns its width.
    #[inline]
    pub fn load(&mut self, inline: &[RawWord; INLINE_X_REGS], ext: &[RawWord]) -> usize {
        self.0[..INLINE_X_REGS].copy_from_slice(inline);
        self.load_ext(ext)
    }

    /// [`XRegFile::load`] for an engine that keeps `X0..X5` in `ActorHot::x` while it runs.
    ///
    /// `ext` comes from [`XRegFile::save_ext`], which never saves more than the file holds.
    #[inline]
    pub fn load_ext(&mut self, ext: &[RawWord]) -> usize {
        self.0[INLINE_X_REGS..][..ext.len()].copy_from_slice(ext);
        INLINE_X_REGS + ext.len()
    }

    /// Ends a turn: saves `X0..X(window - 1)` into `inline` and `ext` (resizing `ext` to
    /// fit) and clears the saved registers so the next process starts from `nil`.
    #[inline]
    pub fn save(&mut self, window: usize, inline: &mut [RawWord; INLINE_X_REGS], ext: &mut XExt) {
        inline.copy_from_slice(&self.0[..INLINE_X_REGS]);
        self.save_ext(window, ext);
    }

    /// [`XRegFile::save`] for an engine that keeps `X0..X5` in `ActorHot::x` while it runs.
    /// Grow-only on hot turns (`needed <= ext.len()` writes in place and `nil`-fills the tail
    /// with `0` allocations); trailing `nil` capacity is shrunk only on initial `WaitingRecv`
    /// park or `hibernate` via `Actor::compact_parked_beam_slack`.
    #[inline]
    pub fn save_ext(&mut self, window: usize, ext: &mut XExt) {
        let window = window.clamp(INLINE_X_REGS, MAX_X_REGS);
        let Some(live) = self.0[INLINE_X_REGS..].get_mut(..window - INLINE_X_REGS) else {
            return;
        };
        let mut needed = live.len();
        while needed > 0 && live[needed - 1] == RawWord::nil() {
            needed -= 1;
        }
        if needed <= ext.len() {
            ext[..needed].copy_from_slice(&live[..needed]);
            ext[needed..].fill(RawWord::nil());
        } else {
            let mut resized = Vec::with_capacity_in(needed, OriginAlloc::new());
            resized.extend_from_slice(&live[..needed]);
            *ext = resized.into_boxed_slice();
        }
        live.fill(RawWord::nil());
        debug_assert!(
            self.0.iter().skip(window).all(|w| *w == RawWord::nil()),
            "an X register above the live window ({window}) was written during the turn"
        );
    }
}

impl Default for XRegFile {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(feature = "native-processes")]
pub mod grain;
pub mod homes;
#[forbid(unsafe_code)]
pub mod io_port_driver;
pub mod kernel;
pub mod observability;
pub mod port_trace;
pub mod system_monitor;
pub mod trace_registry;

#[cfg(feature = "beam")]
pub use homes::ParkedBeamActivation;
pub use homes::{
    ApplyBeam, ApplyOutcome, AsyncDriverCommand, AsyncFunOutcome, AsyncFutureHome, AsyncHandle,
    AsyncRecv, BeamApplyRequest, BeamDecode, BeamEncode, BoundaryOutcome, BoxedAsyncFunFactory,
    CallAction, CallDeadline, CallSiteCompletion, CallWaitEntry, CallWaitErr, CallWaitOutcome,
    CallWaitSink, CastAction, CaughtBeamException, CommittedCallSite, FiberCoroutine, FiberCtx,
    FiberHome, FiberStep, FlatMapFieldCache, GenCallFrom, GenReplyRoute, MAX_ACTIVATION_DEPTH,
    MigrationError, NativeCallSiteKind, NativeEntryPayload, ParkedActivation,
    ParkedNativeActivation, PendingRequest, ProcessEffect, RecvFilter, RequestCancelCell,
    RetiredRequest, SavedProfileCurrent, SentTo, ServiceCtx, ServiceHome, ServiceHomeObj,
    ServiceTurnStep, Sleep, SpawnRefusal, StagedNativeEntry, TerminateReport, ThreadBridge,
    ThreadCtx, ThreadHomeHandle, ThreadOutboundEffect, ThreadPermit, ThreadStartGate,
    ThreadTierPool, TypedGenServer, alloc_activation_id, alloc_native_sleep_seq, decode_from_owner,
    is_sys_or_parent_exit_word, rust_panic_exit_reason,
};
pub use kernel::{
    ALIAS_ONESHOT_REPLY_FLAG, ALIAS_PRIORITY_FLAG, ALIAS_REF_FLAG, BirthWatcher, CopyLiteralsPhase,
    CopyLiteralsReplies, CopyLiteralsRequest, CoreMonitorNodesOpts, CoreNodeTypeOpt,
    CoreSubsystemHooks, DebugControlOp, DetachedTerm, LingeringCodeProcess, MalformedTerm,
    MaxHeapRequest, MaxHeapSize, MonitorAlias, MonitorOptAtoms, MonitorOpts, MultiScheduling,
    NativeKind, NativePending, NativeProcess, NewProcess, PROC_FLAG_ASYNC_DIST,
    PROC_FLAG_NATIVE_KIND_MASK, PROC_FLAG_NATIVE_KIND_SHIFT, PROC_FLAG_NATIVE_PENDING_MASK,
    PROC_FLAG_NATIVE_PENDING_SHIFT, PROC_FLAG_PRIORITY_MESSAGES, PROC_FLAG_SUSPENDED,
    PROC_FLAG_SYSTEM, PROC_FLAG_TRAP_EXIT, PROC_FLAG_WAITING, PendingSpawn, PendingSpawnReply,
    PidReservationGuard, PidSlot, PidSlotDirectory, ProcessLimit, ProcessSlab, SchedulerDoorbell,
    SchedulerShardDir, SignalEnvelope, SignalFoldResult, SlabCustody, SocketMonitorAttach,
    SpawnCustody, SpawnHeap, SpawnHeapRequest, SpawnHeapResolver, SpawnMemOpts, SpawnReplyMode,
    SpawnTarget, SuspendSignal, TermTooLarge, alias_gen_tag, alias_matches_generation,
    alias_matches_pid, alloc_kernel_ref_id, alloc_local_ref_on_owner,
    alloc_local_ref_parts_on_owner, cancel_all_call_waits,
    cancel_call_waits_for_activation_in_turn, enqueue_down_object_tuple,
    enqueue_down_object_tuple_ext, enqueue_down_ref_tuple, enqueue_down_typed_tuple,
    enqueue_exit_tuple, enqueue_exit_tuple_ext, flush_monitor_down_from_mailbox,
    fold_signal_into_actor, mod_id_bloom_mask, monitor_node_when_not_alive, pack_alias_ref_id_ext,
    pack_alias_ref_id_for_pid, pack_proc_flags, parse_monitor_opts, prepare_call_wait_submission,
    read_local_ref_id, read_local_ref_parts, release_suspend_on_exit, retire_call_wait_timeout,
    retire_cancelled_call_wait_in_turn, send_tagged_reply, unpack_alias_ref_gen,
    unpack_alias_ref_id,
};
#[cfg(feature = "beam")]
pub use kernel::{ReentrantBifReserveErr, ReentrantReservationGuard};
pub use observability::{
    ActorWaitProfile, BoundaryKind, BoundaryMarker, CAUSAL_FLAG_CRASH_REPORT,
    CAUSAL_FLAG_SAMPLE_OTEL, CONTEXT_ID_LIMIT, CausalContextRecord, CausalContextRegistry,
    CausalHopSnapshot, CausalIngressRule, CausalToken, DEFAULT_FREEZE_LEASE_MS,
    DEFAULT_SCHED_FLIGHT_RING_SLOTS, DebugFreezeTable, DebugGuardrailEvent, DescheduleReason,
    FIRST_CONTEXT_ID, FlightEvent, FlightKind, FlightRing, FreezeLease, FreezeScope,
    IncidentAnnotation, IncidentId, IncidentProvenanceExtras, IncidentRecord, IncidentRegistry,
    IncidentSnapshot, RecentCrashKey, RecentSendersStatus, SHADOW_HEAD_CAP, SHADOW_TAIL_CAP,
    STATE_LINEAGE_CAP, ShadowFrame, ShadowFrameSnapshot, ShadowRing, StateLineageEntry,
    StateLineageRing, WaitBucket, gate_bits,
};

// ============================================================================
// 16-Byte `(rax, rdx)` `ScalarPair` `TurnOutcome`
// ============================================================================

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u64)]
pub enum TurnKind {
    Completed = 0,
    Yield = 1,
    WaitingRecv = 2,
    WaitingTimer = 3,
    Trap = 4,
    Fault = 5,
    /// Post-writeback committed entry into a same-pid native activation (`raw = 8`,
    /// leaving `6..=7` free for JIT-internal `MODULE_SWITCH` and `INTERP_FALLBACK`).
    EnterNative = 8,
    /// Native activation parked without an active `RecvDemand` on `Actor::mailbox` (`raw = 9`).
    WaitingNative = 9,
}

/// 16-byte register-returned turn outcome (`ScalarPair(u64, u64)` -> returned directly
/// in `(rax, rdx)` under System V AMD64 ABI, eliminating `576 B` `sret` stack spills!).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(C)]
pub struct TurnOutcome {
    pub kind: TurnKind,
    pub payload: u64,
}

const _: () = assert!(core::mem::size_of::<TurnOutcome>() == 16);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TurnOutcomeView {
    Completed(RawWord),
    Yield,
    WaitingRecv,
    WaitingTimer(u64),
    Trap,
    Fault(u32),
    EnterNative,
    WaitingNative,
}

impl TurnOutcome {
    pub const YIELD: Self = Self {
        kind: TurnKind::Yield,
        payload: 0,
    };
    pub const WAITING_RECV: Self = Self {
        kind: TurnKind::WaitingRecv,
        payload: 0,
    };
    pub const TRAP: Self = Self {
        kind: TurnKind::Trap,
        payload: 0,
    };
    pub const ENTER_NATIVE: Self = Self {
        kind: TurnKind::EnterNative,
        payload: 0,
    };
    pub const WAITING_NATIVE: Self = Self {
        kind: TurnKind::WaitingNative,
        payload: 0,
    };

    #[inline(always)]
    pub const fn completed(val: RawWord) -> Self {
        Self {
            kind: TurnKind::Completed,
            payload: val.0,
        }
    }

    #[inline(always)]
    pub const fn waiting_timer(token_raw: u64) -> Self {
        Self {
            kind: TurnKind::WaitingTimer,
            payload: token_raw,
        }
    }

    #[inline(always)]
    pub const fn fault(code: u32) -> Self {
        Self {
            kind: TurnKind::Fault,
            payload: code as u64,
        }
    }

    #[inline(always)]
    pub const fn view(self) -> TurnOutcomeView {
        match self.kind {
            TurnKind::Completed => TurnOutcomeView::Completed(RawWord(self.payload)),
            TurnKind::Yield => TurnOutcomeView::Yield,
            TurnKind::WaitingRecv => TurnOutcomeView::WaitingRecv,
            TurnKind::WaitingTimer => TurnOutcomeView::WaitingTimer(self.payload),
            TurnKind::Trap => TurnOutcomeView::Trap,
            TurnKind::Fault => TurnOutcomeView::Fault(self.payload as u32),
            TurnKind::EnterNative => TurnOutcomeView::EnterNative,
            TurnKind::WaitingNative => TurnOutcomeView::WaitingNative,
        }
    }
}

// ============================================================================
// Intrusive-Freelist Fixed-Array LocalTimerWheel (32B entries, indexed cancel)
// ============================================================================

pub const WHEEL_SLOTS: usize = 4096;
pub const WHEEL_MASK: usize = WHEEL_SLOTS - 1;
const NO_FREE: u32 = u32::MAX;

/// Standard `ActorHot::active_timer` (`receive ... after` or `AsyncActorBody::WaitTimerMs`).
pub const TIMER_KIND_ACTOR_RECV: u8 = 0;
/// Activation-scoped `AsyncFutureHome` / `FiberHome` sleep timer (`aux = sleep_seq`,
/// matched with exact `TimerToken`).
pub const TIMER_KIND_NATIVE_SLEEP: u8 = 1;
/// Shard-owned `CallWaitEntry::timer_token` (`aux = call_wait_seq`).
pub const TIMER_KIND_CALL_DEADLINE: u8 = 2;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ExpiredTimer {
    pub pid: RawWord,
    pub kind: u8,
    pub aux: u32,
    pub token: TimerToken,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(transparent)]
pub struct TimerToken(pub u64);

impl TimerToken {
    pub const NONE: Self = Self(0);

    #[inline(always)]
    pub const fn pack(slot: usize, entry_idx: u32, generation: u32) -> Self {
        Self(
            ((slot as u64) & 0xFFF)
                | (((entry_idx as u64) & 0xFF_FFFF) << 12)
                | (((generation as u64) & 0xFFF_FFFF) << 36),
        )
    }

    #[inline(always)]
    pub const fn unpack(self) -> (usize, usize, u32) {
        let slot = (self.0 & 0xFFF) as usize;
        let idx = ((self.0 >> 12) & 0xFF_FFFF) as usize;
        let generation = (self.0 >> 36) as u32;
        (slot, idx, generation)
    }

    #[inline(always)]
    pub const fn is_some(self) -> bool {
        self.0 != 0
    }
}

/// Power-of-two 32-byte (`shl 5`, zero `* 24` `lea`) entry with intrusive `next_free`.
#[derive(Clone, Copy)]
#[repr(C)]
pub struct TimerEntry {
    pub deadline_ms: u64,
    pub target_pid: u64,
    pub generation: u32,
    pub next_free: u32,
    pub active: u8,
    pub kind: u8,
    pub _pad: u16,
    pub aux: u32,
}

const _: () = assert!(core::mem::size_of::<TimerEntry>() == 32);

#[derive(Clone)]
pub struct TimerBucket {
    entries: Vec<TimerEntry>,
    free_head: u32,
    active_in_bucket: u32,
}

/// OTP's rounding of a relative timeout onto a millisecond clock
/// (`get_timeout_pos` and `get_time_left` in `erl_hl_timer.c`). `now` is the
/// precise time on that clock; a virtual clock passes whole milliseconds.
pub mod timeout {
    use core::time::Duration;

    fn whole_ms(d: Duration) -> u64 {
        u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
    }

    /// The first clock millisecond at which `delay_ms` has fully passed since
    /// `now`, so a timeout never fires early: the millisecond `now` falls in is
    /// not counted. A zero delay is due at once.
    #[must_use]
    pub fn pos(now: Duration, delay_ms: u64) -> u64 {
        if delay_ms == 0 {
            return whole_ms(now);
        }
        match now.checked_sub(Duration::from_nanos(1)) {
            Some(before) => whole_ms(before).saturating_add(delay_ms).saturating_add(1),
            None => delay_ms,
        }
    }

    /// The whole milliseconds left until `pos`, counting the millisecond `now`
    /// falls in as passed (`erlang:read_timer/1`, `cancel_timer/1`).
    #[must_use]
    pub fn left(now: Duration, pos: u64) -> u64 {
        let now_ms = now
            .checked_sub(Duration::from_nanos(1))
            .map_or(0, |before| whole_ms(before).saturating_add(1));
        pos.saturating_sub(now_ms)
    }
}

const WHEEL_MASK_WORDS: usize = WHEEL_SLOTS / 64;

#[derive(Clone)]
pub struct LocalTimerWheel {
    buckets: Box<[TimerBucket; WHEEL_SLOTS]>,
    non_empty_mask: Box<[u64; WHEEL_MASK_WORDS]>,
    pub current_ms: u64,
    pub next_deadline_hint_ms: u64,
    active_count: usize,
    /// The instant `current_ms` counts from on a real clock, read when a timer
    /// is armed; `None` for a virtual clock, which `current_ms` alone states.
    origin: Option<std::time::Instant>,
}

impl LocalTimerWheel {
    pub fn new(now_ms: u64) -> Self {
        let buckets_vec: Vec<TimerBucket> = (0..WHEEL_SLOTS)
            .map(|_| TimerBucket {
                entries: Vec::new(),
                free_head: NO_FREE,
                active_in_bucket: 0,
            })
            .collect();
        let buckets = match buckets_vec.into_boxed_slice().try_into() {
            Ok(arr) => arr,
            Err(_) => unreachable!(),
        };
        Self {
            buckets,
            non_empty_mask: Box::new([0u64; WHEEL_MASK_WORDS]),
            current_ms: now_ms,
            next_deadline_hint_ms: u64::MAX,
            active_count: 0,
            origin: None,
        }
    }

    /// Counts the wheel's milliseconds from `origin` on the real clock, so an
    /// armed timeout starts from the moment it is armed.
    pub fn set_origin(&mut self, origin: std::time::Instant) {
        self.origin = Some(origin);
    }

    /// Whether the wheel reads a real clock.
    #[must_use]
    pub fn has_origin(&self) -> bool {
        self.origin.is_some()
    }

    /// The precise time now on the wheel's clock: the real clock since its
    /// origin, or `current_ms` on a virtual clock.
    #[must_use]
    pub fn now(&self) -> core::time::Duration {
        let wheel = core::time::Duration::from_millis(self.current_ms);
        self.origin.map_or(wheel, |origin| {
            let offset = core::time::Duration::from_nanos(
                dreamvm_core_heap::clock::monotonic_base_offset_ns(),
            );
            origin.elapsed().saturating_add(offset).max(wheel)
        })
    }

    /// The wheel millisecond at which `delay_ms` from now has fully passed.
    #[must_use]
    pub fn deadline_after(&self, delay_ms: u64) -> u64 {
        timeout::pos(self.now(), delay_ms)
    }

    /// Arms a timer that fires once `delay_ms` has passed from now.
    #[inline(always)]
    pub fn schedule(&mut self, delay_ms: u64, target_pid: u64) -> TimerToken {
        let deadline_ms = self.deadline_after(delay_ms);
        self.schedule_at(deadline_ms, target_pid)
    }

    /// Arms a timer that fires at wheel millisecond `deadline_ms`.
    #[inline(always)]
    pub fn schedule_at(&mut self, deadline_ms: u64, target_pid: u64) -> TimerToken {
        self.schedule_tagged_at(deadline_ms, target_pid, TIMER_KIND_ACTOR_RECV, 0)
    }

    /// Arms a tagged timer (`TIMER_KIND_*`) that fires once `delay_ms` has passed from now.
    #[inline(always)]
    pub fn schedule_tagged(
        &mut self,
        delay_ms: u64,
        target_pid: u64,
        kind: u8,
        aux: u32,
    ) -> TimerToken {
        let deadline_ms = self.deadline_after(delay_ms);
        self.schedule_tagged_at(deadline_ms, target_pid, kind, aux)
    }

    /// Arms a tagged timer (`TIMER_KIND_*`) that fires at wheel millisecond `deadline_ms`.
    #[inline(always)]
    pub fn schedule_tagged_at(
        &mut self,
        deadline_ms: u64,
        target_pid: u64,
        kind: u8,
        aux: u32,
    ) -> TimerToken {
        self.active_count = self.active_count.saturating_add(1);
        // Branchless `cmov` update via Rust `1.88` `select_unpredictable`.
        self.next_deadline_hint_ms = select_unpredictable(
            deadline_ms < self.next_deadline_hint_ms,
            deadline_ms,
            self.next_deadline_hint_ms,
        );
        let slot = (deadline_ms as usize) & WHEEL_MASK;
        let bucket = &mut self.buckets[slot];
        if bucket.active_in_bucket == 0 {
            self.non_empty_mask[slot >> 6] |= 1u64 << (slot & 63);
        }
        bucket.active_in_bucket = bucket.active_in_bucket.saturating_add(1);
        let free_idx = bucket.free_head;
        if let Some(entry) = bucket.entries.get_mut(free_idx as usize) {
            bucket.free_head = entry.next_free;
            let mut next_gen = entry.generation.wrapping_add(1) & 0xFFF_FFFF;
            if next_gen == 0 {
                next_gen = 1;
            }
            *entry = TimerEntry {
                deadline_ms,
                target_pid,
                generation: next_gen,
                next_free: NO_FREE,
                active: 1,
                kind,
                _pad: 0,
                aux,
            };
            TimerToken::pack(slot, free_idx, next_gen)
        } else {
            let idx = bucket.entries.len() as u32;
            bucket.entries.push(TimerEntry {
                deadline_ms,
                target_pid,
                generation: 1,
                next_free: NO_FREE,
                active: 1,
                kind,
                _pad: 0,
                aux,
            });
            TimerToken::pack(slot, idx, 1)
        }
    }

    /// Array-indexed cancel with intrusive freelist (`0` panics, `0` allocs, `0` pushes).
    ///
    /// Slot/index/generation removal itself is `O(1)`. When the canceled deadline held
    /// the earliest-deadline hint and timers remain armed, the hint is renewed by one
    /// `earliest_active_deadline` walk, which scans the non-empty mask and visits every
    /// stored entry of each non-empty bucket, canceled slots included
    /// (`O(active buckets × entries per bucket)`).
    #[inline(always)]
    pub fn cancel(&mut self, token: TimerToken) -> Option<u64> {
        let (slot, idx, generation) = token.unpack();
        let now = self.now();
        let slot_masked = slot & WHEEL_MASK;
        let bucket = &mut self.buckets[slot_masked];
        let entry = bucket.entries.get_mut(idx)?;
        if entry.active != 0 && entry.generation == generation {
            let cancelled_deadline = entry.deadline_ms;
            entry.active = 0;
            entry.next_free = bucket.free_head;
            bucket.free_head = idx as u32;
            bucket.active_in_bucket = bucket.active_in_bucket.saturating_sub(1);
            if bucket.active_in_bucket == 0 {
                self.non_empty_mask[slot_masked >> 6] &= !(1u64 << (slot_masked & 63));
            }
            self.active_count = self.active_count.saturating_sub(1);
            if self.active_count == 0 {
                self.next_deadline_hint_ms = u64::MAX;
            } else if cancelled_deadline <= self.next_deadline_hint_ms {
                self.next_deadline_hint_ms = self.earliest_active_deadline().unwrap_or(u64::MAX);
            }
            Some(timeout::left(now, cancelled_deadline))
        } else {
            None
        }
    }

    pub fn earliest_active_deadline(&self) -> Option<u64> {
        if self.active_count == 0 {
            return None;
        }
        let mut best = u64::MAX;
        for (word_idx, &word) in self.non_empty_mask.iter().enumerate() {
            let mut bits = word;
            while bits != 0 {
                let bit = bits.trailing_zeros() as usize;
                bits &= bits - 1;
                let slot = (word_idx << 6) | bit;
                for e in &self.buckets[slot].entries {
                    if e.active != 0 {
                        best = select_unpredictable(e.deadline_ms < best, e.deadline_ms, best);
                    }
                }
            }
        }
        // `active_count > 0` means some scanned entry set `best`, even when its
        // deadline is `u64::MAX`.
        Some(best)
    }

    pub fn advance_to(&mut self, target_ms: u64, expired_pids: &mut Vec<RawWord>) {
        self.advance_with(target_ms, |ev| expired_pids.push(ev.pid));
    }

    pub fn advance_tagged_to(&mut self, target_ms: u64, expired: &mut Vec<ExpiredTimer>) {
        self.advance_with(target_ms, |ev| expired.push(ev));
    }

    fn advance_with(&mut self, target_ms: u64, mut on_expire: impl FnMut(ExpiredTimer)) {
        if target_ms < self.current_ms
            || (target_ms == self.current_ms && self.next_deadline_hint_ms > target_ms)
        {
            return;
        }
        let span = target_ms - self.current_ms;
        if span >= WHEEL_SLOTS as u64 {
            // A full rotation or more: every bucket can hold a due entry.
            for word_idx in 0..WHEEL_MASK_WORDS {
                let mut bits = self.non_empty_mask[word_idx];
                while bits != 0 {
                    let bit = bits.trailing_zeros() as usize;
                    bits &= bits - 1;
                    self.expire_bucket((word_idx << 6) | bit, target_ms, &mut on_expire);
                }
            }
        } else {
            // Visit each tick in `(current_ms, target_ms]`, plus `current_ms` itself
            // when an entry due then is still waiting.
            let first_tick =
                self.current_ms + u64::from(self.next_deadline_hint_ms > self.current_ms);
            for tick in first_tick..=target_ms {
                let slot = (tick as usize) & WHEEL_MASK;
                if self.non_empty_mask[slot >> 6] & (1u64 << (slot & 63)) != 0 {
                    self.expire_bucket(slot, target_ms, &mut on_expire);
                }
            }
        }
        self.current_ms = target_ms;
        if self.active_count == 0 {
            self.next_deadline_hint_ms = u64::MAX;
        } else if self.next_deadline_hint_ms <= target_ms {
            self.next_deadline_hint_ms = self.earliest_active_deadline().unwrap_or(u64::MAX);
        }
    }

    /// Fires every active entry in `slot` whose deadline is at or before `target_ms`.
    fn expire_bucket(
        &mut self,
        slot: usize,
        target_ms: u64,
        on_expire: &mut impl FnMut(ExpiredTimer),
    ) {
        let bucket = &mut self.buckets[slot];
        let mut expired_in_bucket = 0u32;
        for (idx, entry) in bucket.entries.iter_mut().enumerate() {
            if entry.active != 0 && entry.deadline_ms <= target_ms {
                entry.active = 0;
                entry.next_free = bucket.free_head;
                bucket.free_head = idx as u32;
                expired_in_bucket += 1;
                on_expire(ExpiredTimer {
                    pid: RawWord(entry.target_pid),
                    kind: entry.kind,
                    aux: entry.aux,
                    token: TimerToken::pack(slot, idx as u32, entry.generation),
                });
            }
        }
        if expired_in_bucket > 0 {
            self.active_count = self.active_count.saturating_sub(expired_in_bucket as usize);
            bucket.active_in_bucket = bucket.active_in_bucket.saturating_sub(expired_in_bucket);
            if bucket.active_in_bucket == 0 {
                self.non_empty_mask[slot >> 6] &= !(1u64 << (slot & 63));
            }
        }
    }

    /// Drops active wheel timers matching `pid_filter` (`None` drops all timers on this wheel).
    pub fn clear_timers(&mut self, pid_filter: Option<RawWord>) -> usize {
        let mut dropped = 0usize;
        for (word_idx, mask_word) in self.non_empty_mask.iter_mut().enumerate() {
            let mut bits = *mask_word;
            while bits != 0 {
                let bit = bits.trailing_zeros() as usize;
                bits &= bits - 1;
                let slot = (word_idx << 6) | bit;
                let bucket = &mut self.buckets[slot];
                let mut cleared_in_bucket = 0u32;
                for (idx, entry) in bucket.entries.iter_mut().enumerate() {
                    if entry.active != 0 && pid_filter.is_none_or(|p| entry.target_pid == p.0) {
                        entry.active = 0;
                        entry.next_free = bucket.free_head;
                        bucket.free_head = idx as u32;
                        cleared_in_bucket += 1;
                        self.active_count = self.active_count.saturating_sub(1);
                        dropped += 1;
                    }
                }
                if cleared_in_bucket > 0 {
                    bucket.active_in_bucket =
                        bucket.active_in_bucket.saturating_sub(cleared_in_bucket);
                    if bucket.active_in_bucket == 0 {
                        *mask_word &= !(1u64 << bit);
                    }
                }
            }
        }
        self.next_deadline_hint_ms = if self.active_count == 0 {
            u64::MAX
        } else {
            self.earliest_active_deadline().unwrap_or(u64::MAX)
        };
        dropped
    }
}

// ============================================================================
// Random-Access Mailbox + 4-Slot Inline `recv_mark` / `recv_set` Table
// ============================================================================

const MAILBOX_TOMBSTONE: RawWord = RawWord(ERR_SENTINEL_TAG);
pub const RECV_MARKER_SLOTS: usize = 4;

const MARKER_ACTIVE_BIT: u32 = 1 << 31;
const MARKER_BOUND_BIT: u32 = 1 << 30;
const MARKER_REF_HI_MASK: u32 = (1 << 30) - 1;

/// One receive-marker slot: a saved queue position, reserved by `recv_mark` or
/// `recv_marker_reserve` and optionally bound to an 82-bit local reference.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct RecvMarkerSlot {
    /// The queue position (absolute entry index) the marker saved.
    pub abs_idx: u32,
    /// Bit 31: `active`, bit 30: `bound`, bits `0..30`: upper local-ref header payload (`ref_hi`).
    pub flags_and_hi: u32,
    /// The 64-bit body word of the reference the marker is bound to, when `bound`.
    pub ref_id: u64,
}

impl RecvMarkerSlot {
    #[inline(always)]
    #[must_use]
    pub const fn active(self) -> bool {
        (self.flags_and_hi & MARKER_ACTIVE_BIT) != 0
    }

    #[inline(always)]
    pub fn set_active(&mut self, active: bool) {
        if active {
            self.flags_and_hi |= MARKER_ACTIVE_BIT;
        } else {
            self.flags_and_hi &= !MARKER_ACTIVE_BIT;
        }
    }

    #[inline(always)]
    #[must_use]
    pub const fn bound(self) -> bool {
        (self.flags_and_hi & MARKER_BOUND_BIT) != 0
    }

    #[inline(always)]
    #[must_use]
    pub const fn ref_parts(self) -> (u32, u64) {
        (self.flags_and_hi & MARKER_REF_HI_MASK, self.ref_id)
    }
}

const _: () = assert!(core::mem::size_of::<RecvMarkerSlot>() == 16);

pub struct MailboxQueue {
    pub entries: Vec<RawWord, OriginAlloc<Processes>>,
    /// The receive-marker slots, allocated when the process first marks a
    /// queue position, behind one pointer like `side`.
    markers: Option<Box<[RecvMarkerSlot; RECV_MARKER_SLOTS]>>,
    unread_count: u32,
    /// Length of the priority prefix: the first `prio_count` unread messages
    /// from `msg_head` are priority messages, in arrival order.
    prio_count: u32,
    /// The rarely used side tables, behind one pointer so the actor's cold half
    /// stays within its 512-byte budget.
    side: Option<Box<MailboxSide>>,
}

#[derive(Clone, Default)]
struct MailboxSide {
    /// Sequential trace tokens of queued messages, by absolute entry index. A
    /// message without one carries none (`[]`) and resets the receiver's token.
    seq_tokens: Vec<(u32, MessageSeqToken)>,
    /// Armed 64-bit `CausalToken` actions (`Token(Box<CausalToken>)` or `Preserve`
    /// system signal) by absolute entry index (`0 B` heap when unarmed).
    causal_tokens: Vec<(u32, MessageCausalToken)>,
    /// Messages the process sent itself while its queue is on the heap, kept on that
    /// heap uncopied until their sends are handled, oldest first. OTP copies nothing
    /// for such a send (`erts_send_message`, erl_message.c). The collector roots them
    /// with the unread messages.
    self_sends: VecDeque<RawWord>,
    /// `long_message_queue` monitoring of this queue's length, while some
    /// session monitors it.
    msgq: Option<system_monitor::MsgqWatch>,
}

impl Default for MailboxQueue {
    fn default() -> Self {
        Self::with_capacity(0)
    }
}

impl MailboxQueue {
    #[inline]
    pub fn new() -> Self {
        Self::with_capacity(0)
    }

    pub fn with_capacity(cap: usize) -> Self {
        Self {
            entries: Vec::with_capacity_in(cap, OriginAlloc::new()),
            markers: None,
            unread_count: 0,
            prio_count: 0,
            side: None,
        }
    }

    /// Reconstructs a `MailboxQueue` from compacted boot-snapshot entries and marker slots.
    pub fn from_snapshot_parts(
        entries: &[RawWord],
        markers: [RecvMarkerSlot; RECV_MARKER_SLOTS],
        unread_count: u32,
        prio_count: u32,
    ) -> Self {
        let mut vec = Vec::with_capacity_in(entries.len(), OriginAlloc::new());
        vec.extend_from_slice(entries);
        Self {
            entries: vec,
            markers: markers
                .iter()
                .any(|m| m.active())
                .then(|| Box::new(markers)),
            unread_count,
            prio_count,
            side: None,
        }
    }

    #[inline(always)]
    #[must_use]
    pub const fn unread_count_raw(&self) -> u32 {
        self.unread_count
    }

    /// A copy of the receive-marker slots, all inactive when none was used.
    #[must_use]
    pub fn markers(&self) -> [RecvMarkerSlot; RECV_MARKER_SLOTS] {
        self.markers
            .as_deref()
            .copied()
            .unwrap_or([RecvMarkerSlot::default(); RECV_MARKER_SLOTS])
    }

    /// Replaces the receive-marker slots, as when restoring a checkpoint.
    pub fn set_markers(&mut self, markers: [RecvMarkerSlot; RECV_MARKER_SLOTS]) {
        self.markers = markers
            .iter()
            .any(|m| m.active())
            .then(|| Box::new(markers));
    }

    fn markers_mut(&mut self) -> &mut [RecvMarkerSlot; RECV_MARKER_SLOTS] {
        self.markers
            .get_or_insert_with(|| Box::new([RecvMarkerSlot::default(); RECV_MARKER_SLOTS]))
    }

    /// The active markers, which shift with the entries they point into.
    fn active_markers_mut(&mut self) -> impl Iterator<Item = &mut RecvMarkerSlot> {
        self.markers
            .as_deref_mut()
            .into_iter()
            .flatten()
            .filter(|m| m.active())
    }

    fn has_active_marker(&self) -> bool {
        self.markers
            .as_deref()
            .is_some_and(|markers| markers.iter().any(|m| m.active()))
    }

    /// The number of priority messages queued ahead of the ordinary unread ones.
    #[inline(always)]
    #[must_use]
    pub const fn prio_count(&self) -> u32 {
        self.prio_count
    }

    fn side_mut(&mut self) -> &mut MailboxSide {
        self.side.get_or_insert_with(Default::default)
    }

    fn seq_tokens_mut(&mut self) -> Option<&mut Vec<(u32, MessageSeqToken)>> {
        self.side.as_mut().map(|side| &mut side.seq_tokens)
    }

    /// Whether any unread message in this queue carries an inbound `seq_trace` token
    /// (for example a remote `DOP_*_TT` distribution message arriving before any local
    /// process has activated `seq_trace`).
    #[inline]
    pub fn has_seq_tokens(&self) -> bool {
        self.side
            .as_ref()
            .is_some_and(|side| !side.seq_tokens.is_empty())
    }

    /// Whether any unread message in this queue carries a `CausalToken` or `Preserve` entry.
    #[inline]
    pub fn has_causal_tokens(&self) -> bool {
        self.side
            .as_ref()
            .is_some_and(|side| !side.causal_tokens.is_empty())
    }

    /// Holds a message the process sent itself until its send is handled.
    pub fn hold_self_send(&mut self, msg: RawWord) {
        self.side_mut().self_sends.push_back(msg);
    }

    /// The oldest held self-sent message, as its send is handled.
    pub fn take_self_send(&mut self) -> Option<RawWord> {
        self.side.as_mut()?.self_sends.pop_front()
    }

    /// The generation of the `long_message_queue` limits this queue watches
    /// for, if it watches.
    pub fn msgq_watch_generation(&self) -> Option<u64> {
        Some(self.side.as_ref()?.msgq.as_ref()?.generation)
    }

    /// This queue's `long_message_queue` watch, started if it had none.
    pub fn msgq_watch(&mut self) -> &mut system_monitor::MsgqWatch {
        self.side_mut().msgq.get_or_insert_with(Default::default)
    }

    /// The `long_message_queue` crossings not reported yet.
    pub fn take_msgq_crossings(&mut self) -> Vec<system_monitor::MsgqCrossing> {
        self.side
            .as_mut()
            .and_then(|side| side.msgq.as_mut())
            .map_or_else(Vec::new, system_monitor::MsgqWatch::take_crossings)
    }

    /// Checks a grown queue against its `long_message_queue` limits
    /// (`erts_chk_sys_mon_long_msgq_on`).
    #[inline(always)]
    fn note_grown(&mut self) {
        if let Some(side) = self.side.as_deref_mut()
            && let Some(watch) = side.msgq.as_mut()
        {
            watch.grew(self.unread_count);
        }
    }

    /// Checks a shrunk queue against its `long_message_queue` limits
    /// (`erts_chk_sys_mon_long_msgq_off`).
    #[inline(always)]
    fn note_shrunk(&mut self) {
        if let Some(side) = self.side.as_deref_mut()
            && let Some(watch) = side.msgq.as_mut()
        {
            watch.shrank(self.unread_count);
        }
    }

    #[inline(always)]
    pub fn push_back(&mut self, msg: RawWord) {
        self.entries.push(msg);
        if msg != MAILBOX_TOMBSTONE {
            self.unread_count = self.unread_count.saturating_add(1);
            self.note_grown();
        }
    }

    #[inline]
    pub fn push_back_with_seq(&mut self, msg: RawWord, seq_tok: Option<DetachedSeqTraceToken>) {
        self.push_back_with_seq_and_causal(msg, seq_tok, None);
    }

    #[inline]
    pub fn push_back_with_seq_and_causal(
        &mut self,
        msg: RawWord,
        seq_tok: Option<DetachedSeqTraceToken>,
        causal_tok: Option<Box<observability::CausalToken>>,
    ) {
        let abs_idx = self.entries.len() as u32;
        self.entries.push(msg);
        if msg != MAILBOX_TOMBSTONE {
            self.unread_count = self.unread_count.saturating_add(1);
            self.note_grown();
        }
        if let Some(tok) = seq_tok {
            self.side_mut()
                .seq_tokens
                .push((abs_idx, MessageSeqToken::Token(tok)));
        }
        if let Some(ctok) = causal_tok {
            self.side_mut()
                .causal_tokens
                .push((abs_idx, MessageCausalToken::Token(ctok)));
        }
    }

    /// Queues a system message, such as a `DOWN` or a timer's, that leaves the
    /// receiver's sequential trace token as it is (`am_undefined`). Marked only
    /// once `seq_trace` is in use (`seq_tokens_used`), as a message without a
    /// mark resets an absent token to nothing either way.
    pub fn push_back_preserving(&mut self, msg: RawWord, seq_tokens_used: bool) {
        let preserve_causal = self.has_causal_tokens();
        self.push_back_preserving_ext(msg, seq_tokens_used, preserve_causal);
    }

    /// [`Self::push_back_preserving`] with explicit `preserve_causal` flag (set whenever the
    /// receiver already holds an active `CausalToken` or queued causal messages).
    pub fn push_back_preserving_ext(
        &mut self,
        msg: RawWord,
        seq_tokens_used: bool,
        preserve_causal: bool,
    ) {
        let abs_idx = self.entries.len() as u32;
        self.push_back(msg);
        if seq_tokens_used {
            self.side_mut()
                .seq_tokens
                .push((abs_idx, MessageSeqToken::Preserve));
        }
        if preserve_causal {
            self.side_mut()
                .causal_tokens
                .push((abs_idx, MessageCausalToken::Preserve));
        }
    }

    /// Inserts a priority message ahead of normal unread messages (after the queued priority messages).
    pub fn push_priority(&mut self, msg_head: u32, save_cursor: &mut u32, msg: RawWord) {
        self.push_priority_with_seq(msg_head, save_cursor, msg, None);
    }

    pub fn push_priority_with_seq(
        &mut self,
        msg_head: u32,
        save_cursor: &mut u32,
        msg: RawWord,
        seq_tok: Option<DetachedSeqTraceToken>,
    ) {
        self.push_priority_token(
            msg_head,
            save_cursor,
            msg,
            seq_tok.map(MessageSeqToken::Token),
        );
    }

    pub fn push_priority_with_seq_and_causal(
        &mut self,
        msg_head: u32,
        save_cursor: &mut u32,
        msg: RawWord,
        seq_tok: Option<DetachedSeqTraceToken>,
        causal_tok: Option<Box<CausalToken>>,
    ) {
        self.push_priority_token_with_causal(
            msg_head,
            save_cursor,
            msg,
            seq_tok.map(MessageSeqToken::Token),
            causal_tok.map(MessageCausalToken::Token),
        );
    }

    /// [`Self::push_priority_with_seq`] for any [`MessageSeqToken`].
    pub fn push_priority_token(
        &mut self,
        msg_head: u32,
        save_cursor: &mut u32,
        msg: RawWord,
        seq_tok: Option<MessageSeqToken>,
    ) {
        self.push_priority_token_with_causal(msg_head, save_cursor, msg, seq_tok, None);
    }

    /// [`Self::push_priority_token`] also recording an explicit [`MessageCausalToken`] (`Token` or `Preserve`).
    pub fn push_priority_token_with_causal(
        &mut self,
        msg_head: u32,
        save_cursor: &mut u32,
        msg: RawWord,
        seq_tok: Option<MessageSeqToken>,
        causal_tok: Option<MessageCausalToken>,
    ) {
        let mut ins_abs = msg_head as usize;
        let mut seen_prio = 0usize;
        let target_prio = self.prio_count as usize;
        while ins_abs < self.entries.len() && seen_prio < target_prio {
            if self.entries[ins_abs] != MAILBOX_TOMBSTONE {
                seen_prio += 1;
            }
            ins_abs += 1;
        }
        self.entries.insert(ins_abs, msg);
        if msg != MAILBOX_TOMBSTONE {
            self.unread_count = self.unread_count.saturating_add(1);
            self.note_grown();
        }
        if let Some(side) = self.side.as_mut() {
            for (idx, _) in &mut side.seq_tokens {
                if (*idx as usize) >= ins_abs {
                    *idx = idx.saturating_add(1);
                }
            }
            for (idx, _) in &mut side.causal_tokens {
                if (*idx as usize) >= ins_abs {
                    *idx = idx.saturating_add(1);
                }
            }
        }
        if let Some(tok) = seq_tok {
            self.side_mut().seq_tokens.push((ins_abs as u32, tok));
        }
        if let Some(ctok) = causal_tok {
            self.side_mut().causal_tokens.push((ins_abs as u32, ctok));
        }
        self.prio_count += 1;
        for m in self.active_markers_mut() {
            if (m.abs_idx as usize) >= ins_abs {
                m.abs_idx = m.abs_idx.saturating_add(1);
            }
        }
        let inserted_rel = (ins_abs - (msg_head as usize)) as u32;
        if *save_cursor > inserted_rel {
            *save_cursor = inserted_rel;
        }
    }

    /// Scans unread messages in FIFO order for the first entry matching `pred`.
    ///
    /// On match, removes that entry with its causal/seq tokens and resets `*save_cursor = 0`.
    /// On miss, sets `*save_cursor` to the unread tail so `SchedulerShard`'s `WaitingRecv`
    /// park sleeps without spinning until a new message arrives.
    pub fn pop_matching_with_causal(
        &mut self,
        msg_head: &mut u32,
        save_cursor: &mut u32,
        mut pred: impl FnMut(RawWord) -> bool,
    ) -> Option<(RawWord, MessageCausalToken)> {
        if self.unread_count == 0 {
            self.prio_count = 0;
            *msg_head = self.entries.len() as u32;
            *save_cursor = 0;
            self.reclaim_if_drained(msg_head);
            return None;
        }
        let mut h = *msg_head as usize;
        while self.entries.get(h) == Some(&MAILBOX_TOMBSTONE) {
            h += 1;
        }
        *msg_head = h as u32;
        for abs in h..self.entries.len() {
            let w = self.entries[abs];
            if w != MAILBOX_TOMBSTONE && pred(w) {
                let mut rel = (abs - h) as u32;
                let (_, ctok) = self.remove_at_cursor_with_seq_and_causal(msg_head, &mut rel);
                *save_cursor = 0;
                return Some((w, ctok));
            }
        }
        *save_cursor = (self.entries.len() as u32).saturating_sub(*msg_head);
        None
    }

    /// Returns whether any unread mailbox message satisfies `pred`.
    pub fn has_matching(&self, msg_head: u32, mut pred: impl FnMut(RawWord) -> bool) -> bool {
        if self.unread_count == 0 {
            return false;
        }
        self.entries
            .get(msg_head as usize..)
            .into_iter()
            .flatten()
            .any(|&w| w != MAILBOX_TOMBSTONE && pred(w))
    }

    #[inline(always)]
    pub fn unread_len(&self, _msg_head: u32) -> usize {
        self.unread_count as usize
    }

    #[inline(always)]
    pub fn has_unread(&self, _msg_head: u32) -> bool {
        self.unread_count != 0
    }

    #[inline(always)]
    pub fn pop_front(&mut self, msg_head: &mut u32, save_cursor: &mut u32) -> Option<RawWord> {
        self.take_front(msg_head, save_cursor).map(|(w, _)| w)
    }

    /// Removes the oldest unread message with the side tokens queued for it,
    /// returning the message and its causal token. Every front pop goes through
    /// here, so no token outlives its message.
    #[inline(always)]
    fn take_front(
        &mut self,
        msg_head: &mut u32,
        save_cursor: &mut u32,
    ) -> Option<(RawWord, MessageCausalToken)> {
        if self.unread_count != 0 {
            let mut idx = *msg_head as usize;
            while let Some(&w) = self.entries.get(idx) {
                let abs = idx as u32;
                idx += 1;
                if w != MAILBOX_TOMBSTONE {
                    let ctok = if self.side.is_some() {
                        let _ = self.take_seq_token_at(abs);
                        self.take_causal_token_at(abs)
                    } else {
                        MessageCausalToken::Reset
                    };
                    self.unread_count = self.unread_count.saturating_sub(1);
                    self.prio_count = self.prio_count.saturating_sub(1);
                    self.note_shrunk();
                    *msg_head = idx as u32;
                    *save_cursor = 0;
                    self.reclaim_if_drained(msg_head);
                    return Some((w, ctok));
                }
            }
        }
        self.unread_count = 0;
        self.prio_count = 0;
        *msg_head = self.entries.len() as u32;
        self.reclaim_if_drained(msg_head);
        None
    }

    #[inline(always)]
    pub fn recv_mark(&mut self, slot: usize) {
        let abs_idx = self.entries.len() as u32;
        self.markers_mut()[slot & 3] = RecvMarkerSlot {
            abs_idx,
            flags_and_hi: MARKER_ACTIVE_BIT,
            ref_id: 0,
        };
    }

    #[inline(always)]
    pub fn recv_set(&self, slot: usize, msg_head: u32, save_cursor: &mut u32) {
        let m = self.markers()[slot & 3];
        if m.active() {
            *save_cursor = m.abs_idx.saturating_sub(msg_head);
        }
    }

    /// OTP 29 `recv_marker_reserve`: allocates one of the 4 marker slots at current tail.
    #[inline]
    pub fn reserve_marker(&mut self) -> usize {
        let abs_idx = self.entries.len() as u32;
        let markers = self.markers_mut();
        let slot = markers.iter().position(|m| !m.active()).unwrap_or(0);
        markers[slot] = RecvMarkerSlot {
            abs_idx,
            flags_and_hi: MARKER_ACTIVE_BIT,
            ref_id: 0,
        };
        slot
    }

    /// OTP 29 `recv_marker_bind`: associates `ref_parts` `(payload, word1)` with a reserved marker slot.
    #[inline]
    pub fn bind_marker(&mut self, slot: usize, ref_parts: (u32, u64)) {
        if let Some(m) = self
            .markers
            .as_deref_mut()
            .map(|markers| &mut markers[slot & 3])
            && m.active()
        {
            m.flags_and_hi =
                MARKER_ACTIVE_BIT | MARKER_BOUND_BIT | (ref_parts.0 & MARKER_REF_HI_MASK);
            m.ref_id = ref_parts.1;
        }
    }

    /// The marker bound to exactly `ref_parts`, if any.
    fn marker_bound_to(&mut self, ref_parts: (u32, u64)) -> Option<&mut RecvMarkerSlot> {
        let target = (ref_parts.0 & MARKER_REF_HI_MASK, ref_parts.1);
        self.active_markers_mut()
            .find(|m| m.bound() && m.ref_parts() == target)
    }

    /// OTP 29 `recv_marker_use`: jumps `save_cursor` directly to `ref_parts`'s reserved position
    /// (unless priority messages are queued ahead of it!). A reference no marker is bound to
    /// leaves the cursor alone.
    #[inline]
    pub fn use_marker_by_ref(
        &mut self,
        ref_parts: (u32, u64),
        msg_head: u32,
        save_cursor: &mut u32,
    ) {
        if self.prio_count > 0 {
            *save_cursor = 0;
            return;
        }
        if let Some(m) = self.marker_bound_to(ref_parts) {
            *save_cursor = m.abs_idx.saturating_sub(msg_head);
        }
    }

    /// OTP 29 `recv_marker_clear`: releases `ref_parts`'s marker slot. A reference no marker is
    /// bound to leaves every slot alone.
    #[inline]
    pub fn clear_marker_by_ref(&mut self, ref_parts: (u32, u64), msg_head: &mut u32) {
        if let Some(m) = self.marker_bound_to(ref_parts) {
            m.set_active(false);
        }
        self.reclaim_if_drained(msg_head);
    }

    #[inline(always)]
    pub fn peek_at_cursor(&self, msg_head: u32, save_cursor: &mut u32) -> Option<RawWord> {
        let head = msg_head as usize;
        let mut cur = *save_cursor as usize;
        while let Some(&w) = self.entries.get(head + cur) {
            if w != MAILBOX_TOMBSTONE {
                *save_cursor = cur as u32;
                return Some(w);
            }
            cur += 1;
        }
        *save_cursor = cur as u32;
        None
    }

    #[inline(always)]
    pub fn remove_at_cursor(&mut self, msg_head: &mut u32, save_cursor: &mut u32) {
        let _ = self.remove_at_cursor_with_seq(msg_head, save_cursor);
    }

    #[inline]
    pub fn pop_front_with_causal(
        &mut self,
        msg_head: &mut u32,
        save_cursor: &mut u32,
    ) -> Option<(RawWord, MessageCausalToken)> {
        self.take_front(msg_head, save_cursor)
    }

    #[inline]
    pub fn remove_at_cursor_with_seq(
        &mut self,
        msg_head: &mut u32,
        save_cursor: &mut u32,
    ) -> Option<MessageSeqToken> {
        self.remove_at_cursor_with_seq_and_causal(msg_head, save_cursor)
            .0
    }

    #[inline]
    pub fn remove_at_cursor_with_seq_and_causal(
        &mut self,
        msg_head: &mut u32,
        save_cursor: &mut u32,
    ) -> (Option<MessageSeqToken>, MessageCausalToken) {
        let abs = (*msg_head as usize) + (*save_cursor as usize);
        let Some(slot) = self
            .entries
            .get_mut(abs)
            .filter(|slot| **slot != MAILBOX_TOMBSTONE)
        else {
            return (None, MessageCausalToken::Reset);
        };
        *slot = MAILBOX_TOMBSTONE;
        let arrived_seq = self.take_seq_token_at(abs as u32);
        let arrived_causal = self.take_causal_token_at(abs as u32);
        if self.prio_count > 0 {
            let non_tomb_before = self
                .entries
                .get(*msg_head as usize..abs)
                .map_or(0, |s| s.iter().filter(|&&w| w != MAILBOX_TOMBSTONE).count());
            if non_tomb_before < self.prio_count as usize {
                self.prio_count -= 1;
            }
        }
        self.unread_count = self.unread_count.saturating_sub(1);
        self.note_shrunk();
        if *save_cursor == 0 {
            let mut h = (*msg_head as usize) + 1;
            while self.entries.get(h) == Some(&MAILBOX_TOMBSTONE) {
                h += 1;
            }
            *msg_head = h as u32;
        }
        let head_idx = *msg_head as usize;
        if self.entries.last() == Some(&MAILBOX_TOMBSTONE) {
            while self.entries.len() > head_idx && self.entries.last() == Some(&MAILBOX_TOMBSTONE) {
                self.entries.pop();
            }
            let new_len = self.entries.len() as u32;
            for m in self.active_markers_mut() {
                m.abs_idx = m.abs_idx.min(new_len);
            }
        }
        self.reclaim_if_drained(msg_head);
        *save_cursor = 0;
        (arrived_seq, arrived_causal)
    }

    #[inline]
    fn take_seq_token_at(&mut self, abs_idx: u32) -> Option<MessageSeqToken> {
        let vec = self.seq_tokens_mut()?;
        let pos = vec.iter().position(|(idx, _)| *idx == abs_idx)?;
        Some(vec.swap_remove(pos).1)
    }

    #[inline]
    fn take_causal_token_at(&mut self, abs_idx: u32) -> MessageCausalToken {
        let Some(side) = self.side.as_mut() else {
            return MessageCausalToken::Reset;
        };
        let Some(pos) = side
            .causal_tokens
            .iter()
            .position(|(idx, _)| *idx == abs_idx)
        else {
            return MessageCausalToken::Reset;
        };
        side.causal_tokens.swap_remove(pos).1
    }

    #[inline(always)]
    fn reclaim_if_drained(&mut self, msg_head: &mut u32) {
        let head_usize = *msg_head as usize;
        if (self.unread_count == 0 || head_usize >= self.entries.len()) && !self.has_active_marker()
        {
            self.entries.clear();
            if let Some(side) = self.side.as_mut() {
                side.seq_tokens.clear();
                side.causal_tokens.clear();
            }
            *msg_head = 0;
            self.unread_count = 0;
            self.prio_count = 0;
        } else if head_usize >= 1024 && head_usize >= self.entries.len() / 2 {
            let drained = *msg_head;
            let new_len = self.entries.len() - head_usize;
            self.entries.copy_within(head_usize.., 0);
            self.entries.truncate(new_len);
            for m in self.active_markers_mut() {
                m.abs_idx = m.abs_idx.saturating_sub(drained);
            }
            if let Some(side) = self.side.as_mut() {
                // Tokens of consumed messages are gone already; any left below
                // the head would otherwise land on the new front message.
                side.seq_tokens.retain_mut(|(idx, _)| {
                    *idx = idx.wrapping_sub(drained);
                    *idx < new_len as u32
                });
                side.causal_tokens.retain_mut(|(idx, _)| {
                    *idx = idx.wrapping_sub(drained);
                    *idx < new_len as u32
                });
            }
            *msg_head = 0;
        }
    }

    /// Visits every live mailbox root in place without allocating a temporary `Vec`.
    #[inline]
    pub fn visit_live_roots_mut(&mut self, msg_head: u32, visit: &mut dyn FnMut(&mut RawWord)) {
        if let Some(tail) = self.entries.get_mut(msg_head as usize..) {
            for slot in tail {
                if *slot != MAILBOX_TOMBSTONE {
                    visit(slot);
                }
            }
        }
        if let Some(side) = self.side.as_deref_mut() {
            for slot in &mut side.self_sends {
                visit(slot);
            }
        }
    }

    pub fn push_live_roots(&self, msg_head: u32, out: &mut Vec<RawWord>) {
        if let Some(tail) = self.entries.get(msg_head as usize..) {
            for &w in tail {
                if w != MAILBOX_TOMBSTONE {
                    out.push(w);
                }
            }
        }
        if let Some(side) = self.side.as_deref() {
            out.extend(side.self_sends.iter().copied());
        }
    }

    pub fn write_back_live_roots(&mut self, msg_head: u32, relocated: &[RawWord]) {
        let mut r_idx = 0;
        if let Some(tail) = self.entries.get_mut(msg_head as usize..) {
            for slot in tail {
                if *slot != MAILBOX_TOMBSTONE {
                    *slot = relocated[r_idx];
                    r_idx += 1;
                }
            }
        }
        for slot in self
            .side
            .iter_mut()
            .flat_map(|side| side.self_sends.iter_mut())
        {
            *slot = relocated[r_idx];
            r_idx += 1;
        }
    }
}

// ============================================================================
// Exact 128 B `ActorHot` + `<= 512 B` `ActorColdExec` Split
// ============================================================================

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum ActorStatus {
    Runnable = 0,
    WaitingRecv = 1,
    WaitingTimer = 2,
    Completed = 3,
    Faulted = 4,
    /// Held by `erlang:suspend_process/1,2`; the status it left is kept in
    /// [`ColdSuspendedState::suspend_prior_status`] until the last suspender resumes it.
    Suspended = 5,
    /// Parked in a native activation with no active `RecvDemand` on `Actor::mailbox`;
    /// arriving mailbox messages stay queued without waking the actor.
    WaitingNative = 6,
}

const _: () = assert!(core::mem::size_of::<ActorStatus>() == 1);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum HomeTag {
    Beam = 0,
    RustAsync = 1,
    RustService = 2,
    RustFiber = 3,
    RustThread = 4,
}

#[derive(Clone, Copy, Debug)]
pub struct OutboundMsg {
    pub from_pid: RawWord,
    pub target_pid: RawWord,
    pub payload: RawWord,
}

/// One session's flags and tracer that a spawned child starts with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InheritedTracer {
    /// `None` for the legacy `erlang:trace/3` session.
    pub session: Option<i64>,
    pub flags: u32,
    pub tracer: RawWord,
}

/// The tracers a child spawned now inherits from its parent's `cold` state, as
/// `erl_create_process` (erl_process.c) copies them: every session whose flags
/// include `set_on_spawn` or `set_on_first_spawn`, or, for a linked spawn,
/// `set_on_link` or `set_on_first_link`. A "first" flag is spent: the parent and
/// the child both lose that pair of flags.
///
/// The parent's flags are spent here, when the tracers are collected; installing
/// them on the child is the separate [`apply_inherited_trace`]. A caller whose
/// spawn then fails has still spent them, so call this only once the child will
/// be created.
pub fn take_spawn_trace(cold: &mut ColdSuspendedState, linked: bool) -> Vec<InheritedTracer> {
    use actor_trace_flags::{
        TF_SET_ON_FIRST_LINK, TF_SET_ON_FIRST_SPAWN, TF_SET_ON_LINK, TF_SET_ON_SPAWN,
    };
    let inherit = |flags: &mut u32| -> Option<u32> {
        let on_spawn = *flags & (TF_SET_ON_SPAWN | TF_SET_ON_FIRST_SPAWN) != 0;
        let on_link = linked && *flags & (TF_SET_ON_LINK | TF_SET_ON_FIRST_LINK) != 0;
        if !on_spawn && !on_link {
            return None;
        }
        let mut child = *flags;
        if *flags & TF_SET_ON_FIRST_SPAWN != 0 {
            child &= !(TF_SET_ON_FIRST_SPAWN | TF_SET_ON_SPAWN);
            *flags &= !(TF_SET_ON_FIRST_SPAWN | TF_SET_ON_SPAWN);
        }
        if linked && *flags & TF_SET_ON_FIRST_LINK != 0 {
            child &= !(TF_SET_ON_FIRST_LINK | TF_SET_ON_LINK);
            *flags &= !(TF_SET_ON_FIRST_LINK | TF_SET_ON_LINK);
        }
        Some(child)
    };
    let mut out = Vec::new();
    if let Some(tracer) = cold.tracer_pid
        && let Some(flags) = inherit(&mut cold.trace_flags)
    {
        out.push(InheritedTracer {
            session: None,
            flags,
            tracer,
        });
    }
    for t in cold.session_tracers.iter_mut() {
        if let Some(flags) = inherit(&mut t.flags) {
            out.push(InheritedTracer {
                session: Some(t.session),
                flags,
                tracer: t.tracer,
            });
        }
    }
    out
}

/// The tracers a process inherits when this one links to it with `link/1`
/// (`sig_enqueue_trace`, erl_proc_sig_queue.c): every session whose flags
/// include `set_on_link` or `set_on_first_link` passes on all its flags. A
/// `set_on_first_link` is spent: neither process keeps that pair of flags.
///
/// As with [`take_spawn_trace`], this process's flags are spent at collection;
/// the caller publishes the returned tracers to the target afterwards.
pub fn take_link_trace(cold: &mut ColdSuspendedState) -> Vec<InheritedTracer> {
    use actor_trace_flags::{TF_SET_ON_FIRST_LINK, TF_SET_ON_LINK};
    let inherit = |flags: &mut u32| -> Option<u32> {
        if *flags & (TF_SET_ON_LINK | TF_SET_ON_FIRST_LINK) == 0 {
            return None;
        }
        let mut passed = *flags;
        if *flags & TF_SET_ON_FIRST_LINK != 0 {
            passed &= !(TF_SET_ON_FIRST_LINK | TF_SET_ON_LINK);
            *flags &= !(TF_SET_ON_FIRST_LINK | TF_SET_ON_LINK);
        }
        Some(passed)
    };
    let mut out = Vec::new();
    if let Some(tracer) = cold.tracer_pid
        && let Some(flags) = inherit(&mut cold.trace_flags)
    {
        out.push(InheritedTracer {
            session: None,
            flags,
            tracer,
        });
    }
    for t in cold.session_tracers.iter_mut() {
        if let Some(flags) = inherit(&mut t.flags) {
            out.push(InheritedTracer {
                session: Some(t.session),
                flags,
                tracer: t.tracer,
            });
        }
    }
    out
}

/// Starts a freshly spawned process with the tracers it inherited.
pub fn apply_inherited_trace(
    gates: &mut u32,
    cold: &mut ColdSuspendedState,
    trace: &[InheritedTracer],
) {
    for t in trace {
        apply_trace_flags(
            gates,
            cold,
            t.session,
            true,
            t.flags,
            Some(t.tracer),
            t.tracer,
        );
    }
}

/// A `gc_{minor,major}_{start,end}` trace event a collection recorded: the
/// tracer, its flags, the event tag atom, and the `Info` values in the order the
/// tracing code lists their keys.
#[derive(Clone, Copy, Debug)]
pub struct PendingGcTrace {
    pub tracer: RawWord,
    pub tag: u32,
    pub info: [u64; 12],
    /// The scheduler a `scheduler_id` tracer is told, read with the stamp.
    pub scheduler: Option<u32>,
    /// Read when the collection reported it, so a later message keeps its place
    /// among the process's other trace events.
    pub stamp: Option<TraceStamp>,
}

/// A monitor held by the observing process.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OriginMonitor {
    pub monitor_ref: u64,
    /// The monitored pid or port, a socket monitor's sentinel, or `NIL` for a
    /// remote target.
    pub target: RawWord,
    /// The registered name the monitor was created with, `0` when it was created
    /// by identifier. A named monitor reports `{Name, Node}` in its `DOWN` and in
    /// `process_info(_, monitors)`.
    pub name: u32,
}

impl OriginMonitor {
    #[inline]
    pub const fn by_id(monitor_ref: u64, target: RawWord) -> Self {
        Self {
            monitor_ref,
            target,
            name: 0,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct MonitorEntry {
    pub monitor_ref: u64,
    pub observer_pid: RawWord,
    /// `0` for PID-targeted monitors; non-zero atom index for name-targeted monitors
    /// (`{'DOWN', Ref, process, {NameAtom, LocalNodeAtom}, Reason}`).
    pub named_target_atom: u32,
}

impl MonitorEntry {
    #[inline(always)]
    pub const fn pid(monitor_ref: u64, observer_pid: RawWord) -> Self {
        Self {
            monitor_ref,
            observer_pid,
            named_target_atom: 0,
        }
    }

    #[inline(always)]
    pub const fn named(monitor_ref: u64, observer_pid: RawWord, named_target_atom: u32) -> Self {
        Self {
            monitor_ref,
            observer_pid,
            named_target_atom,
        }
    }
}

/// Per-process `erlang:trace/3` flag bits stored in `ColdSuspendedState.trace_flags`.
pub mod actor_trace_flags {
    pub const TF_CALL: u32 = 1 << 0;
    pub const TF_PROCS: u32 = 1 << 1;
    pub const TF_SEND: u32 = 1 << 2;
    pub const TF_RECEIVE: u32 = 1 << 3;
    pub const TF_GARBAGE_COLLECTION: u32 = 1 << 4;
    pub const TF_RUNNING: u32 = 1 << 5;
    /// `set_on_spawn`: every child this process spawns inherits its flags.
    pub const TF_SET_ON_SPAWN: u32 = 1 << 6;
    pub const TF_TS_NOW: u32 = 1 << 7;
    pub const TF_TS_MONO: u32 = 1 << 8;
    pub const TF_TS_STRICT: u32 = 1 << 9;
    /// `return_to`: report where a `local`-pattern traced call returns to.
    pub const TF_RETURN_TO: u32 = 1 << 10;
    /// `arity`: a `call` event names `{M, F, Arity}` instead of `{M, F, Args}`.
    pub const TF_ARITY: u32 = 1 << 11;
    /// `set_on_first_spawn`: the next child inherits the flags, then this
    /// process and that child drop both spawn-inheritance flags.
    pub const TF_SET_ON_FIRST_SPAWN: u32 = 1 << 12;
    /// `set_on_link`: a child spawned linked inherits the flags.
    pub const TF_SET_ON_LINK: u32 = 1 << 13;
    /// `set_on_first_link`: as `set_on_link`, once.
    pub const TF_SET_ON_FIRST_LINK: u32 = 1 << 14;
    /// `exiting`: `in_exiting`, `out_exiting` and `out_exited` events.
    pub const TF_EXITING: u32 = 1 << 15;
    /// `running_procs`: `in` and `out` events, as `running`.
    pub const TF_RUNNING_PROCS: u32 = 1 << 16;
    /// `silent`: a process's trace messages are suppressed (`F_TRACE_SILENT`); a
    /// match spec still runs and may clear it. It produces no events, though like
    /// every other flag it keeps the process's tracer while set.
    pub const TF_SILENT: u32 = 1 << 17;
    /// `scheduler_id`: each trace message carries the scheduler that made it.
    pub const TF_SCHED_NO: u32 = 1 << 18;
    /// The flags behind a process's `in` and `out` events.
    pub const TF_SCHED_MASK: u32 = TF_RUNNING | TF_RUNNING_PROCS;
    /// The four spawn- and link-inheritance flags.
    pub const TF_INHERIT_MASK: u32 =
        TF_SET_ON_SPAWN | TF_SET_ON_FIRST_SPAWN | TF_SET_ON_LINK | TF_SET_ON_FIRST_LINK;
    pub const TF_TS_MASK: u32 = TF_TS_NOW | TF_TS_MONO | TF_TS_STRICT;
    /// The flags that produce trace events.
    pub const TF_ACTIVE_MASK: u32 = TF_CALL
        | TF_PROCS
        | TF_SEND
        | TF_RECEIVE
        | TF_GARBAGE_COLLECTION
        | TF_RUNNING
        | TF_EXITING
        | TF_RUNNING_PROCS;
    /// Every flag one session's entry on a process can hold, which destroying
    /// the session clears.
    pub const TF_SESSION_MASK: u32 = u32::MAX;
}

/// OTP `seq_trace` token flag bits (`erlang:seq_trace/2`).
pub mod seq_trace_flags {
    pub const SEQ_SEND: u8 = 1;
    pub const SEQ_RECEIVE: u8 = 2;
    pub const SEQ_PRINT: u8 = 4;
    pub const SEQ_TIMESTAMP: u8 = 8;
    pub const SEQ_STRICT_MON_TS: u8 = 16;
    pub const SEQ_MON_TS: u8 = 32;
}

/// Work armed for the return from the function entered at `call_depth`: a
/// return trace frame or a profile's call-accounting frame in OTP.
#[derive(Clone, Copy, Debug)]
pub struct ReturnTraceHook {
    /// The session whose breakpoint armed the hook (`None` for legacy).
    pub session: Option<i64>,
    pub call_depth: u32,
    pub action: ReturnHookAction,
}

/// What a [`ReturnTraceHook`] does when its function returns.
#[derive(Clone, Copy, Debug)]
pub enum ReturnHookAction {
    /// A call or meta trace's `return_from`, `return_to` or `exception_from`.
    Trace(ReturnTrace),
    /// The `call_time` and `call_memory` profiles charge the returning
    /// function, then resume charging `resume` (`erts_call_trace_return`,
    /// beam_bp.c). An exception drops it without charging.
    Profile {
        time: bool,
        memory: bool,
        resume: Option<(u32, u32, u8)>,
    },
}

/// The trace events a returning function owes.
#[derive(Clone, Copy, Debug)]
pub struct ReturnTrace {
    pub mod_atom: u32,
    pub fun_atom: u32,
    pub arity: u8,
    pub exception_trace: bool,
    /// Emit `return_from` (the match spec's `return_trace`).
    pub return_from: bool,
    /// Emit `return_to` (process flag `return_to` on a `local` pattern).
    pub return_to: bool,
    /// A meta trace's tracer, which takes the events with the fixed meta flags
    /// `call` and `timestamp` instead of the process's (`erts_trace_return`).
    pub meta_tracer: Option<RawWord>,
}

/// The function a session's `call_time` or `call_memory` profile charges this
/// process's time or allocation to, and the clock or allocation count when it
/// began (`process_breakpoint_trace_t`, beam_bp.c).
#[derive(Clone, Copy, Debug)]
pub struct ProfileCursor {
    pub session: Option<i64>,
    pub current: Option<(u32, u32, u8)>,
    pub mark: u64,
}

/// Resident `seq_trace` token on an `Actor`. `label` and `sender` are heap terms
/// (a sender may be a boxed external pid), so both are rooted across minor and
/// major GC.
#[derive(Clone, Copy, Debug)]
pub struct ActorSeqToken {
    pub flags: u8,
    pub label: RawWord,
    pub serial: u64,
    pub sender: RawWord,
    pub lastcnt: u64,
}

/// What a queued message does to the receiver's sequential trace token when
/// it is received (`ERL_MESSAGE_TOKEN`); a message without one resets it.
#[derive(Clone, Debug)]
pub enum MessageSeqToken {
    /// The sender's token, which the receiver takes.
    Token(DetachedSeqTraceToken),
    /// A system message, which leaves the token as it is (`am_undefined`).
    Preserve,
}

/// What a queued message does to the receiver's 64-bit [`observability::CausalToken`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MessageCausalToken {
    /// Ordinary untraced message: clears the receiver's active `CausalToken`.
    Reset,
    /// System signal (`DOWN`, timer): leaves the receiver's `CausalToken` unchanged.
    Preserve,
    /// Armed message: transfers `Box<CausalToken>` to the receiver.
    Token(Box<observability::CausalToken>),
}

/// Heap-independent `seq_trace` token carried across MPSC `SignalEnvelope`s and `MailboxQueue`.
#[derive(Clone, Debug)]
pub struct DetachedSeqTraceToken {
    pub flags: u8,
    pub label: DetachedTerm,
    pub serial: u64,
    /// The last sender: a local pid, or a remote one when the token arrived over
    /// distribution.
    pub sender: DetachedTerm,
    pub lastcnt: u64,
    pub reset_epoch: u64,
}

/// A dynamic trace session's flags and tracer on one process (OTP's `ErtsTracerRef`).
/// The legacy session keeps its state in `ColdSuspendedState::{trace_flags, tracer_pid}`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SessionTracer {
    pub session: i64,
    pub flags: u32,
    pub tracer: RawWord,
    /// When the entry was made, among the process's tracer entries
    /// ([`ColdSuspendedState::tracer_entries_made`]).
    pub made: u32,
}

/// Updates one session's flags and tracer on a process — the legacy session for
/// `session == None` — and synchronizes `actor.hot.gates` with the union of every
/// session. `JIT_EXCLUDE` also reflects debugger gates and saved calls.
pub fn apply_trace_flags(
    gates: &mut u32,
    cold: &mut ColdSuspendedState,
    session: Option<i64>,
    how: bool,
    mask: u32,
    explicit_tracer: Option<RawWord>,
    default_tracer: RawWord,
) {
    match session {
        None => {
            let mut tracer = cold.tracer_pid;
            update_trace_entry(
                &mut cold.trace_flags,
                &mut tracer,
                how,
                mask,
                explicit_tracer,
                default_tracer,
            );
            if cold.tracer_pid.is_none() && tracer.is_some() {
                cold.tracer_entries_made = cold.tracer_entries_made.wrapping_add(1);
                cold.legacy_tracer_made = cold.tracer_entries_made;
            }
            cold.tracer_pid = tracer;
        }
        Some(id) => {
            let pos = cold.session_tracers.iter().position(|t| t.session == id);
            let (mut flags, mut tracer) = pos.map_or((0, None), |i| {
                (
                    cold.session_tracers[i].flags,
                    Some(cold.session_tracers[i].tracer),
                )
            });
            update_trace_entry(
                &mut flags,
                &mut tracer,
                how,
                mask,
                explicit_tracer,
                default_tracer,
            );
            match (pos, tracer) {
                (Some(i), Some(tracer)) => {
                    let entry = &mut cold.session_tracers[i];
                    entry.flags = flags;
                    entry.tracer = tracer;
                }
                (Some(i), None) => {
                    cold.session_tracers.remove(i);
                }
                (None, Some(tracer)) => {
                    cold.tracer_entries_made = cold.tracer_entries_made.wrapping_add(1);
                    let made = cold.tracer_entries_made;
                    cold.session_tracers.insert(
                        0,
                        SessionTracer {
                            session: id,
                            flags,
                            tracer,
                            made,
                        },
                    );
                }
                (None, None) => {}
            }
        }
    }

    refresh_trace_gates(gates, cold);
}

/// Sets the trace gates of `gates` from the union of every session's flags on
/// the process, none while it is `sensitive` (`erts_sum_all_trace_flags`).
pub fn refresh_trace_gates(gates: &mut u32, cold: &ColdSuspendedState) {
    let all_flags = if cold.sensitive {
        0
    } else {
        cold.session_tracers
            .iter()
            .fold(cold.trace_flags, |acc, t| acc | t.flags)
    };
    let mut g = *gates
        & !(gate_bits::TRACE_CALLS
            | gate_bits::TRACE_PROCS
            | gate_bits::TRACE_SEND_RECV
            | gate_bits::TRACE_RUNNING
            | gate_bits::JIT_EXCLUDE);
    if (all_flags & actor_trace_flags::TF_CALL) != 0 {
        g |= gate_bits::TRACE_CALLS;
    }
    if (all_flags & actor_trace_flags::TF_PROCS) != 0 {
        g |= gate_bits::TRACE_PROCS;
    }
    if (all_flags & (actor_trace_flags::TF_SEND | actor_trace_flags::TF_RECEIVE)) != 0 {
        g |= gate_bits::TRACE_SEND_RECV;
    }
    if (all_flags & (actor_trace_flags::TF_SCHED_MASK | actor_trace_flags::TF_EXITING)) != 0 {
        g |= gate_bits::TRACE_RUNNING;
    }
    if (g & gate_bits::INTERP_REQUIRED_MASK) != 0 || cold.save_calls > 0 {
        g |= gate_bits::JIT_EXCLUDE;
    }
    *gates = g;
}

fn update_trace_entry(
    flags: &mut u32,
    tracer: &mut Option<RawWord>,
    how: bool,
    mask: u32,
    explicit_tracer: Option<RawWord>,
    default_tracer: RawWord,
) {
    if how {
        *flags |= mask;
        if let Some(tr) = explicit_tracer {
            *tracer = Some(tr);
        } else if tracer.is_none() {
            *tracer = Some(default_tracer);
        }
    } else {
        // A process keeps its tracer while any flag is left, modifiers such as
        // `timestamp` or `silent` included (`TRACEE_FLAGS`, erl_bif_trace.c).
        *flags &= !mask;
        if *flags == 0 {
            *tracer = None;
        }
    }
}

/// Every session tracing `cold` for `bit`, legacy first, as `(session, flags, tracer)`.
pub fn tracers_with(
    cold: &ColdSuspendedState,
    bit: u32,
) -> impl Iterator<Item = (Option<i64>, u32, RawWord)> + '_ {
    // A sensitive process makes no trace message (`ERTS_IS_P_TRACED_FL` reads
    // only `F_SENSITIVE`).
    tracer_entries(cold, bit).filter(|_| !cold.sensitive)
}

/// Every tracer entry with a flag of `bit`, sensitive or not, as
/// `trace:session_info/1` lists them.
pub fn tracer_entries(
    cold: &ColdSuspendedState,
    bit: u32,
) -> impl Iterator<Item = (Option<i64>, u32, RawWord)> + '_ {
    // Newest entry first, the legacy session's in its place among them.
    let legacy = cold
        .tracer_pid
        .filter(|_| (cold.trace_flags & bit) != 0)
        .map(|tr| (None, cold.trace_flags, tr));
    let newer = cold
        .session_tracers
        .iter()
        .take_while(|t| t.made > cold.legacy_tracer_made)
        .count();
    let sessions = |range: core::ops::Range<usize>| {
        cold.session_tracers[range]
            .iter()
            .filter(move |t| (t.flags & bit) != 0)
            .map(|t| (Some(t.session), t.flags, t.tracer))
    };
    sessions(0..newer)
        .chain(legacy)
        .chain(sessions(newer..cold.session_tracers.len()))
}

/// The timestamp a `trace_ts` message carries (`timestamp`, `monotonic_timestamp`,
/// `strict_monotonic_timestamp`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TraceTs {
    Now,
    Monotonic,
    StrictMonotonic,
}

/// Builds a trace timestamp of `kind` on `owner`'s young heap, as OTP's
/// `write_timestamp` (`erl_trace.c`): `erlang:now/0`'s strictly increasing
/// `{MegaSecs, Secs, MicroSecs}`, `erlang:monotonic_time(nanosecond)`, or that
/// time paired with the next `erlang:unique_integer([monotonic])`.
pub fn alloc_trace_ts(owner: &mut RegionOwner, kind: TraceTs) -> RawWord {
    TraceStamp::take(kind).alloc(owner)
}

/// A trace timestamp read when its event happened, for an event whose message
/// is built later.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TraceStamp {
    /// `erlang:now/0` in microseconds.
    Now(i64),
    /// `erlang:monotonic_time(nanosecond)`.
    Monotonic(i64),
    /// The monotonic time and the `erlang:unique_integer([monotonic])` drawn
    /// with it.
    StrictMonotonic(i64, i64),
}

impl TraceStamp {
    /// Reads the clocks for a timestamp of `kind`.
    #[must_use]
    pub fn take(kind: TraceTs) -> Self {
        use dreamvm_core_heap::clock;
        let monotonic_ns = clock::monotonic_time_ns;
        match kind {
            TraceTs::Now => Self::Now(clock::erlang_now_us()),
            TraceTs::Monotonic => Self::Monotonic(monotonic_ns()),
            TraceTs::StrictMonotonic => {
                Self::StrictMonotonic(monotonic_ns(), clock::next_monotonic_unique())
            }
        }
    }

    /// The timestamp a sequential trace token's flags ask for, read now: the
    /// first of `timestamp`, `strict_monotonic_timestamp` and
    /// `monotonic_timestamp` that is set, the order OTP's tracer options pick
    /// one in (`erl_trace.c`).
    #[must_use]
    pub fn for_seq_token(token_flags: u8) -> Option<Self> {
        use seq_trace_flags::{SEQ_MON_TS, SEQ_STRICT_MON_TS, SEQ_TIMESTAMP};
        let kind = if token_flags & SEQ_TIMESTAMP != 0 {
            TraceTs::Now
        } else if token_flags & SEQ_STRICT_MON_TS != 0 {
            TraceTs::StrictMonotonic
        } else if token_flags & SEQ_MON_TS != 0 {
            TraceTs::Monotonic
        } else {
            return None;
        };
        Some(Self::take(kind))
    }

    /// The timestamp term on `owner`'s young heap.
    pub fn alloc(self, owner: &mut RegionOwner) -> RawWord {
        use dreamvm_core_word::{SPACE_YOUNG, TAG_BOXED, TAG_TUPLE};
        fn alloc_i64(owner: &mut RegionOwner, val: i64) -> RawWord {
            if let Some(w) = RawWord::try_from_i64(val) {
                return w;
            }
            owner.reserve_young(2);
            let idx = owner.young_top;
            owner.young[idx] = RawWord::big_int_header(val < 0, 1);
            owner.young[idx + 1] = RawWord(val.unsigned_abs());
            owner.young_top = idx + 2;
            RawWord::direct(TAG_BOXED, SPACE_YOUNG, idx)
        }
        fn alloc_tuple(owner: &mut RegionOwner, elems: &[RawWord]) -> RawWord {
            owner.reserve_young(1 + elems.len());
            let idx = owner.young_top;
            owner.young[idx] = RawWord::tuple_header(elems.len());
            owner.young[idx + 1..=idx + elems.len()].copy_from_slice(elems);
            owner.young_top = idx + 1 + elems.len();
            RawWord::direct(TAG_TUPLE, SPACE_YOUNG, idx)
        }
        match self {
            Self::Monotonic(ns) => alloc_i64(owner, ns),
            Self::Now(us) => {
                let elems = [
                    alloc_i64(owner, us / 1_000_000_000_000),
                    alloc_i64(owner, us / 1_000_000 % 1_000_000),
                    alloc_i64(owner, us % 1_000_000),
                ];
                alloc_tuple(owner, &elems)
            }
            Self::StrictMonotonic(ns, unique) => {
                let elems = [alloc_i64(owner, ns), alloc_i64(owner, unique)];
                alloc_tuple(owner, &elems)
            }
        }
    }
}

const FLUSHED_SMALL_CAP: usize = 16;
const FLUSHED_RING_CAP: usize = 2048;
const FLUSHED_RING_MASK: usize = FLUSHED_RING_CAP - 1;
const FLUSHED_TABLE_CAP: usize = 4096;
const FLUSHED_TABLE_MASK: usize = FLUSHED_TABLE_CAP - 1;
const FLUSHED_EMPTY: u64 = 0;
const FLUSHED_TOMB: u64 = u64::MAX;

struct FlushedLargeTable {
    ring: Vec<u64, OriginAlloc<Processes>>,
    ring_head: usize,
    ring_len: usize,
    slots: Vec<u64, OriginAlloc<Processes>>,
    occupied_or_tomb: usize,
}

impl Clone for FlushedLargeTable {
    fn clone(&self) -> Self {
        let mut ring = Vec::with_capacity_in(self.ring.len(), OriginAlloc::new());
        ring.extend_from_slice(&self.ring);
        let mut slots = Vec::with_capacity_in(self.slots.len(), OriginAlloc::new());
        slots.extend_from_slice(&self.slots);
        Self {
            ring,
            ring_head: self.ring_head,
            ring_len: self.ring_len,
            slots,
            occupied_or_tomb: self.occupied_or_tomb,
        }
    }
}

impl FlushedLargeTable {
    fn new_from_small(small: &[u64]) -> Box<Self, OriginAlloc<Processes>> {
        let mut ring = Vec::with_capacity_in(FLUSHED_RING_CAP, OriginAlloc::new());
        ring.resize(FLUSHED_RING_CAP, 0);
        let mut slots = Vec::with_capacity_in(FLUSHED_TABLE_CAP, OriginAlloc::new());
        slots.resize(FLUSHED_TABLE_CAP, FLUSHED_EMPTY);
        let mut tbl = Box::new_in(
            Self {
                ring,
                ring_head: 0,
                ring_len: 0,
                slots,
                occupied_or_tomb: 0,
            },
            OriginAlloc::new(),
        );
        for &k in small {
            tbl.insert(k);
        }
        tbl
    }

    #[inline(always)]
    fn hash_slot(k: u64) -> usize {
        ((k.wrapping_mul(0x9E37_79B9_7F4A_7C15)) >> 52) as usize & FLUSHED_TABLE_MASK
    }

    #[inline]
    fn contains(&self, k: u64) -> bool {
        let mut idx = Self::hash_slot(k);
        for _ in 0..FLUSHED_TABLE_CAP {
            let cur = self.slots[idx];
            if cur == k {
                return true;
            }
            if cur == FLUSHED_EMPTY {
                return false;
            }
            idx = (idx + 1) & FLUSHED_TABLE_MASK;
        }
        false
    }

    #[inline]
    fn insert_slot_fresh(slots: &mut [u64], k: u64) {
        let mut idx = Self::hash_slot(k);
        for _ in 0..FLUSHED_TABLE_CAP {
            if slots[idx] == FLUSHED_EMPTY {
                slots[idx] = k;
                return;
            }
            idx = (idx + 1) & FLUSHED_TABLE_MASK;
        }
    }

    #[inline]
    fn remove_from_slots(&mut self, k: u64) -> bool {
        let mut idx = Self::hash_slot(k);
        for _ in 0..FLUSHED_TABLE_CAP {
            let cur = self.slots[idx];
            if cur == k {
                self.slots[idx] = FLUSHED_TOMB;
                return true;
            }
            if cur == FLUSHED_EMPTY {
                return false;
            }
            idx = (idx + 1) & FLUSHED_TABLE_MASK;
        }
        false
    }

    fn compact_tombstones(&mut self) {
        let mut write = 0;
        for i in 0..self.ring_len {
            let k = self.ring[(self.ring_head + i) & FLUSHED_RING_MASK];
            if self.contains(k) {
                self.ring[(self.ring_head + write) & FLUSHED_RING_MASK] = k;
                write += 1;
            }
        }
        self.ring_len = write;
        self.slots.fill(FLUSHED_EMPTY);
        for i in 0..self.ring_len {
            let k = self.ring[(self.ring_head + i) & FLUSHED_RING_MASK];
            Self::insert_slot_fresh(&mut self.slots, k);
        }
        self.occupied_or_tomb = self.ring_len;
    }

    fn insert(&mut self, k: u64) {
        if self.contains(k) {
            return;
        }
        if self.ring_len == FLUSHED_RING_CAP {
            let old = self.ring[self.ring_head];
            self.ring_head = (self.ring_head + 1) & FLUSHED_RING_MASK;
            self.ring_len -= 1;
            let _ = self.remove_from_slots(old);
        }
        if self.occupied_or_tomb >= (FLUSHED_TABLE_CAP * 3 / 4) {
            self.compact_tombstones();
        }
        let tail = (self.ring_head + self.ring_len) & FLUSHED_RING_MASK;
        self.ring[tail] = k;
        self.ring_len += 1;

        let mut idx = Self::hash_slot(k);
        for _ in 0..FLUSHED_TABLE_CAP {
            let cur = self.slots[idx];
            if cur == FLUSHED_EMPTY {
                self.slots[idx] = k;
                self.occupied_or_tomb += 1;
                return;
            }
            if cur == FLUSHED_TOMB {
                self.slots[idx] = k;
                return;
            }
            idx = (idx + 1) & FLUSHED_TABLE_MASK;
        }
    }
}

/// Bounded `O(1)` set of recently demonitored monitor/alias IDs whose DOWN may still be
/// in flight, so its fold drops it. Backed exclusively by `OriginAlloc<Processes>`.
/// Uses a small `<= 16`-entry `Vec` for ordinary actors and promotes to a `2048`-entry
/// FIFO + open-addressed `u64` table under sustained churn (keeping reserved table
/// sentinel keys in `small` across promotion).
pub struct FlushedMonitorSet {
    small: Vec<u64, OriginAlloc<Processes>>,
    large: Option<Box<FlushedLargeTable, OriginAlloc<Processes>>>,
}

impl Clone for FlushedMonitorSet {
    fn clone(&self) -> Self {
        let mut small = Vec::with_capacity_in(self.small.len(), OriginAlloc::new());
        small.extend_from_slice(&self.small);
        let large = self
            .large
            .as_deref()
            .map(|tbl| Box::new_in(tbl.clone(), OriginAlloc::new()));
        Self { small, large }
    }
}

impl FlushedMonitorSet {
    pub fn new_in_proc() -> Self {
        Self {
            small: Vec::new_in(OriginAlloc::new()),
            large: None,
        }
    }

    #[inline]
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.small.is_empty() && self.large.as_ref().is_none_or(|tbl| tbl.ring_len == 0)
    }

    #[inline]
    pub fn insert(&mut self, mon_ref: u64) {
        if mon_ref == FLUSHED_EMPTY || mon_ref == FLUSHED_TOMB {
            if !self.small.contains(&mon_ref) {
                self.small.push(mon_ref);
            }
            return;
        }
        if let Some(tbl) = self.large.as_mut() {
            tbl.insert(mon_ref);
            return;
        }
        if self.small.contains(&mon_ref) {
            return;
        }
        if self.small.len() < FLUSHED_SMALL_CAP {
            self.small.push(mon_ref);
        } else {
            let mut reserved = Vec::new_in(OriginAlloc::<Processes>::new());
            let mut normal = Vec::new_in(OriginAlloc::<Processes>::new());
            for &k in &self.small {
                if k == FLUSHED_EMPTY || k == FLUSHED_TOMB {
                    reserved.push(k);
                } else {
                    normal.push(k);
                }
            }
            let mut tbl = FlushedLargeTable::new_from_small(&normal);
            self.small = reserved;
            tbl.insert(mon_ref);
            self.large = Some(tbl);
        }
    }

    #[inline]
    #[must_use]
    pub fn contains(&self, mon_ref: u64) -> bool {
        if mon_ref == FLUSHED_EMPTY || mon_ref == FLUSHED_TOMB {
            return self.small.contains(&mon_ref);
        }
        match self.large.as_deref() {
            Some(tbl) => tbl.contains(mon_ref),
            None => self.small.contains(&mon_ref),
        }
    }

    #[inline]
    pub fn take(&mut self, mon_ref: u64) -> bool {
        if mon_ref == FLUSHED_EMPTY || mon_ref == FLUSHED_TOMB {
            if let Some(pos) = self.small.iter().position(|&r| r == mon_ref) {
                self.small.swap_remove(pos);
                return true;
            }
            return false;
        }
        if let Some(tbl) = self.large.as_mut() {
            return tbl.remove_from_slots(mon_ref);
        }
        if let Some(pos) = self.small.iter().position(|&r| r == mon_ref) {
            self.small.swap_remove(pos);
            true
        } else {
            false
        }
    }
}

/// The continuation of a [`ParkedBif`].
pub trait ParkedWork: core::any::Any + Send {
    /// Visits every heap word the continuation holds itself, for a collection to
    /// relocate.
    fn visit_roots(&mut self, visit: &mut dyn FnMut(&mut RawWord)) {
        let _ = visit;
    }
}

/// A BIF parked across turns, like OTP's `BIF_TRAP` continuation.
///
/// Collections trace and update the words the continuation needs between slices,
/// in `roots` and in `work` itself. The call's arguments stay rooted for its
/// exception's error info.
pub struct ParkedBif {
    /// The continuation; its type belongs to the runtime that parked it.
    pub work: Box<dyn ParkedWork>,
    /// The call's arguments.
    pub args: Vec<RawWord, OriginAlloc<Processes>>,
    /// The words the continuation keeps between slices.
    pub roots: Vec<RawWord, OriginAlloc<Processes>>,
    /// `{Module, Function, Arity}` atoms of the BIF.
    pub mfa: (u32, u32, u8),
    /// The function the process is in while the call is parked: the export
    /// OTP's BIF traps to, or the BIF itself.
    pub trap_mfa: (u32, u32, u8),
    /// The calling instruction, and whether it was a tail call.
    pub call_pc: u32,
    pub is_tail: bool,
    /// Whether finishing a tail call charges the calling function's return,
    /// as a static tail call to a BIF does; a call through `apply`, a fun or
    /// an export does not.
    pub charges_return: bool,
    /// Whether the call gave up its turn to return through
    /// `erlang:bif_return_trap/2` because a collection is due, which runs as
    /// the process is next scheduled in, before the call returns
    /// (`ERTS_BIF_YIELD_RETURN`, bif.h).
    pub collect_first: bool,
}

impl ParkedBif {
    /// Visits every word a collection traces: the arguments, the roots, then the
    /// continuation's own.
    pub fn visit_roots(&mut self, visit: &mut dyn FnMut(&mut RawWord)) {
        self.args.iter_mut().for_each(&mut *visit);
        self.roots.iter_mut().for_each(&mut *visit);
        self.work.visit_roots(visit);
    }

    /// Stores collected words back in [`Self::visit_roots`] order.
    ///
    /// Panics without storing any if `words` is shorter than that.
    pub fn write_back_roots(&mut self, words: &[RawWord]) {
        let mut expected = 0usize;
        self.visit_roots(&mut |_| expected += 1);
        assert!(
            words.len() >= expected,
            "ParkedBif::write_back_roots expected at least {expected} words, got {}",
            words.len()
        );
        let mut at = 0;
        self.visit_roots(&mut |word| {
            *word = words[at];
            at += 1;
        });
    }
}

/// `process_flag(priority, P)`: the process's priority level. DREAM records it for
/// `process_info/2`; its schedulers run every level alike.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ProcessPriority {
    Low,
    #[default]
    Normal,
    High,
    Max,
}

impl ProcessPriority {
    /// The level named `name`.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "low" => Self::Low,
            "normal" => Self::Normal,
            "high" => Self::High,
            "max" => Self::Max,
            _ => return None,
        })
    }

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Normal => "normal",
            Self::High => "high",
            Self::Max => "max",
        }
    }
}

/// One entry of the `process_flag(save_calls, N)` buffer: a call through an
/// export, a send, a received message, or a receive timeout (`save_calls` in
/// `erl_trace.c`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SavedCall {
    Export {
        module: u32,
        function: u32,
        arity: u8,
    },
    Send,
    Receive,
    Timeout,
}

/// How a waiting process hibernated.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hibernation {
    /// `erlang:hibernate/0`: the stack is kept, and the call returns `ok` to its
    /// caller once a message arrives.
    KeepStack,
    /// `erlang:hibernate/3`: the stack is gone, and the process wakes in the given
    /// `Module:Function`. Until then OTP reports it in `erlang:hibernate/3`.
    DiscardStack,
}

/// A `trace/3` on other processes waiting for each of them to apply its change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TraceChangeWait {
    /// Tracees that have not acknowledged yet.
    pub pending: u32,
    /// The call's answer once they all have.
    pub matches: i64,
}

/// Dynamic `dreamvm dev` row snapshot pinned across `DIRTY_NIF_WAIT_TRAP` so a
/// mid-flight hot reload switching an in-flight raw dirty NIF slot to a reentrant
/// BIF (or retiring it) still consumes the completed Gen 1 dirty job result.
#[cfg(feature = "beam")]
#[derive(Clone)]
pub struct ParkedDirtySnapshot {
    pub slot: usize,
    pub mod_id: u32,
    pub pc: u32,
    pub mfa: (u32, u32, u8),
    pub snapshot: dreamvm_core_bif::CoreBifRowSnapshot,
}

/// A `port_control/3` call a driver finishes off the scheduler.
#[derive(Clone, Copy, Debug)]
pub struct PortControlTicket {
    /// Names the call in its [`SignalEnvelope::PortControlComplete`].
    pub request_id: u64,
    /// Whether the driver answers a binary. The port may be gone when the
    /// reply arrives.
    pub return_binary: bool,
}

/// How a `port_control/3` call that a driver deferred ended.
#[derive(Debug)]
pub struct PortControlReply {
    /// The driver's reply, or the atom the call fails with.
    pub outcome: Result<Vec<u8>, u32>,
    /// The reply's trace messages to tracers that are no processes, for the
    /// caller's scheduler to write.
    pub traces: Vec<port_trace::PortTrace>,
}

/// A process's wait for the reply to a [`PortControlTicket`]. The parked call
/// runs again once `reply` is there, and only builds its result.
#[derive(Debug)]
pub struct PortControlWait {
    pub ticket: PortControlTicket,
    pub profile: Option<trace_registry::PortCallProfileSnapshot>,
    pub reply: Option<Box<PortControlReply>>,
}

pub struct ColdSuspendedState {
    /// `process_flag(scheduler, N)` / `{scheduler, N}` binding, `0` when unbound.
    pub bound_scheduler: u16,
    /// `process_flag(priority, P)` / `{priority, P}`.
    pub priority: ProcessPriority,
    /// The process woke from `hibernate/3` into a BIF through `erlang:apply/3`,
    /// which OTP runs directly, so that apply adds no stack frame.
    pub woke_into_bif: bool,
    /// Spawned by `erts_internal:spawn_system_process/3`.
    pub system_process: bool,
    /// Monitor aliases made with `{alias, explicit_unalias}`: they outlive the
    /// monitor's `'DOWN'` until `unalias/1`.
    pub explicit_unalias_aliases: Vec<u64, OriginAlloc<Processes>>,
    /// Parked by a `port_command` or `Port !` on a busy port: only the port's resume
    /// signal wakes the process, as `erts_suspend` does, so the command retries then.
    pub parked_on_busy_port: bool,
    /// Parked until the code coordinator answers its autoload, load, purge, or
    /// delete, or the `on_load` it waits on finishes. Only the coordinator's
    /// [`Actor::wake_from_park`] resumes it: a message arriving meanwhile would
    /// re-run the call before its answer exists, stage the operation again, and
    /// wait twice. OTP's caller waits for `code_server`'s reply in a receive that
    /// other messages do not end (`code_server:call/1`).
    pub parked_on_code_op: bool,
    /// Parked waiting on an internal scheduler/runtime completion (`AwaitDirty`,
    /// `ProcessInfoWait`, `PortControlWait`, or `TraceChangeWait`): ordinary
    /// mailbox messages must not spuriously wake the actor before the internal
    /// completion signal arrives.
    pub parked_on_internal_wait: bool,
    pub last_fault_pc: u32,
    /// The fault code a process that faulted stopped with, which a monitor set up
    /// on it afterwards reports.
    pub fault_code: u32,
    /// Reductions charged past the end of the time slice, as OTP's `fcalls` goes
    /// negative under `BUMP_REDS`. The scheduler adds them to the process's
    /// reductions when the turn ends.
    pub reductions_overdraft: u64,
    /// Reductions taken from the running slice without counting toward the
    /// process's reductions (OTP's `virtual_reds`, which `ERTS_VBUMP_LEAVE_REDS`
    /// adds to, bif.h). The scheduler leaves them out when the turn ends.
    pub virtual_reds: u32,
    /// A receive left the heap fragments larger than the free heap, so the process
    /// collects when it is next scheduled in (`beam_jit_remove_message`, then
    /// `ERTS_IS_GC_DESIRED` in `erts_schedule`, erl_process.c). Any collection
    /// clears it.
    pub collect_when_scheduled: bool,
    /// What the literal-copying collections run since the process last ran
    /// cost in reductions. OTP takes them from the next slice without bounding
    /// them by it (`erts_copy_literals_gc`, beam_bif_load.c), so what the slice
    /// cannot pay is billed past it.
    pub literal_copy_reds: u32,
    /// Monitors this process holds (OTP's origin entries in `ERTS_P_MONITORS`).
    pub outbound_monitors: Vec<OriginMonitor, OriginAlloc<Processes>>,
    pub flushed_monitors: FlushedMonitorSet,
    pub active_aliases: Vec<u64, OriginAlloc<Processes>>,
    pub monitor_reply_demonitor: Vec<(u64, RawWord), OriginAlloc<Processes>>,
    /// `monitor/3`'s `{tag, Tag}` per local monitor reference: the term that
    /// replaces `'DOWN'` in its down message. OTP keeps it on the monitor's origin.
    pub monitor_tags: Vec<(u64, DetachedTerm), OriginAlloc<Processes>>,
    /// `(monitor_ref, activation_id)` of each outbound monitor a fiber activation made:
    /// the fiber its `DOWN` belongs to.
    pub fiber_monitor_owners: Vec<(u64, u64), OriginAlloc<Processes>>,
    pub max_heap: kernel::MaxHeapSize,
    /// `process_flag(message_queue_data, off_heap)`.
    pub off_heap_message_queue: bool,
    pub min_heap_size: u64,
    /// `process_flag(async_dist, true)`.
    pub async_dist: bool,
    /// `process_flag(fullsweep_after, N)`; `None` follows the VM default.
    pub fullsweep_after: Option<u32>,
    pub min_bin_vheap_size: u64,
    /// Set while the process waits in `erlang:hibernate/0,3`; cleared when it wakes.
    pub hibernated: Option<Hibernation>,
    /// Unified cross-language caller activation stack (`ParkedBeamActivation` <-> `ParkedNativeActivation`).
    pub caller_frames: Vec<ParkedActivation, OriginAlloc<Processes>>,
    /// Staged native activation entry produced by a BEAM call site and committed after engine writeback.
    pub staged_native_entry: Option<StagedNativeEntry>,
    /// Pre-mailbox `$gen_call` waiters owned by native activations on this actor.
    pub call_waits: Vec<CallWaitEntry, OriginAlloc<Processes>>,
    /// Monotonic sequence counter tagging `TIMER_KIND_CALL_DEADLINE` wheel entries.
    pub next_call_wait_seq: u32,
    /// Records a `WakeActivation` arriving while an internal/port wait held the top native frame.
    pub active_wake_pending: bool,
    pub exit_term: Option<DetachedTerm>,
    pub trace_flags: u32,
    pub tracer_pid: Option<RawWord>,
    pub return_trace_frames: Vec<ReturnTraceHook, OriginAlloc<Processes>>,
    /// Per session, where `call_time` charges this process's running time.
    pub call_time_cursors: Vec<ProfileCursor, OriginAlloc<Processes>>,
    /// Per session, where `call_memory` charges this process's allocation.
    pub call_memory_cursors: Vec<ProfileCursor, OriginAlloc<Processes>>,
    pub seq_trace_clock: u64,
    pub seq_trace_lastcnt: u64,
    pub seq_reset_epoch: u64,
    pub seq_token: Option<ActorSeqToken>,
    pub error_handler: Option<u32>,
    /// `process_flag(save_calls, N)`: how many recent calls the process records (`0..=10000`).
    pub save_calls: u16,
    /// The recorded calls, oldest first, at most `save_calls` of them (`struct saved_calls`).
    pub last_calls: VecDeque<SavedCall>,
    /// Links created with `link/2`'s `priority` option (`ERTS_ML_FLG_PRIO_ML`): a
    /// trapped exit arriving over one of them becomes a priority message.
    pub prio_links: Vec<RawWord, OriginAlloc<Processes>>,
    /// Remote links created with `link/2`'s `priority` option, keyed by stable
    /// [`RemoteLink`] identity rather than a heap-boxed external PID word.
    pub prio_remote_links: Vec<RemoteLink, OriginAlloc<Processes>>,
    /// Monitors whose `DOWN` is a priority message (`monitor/3` with `priority`).
    pub prio_monitors: Vec<u64, OriginAlloc<Processes>>,
    /// Dynamic trace sessions tracing this process, newest entry first: OTP
    /// prepends each session's tracer ref (`new_tracer_ref`), and events reach
    /// the sessions in that order.
    pub session_tracers: Vec<SessionTracer, OriginAlloc<Processes>>,
    /// Tracer entries made so far, the legacy session's included; orders the
    /// legacy entry among the sessions'.
    pub tracer_entries_made: u32,
    /// `process_flag(sensitive, true)`: the process is traced by no session
    /// and hides its messages, dictionary and stack (`F_SENSITIVE`), while
    /// its sessions keep their flags for `trace_info` to read back.
    pub sensitive: bool,
    /// When the legacy session's entry was made.
    pub legacy_tracer_made: u32,
    /// Garbage-collection trace events recorded during this turn's collections,
    /// sent with the turn's other signals.
    pub pending_gc_traces: Vec<PendingGcTrace, OriginAlloc<Processes>>,
    /// Messages this process received, with their senders, while it was not
    /// scheduled, to trace as `receive` once it is: OTP handles a traced
    /// process's incoming signals after scheduling it in (`trace_schedule_in`,
    /// then `erts_proc_sig_handle_incoming`).
    pub pending_receive_traces: Vec<(RawWord, DetachedTerm), OriginAlloc<Processes>>,
    /// Collections are delayed: a heap check that would collect gets a heap fragment
    /// for its need instead (`F_DISABLE_GC`, `delay_garbage_collection` in erl_gc.c).
    pub gc_delayed: bool,
    /// A collection found the heap past `max_heap_size` with `kill` set and did not
    /// run; the process dies `killed` (`reached_max_heap_size`, erl_gc.c).
    pub max_heap_reached: Option<MaxHeapReached>,
    /// Post-GC live + requested bytes exceeded the isolate's `IsolateMemoryQuota`.
    pub isolate_quota_refused: bool,
    /// The process whose `process_info` reply this process is parked on.
    pub process_info_wait: Option<RawWord>,
    /// The `port_control/3` call this process is parked in.
    pub port_control_wait: Option<Box<PortControlWait>>,
    /// That reply, once it arrives, for the re-run call to take.
    pub process_info_reply: Option<DetachedTerm>,
    /// A `trace/3` parked until the tracees it changed acknowledge the change.
    pub trace_change_wait: Option<TraceChangeWait>,
    /// A dirty NIF job finished before this process parked on it.
    pub dirty_nif_done: bool,
    /// True while this process is currently counted in its scheduler shard's
    /// `dirty_waiters` counter (`AwaitDirty` park).
    pub parked_on_dirty_nif: bool,
    /// Reusable per-actor dirty-BIF slot handle cached across sequential dirty
    /// calls so repeated off-scheduler jobs avoid global waker and `HashMap` locks.
    pub dirty_slot: Option<std::sync::Arc<dyn core::any::Any + Send + Sync>>,
    /// Generation-consistent dynamic `dreamvm dev` row snapshot retained while an
    /// actor is parked on `DIRTY_NIF_WAIT_TRAP`, so a mid-flight reload switching
    /// the slot to a reentrant BIF (or retiring it) still consumes the completed
    /// Gen 1 dirty job result on wake.
    #[cfg(feature = "beam")]
    pub parked_dirty_snapshot: Option<ParkedDirtySnapshot>,
    /// The load, delete or purge this process staged with the code coordinator and whose
    /// receipt its re-executed call has yet to consume.
    #[cfg(feature = "beam")]
    pub pending_code_op: Option<dreamvm_core_code::PendingCodeOp>,
    /// Suspender side of `suspend_process/1,2`: each suspendee and this process's
    /// outstanding suspend count on it (`ERTS_MON_TYPE_SUSPEND` origin monitors).
    pub suspendees: Vec<(RawWord, u32), OriginAlloc<Processes>>,
    /// Suspendee side: one entry per process holding this one suspended.
    pub suspended_by: Vec<RawWord, OriginAlloc<Processes>>,
    /// The status a suspended process returns to on its last resume.
    pub suspend_prior_status: ActorStatus,
    /// Remaining `receive ... after` time paused by the suspension.
    pub suspend_timer_left: Option<u64>,
    /// What a Rust service asked for when it resumed after a same-pid BEAM apply;
    /// it runs before the service's next mailbox message.
    pub pending_service_step: Option<crate::homes::ServiceTurnStep>,
    /// A BIF that yielded its turn (OTP's `BIF_TRAP`); it resumes before this
    /// process's next instruction.
    pub parked_bif: Option<ParkedBif>,
    /// Links to processes on other nodes, one per remote pid, as OTP keeps one
    /// link per pair (`process_info(_, links)` lists each).
    pub remote_links: Vec<RemoteLink, OriginAlloc<Processes>>,
    /// ShadowChicken tail-call ring (`gate_bits::SHADOW_STACK`), `None` (`0 B`) when disarmed.
    pub shadow_ring: Option<Box<observability::ShadowRing>>,
    /// Raised stacktrace depth while `SHADOW_STACK` is armed.
    pub shadow_backtrace_depth: Option<u32>,
    /// Single-step skip `(mod_id, pc)` after resuming from a CoW line breakpoint.
    pub cow_step_skip: Option<(u32, u32)>,
    /// Armed 64-bit `CausalToken` (`gate_bits::SEQ_CAUSAL`), `None` (`0 B` heap) when unarmed.
    pub causal_token: Option<Box<observability::CausalToken>>,
    /// Bounded 16-slot `StateLineageRing` (`gate_bits::STATE_LINEAGE`), `None` (`0 B` heap) when unarmed.
    pub state_lineage: Option<Box<observability::StateLineageRing>>,
    /// Active causal grain call-tree `ChainId` propagated across reentrant grain calls.
    pub grain_chain_id: Option<u128>,
}

/// A link to a process on another node: the remote pid's node slot and packed
/// id and serial, which name it as an external pid.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RemoteLink {
    /// The remote pid's node slot.
    pub slot: dreamvm_core_word::NodeSlot,
    /// The remote pid's packed id and serial.
    pub id_serial: u64,
}

impl ColdSuspendedState {
    pub fn new_empty() -> Box<Self, OriginAlloc<Processes>> {
        Box::new_in(
            Self {
                bound_scheduler: 0,
                priority: ProcessPriority::Normal,
                woke_into_bif: false,
                system_process: false,
                explicit_unalias_aliases: Vec::new_in(OriginAlloc::new()),
                parked_on_busy_port: false,
                parked_on_code_op: false,
                parked_on_internal_wait: false,
                last_fault_pc: 0,
                fault_code: 0,
                reductions_overdraft: 0,
                virtual_reds: 0,
                collect_when_scheduled: false,
                literal_copy_reds: 0,
                outbound_monitors: Vec::new_in(OriginAlloc::new()),
                flushed_monitors: FlushedMonitorSet::new_in_proc(),
                active_aliases: Vec::new_in(OriginAlloc::new()),
                monitor_reply_demonitor: Vec::new_in(OriginAlloc::new()),
                monitor_tags: Vec::new_in(OriginAlloc::new()),
                fiber_monitor_owners: Vec::new_in(OriginAlloc::new()),
                max_heap: kernel::MaxHeapSize::DEFAULT,
                off_heap_message_queue: false,
                min_heap_size: 233,
                async_dist: false,
                fullsweep_after: None,
                min_bin_vheap_size: 46_422,
                hibernated: None,
                caller_frames: Vec::new_in(OriginAlloc::new()),
                staged_native_entry: None,
                call_waits: Vec::new_in(OriginAlloc::new()),
                next_call_wait_seq: 1,
                active_wake_pending: false,
                exit_term: None,
                trace_flags: 0,
                tracer_pid: None,
                return_trace_frames: Vec::new_in(OriginAlloc::new()),
                call_time_cursors: Vec::new_in(OriginAlloc::new()),
                call_memory_cursors: Vec::new_in(OriginAlloc::new()),
                seq_trace_clock: 0,
                seq_trace_lastcnt: 0,
                seq_reset_epoch: 0,
                seq_token: None,
                error_handler: None,
                save_calls: 0,
                last_calls: VecDeque::new(),
                prio_links: Vec::new_in(OriginAlloc::new()),
                prio_remote_links: Vec::new_in(OriginAlloc::new()),
                prio_monitors: Vec::new_in(OriginAlloc::new()),
                session_tracers: Vec::new_in(OriginAlloc::new()),
                tracer_entries_made: 0,
                sensitive: false,
                legacy_tracer_made: 0,
                pending_gc_traces: Vec::new_in(OriginAlloc::new()),
                pending_receive_traces: Vec::new_in(OriginAlloc::new()),
                gc_delayed: false,
                max_heap_reached: None,
                isolate_quota_refused: false,
                process_info_wait: None,
                port_control_wait: None,
                process_info_reply: None,
                trace_change_wait: None,
                dirty_nif_done: false,
                parked_on_dirty_nif: false,
                dirty_slot: None,
                #[cfg(feature = "beam")]
                parked_dirty_snapshot: None,
                #[cfg(feature = "beam")]
                pending_code_op: None,
                suspendees: Vec::new_in(OriginAlloc::new()),
                suspended_by: Vec::new_in(OriginAlloc::new()),
                suspend_prior_status: ActorStatus::Runnable,
                suspend_timer_left: None,
                pending_service_step: None,
                parked_bif: None,
                remote_links: Vec::new_in(OriginAlloc::new()),
                shadow_ring: None,
                shadow_backtrace_depth: None,
                cow_step_skip: None,
                causal_token: None,
                state_lineage: None,
                grain_chain_id: None,
            },
            OriginAlloc::new(),
        )
    }

    /// `process_info(Pid, priority_messages)`: whether any priority alias, link or monitor
    /// is live (`FS_PRIO_MQ`, `erts_proc_sig_prio_item_added`).
    #[must_use]
    pub fn priority_messages(&self) -> bool {
        !self.prio_links.is_empty()
            || !self.prio_remote_links.is_empty()
            || !self.prio_monitors.is_empty()
            || self
                .active_aliases
                .iter()
                .any(|&alias| alias & ALIAS_PRIORITY_FLAG != 0)
    }

    /// Projects [`observability::BoundaryMarker`] frames in oldest-to-newest order from `caller_frames`.
    #[must_use]
    pub fn project_boundary_markers(&self) -> Vec<observability::BoundaryMarker> {
        #[cfg(feature = "beam")]
        {
            let mut out: Vec<observability::BoundaryMarker> = self
                .caller_frames
                .iter()
                .filter_map(|f| match f {
                    ParkedActivation::Native(n) => Some(n.boundary_marker()),
                    ParkedActivation::Beam(_) => None,
                })
                .collect();
            if let Some(ParkedActivation::Beam(b)) = self.caller_frames.last() {
                let kind = match b.call_site.site_kind {
                    homes::NativeCallSiteKind::CapturedFun => observability::BoundaryKind::Callback,
                    homes::NativeCallSiteKind::ExportBif { .. }
                    | homes::NativeCallSiteKind::PrivateNifStub => observability::BoundaryKind::Bif,
                };
                out.push(observability::BoundaryMarker {
                    mod_atom: b.call_site.callee_mfa.0,
                    fun_atom: b.call_site.callee_mfa.1,
                    arity: b.call_site.callee_mfa.2,
                    kind,
                    home_tag: HomeTag::RustAsync as u8,
                    suppress_in_beam_trace: false,
                    _pad: [0; 4],
                });
            }
            out
        }
        #[cfg(not(feature = "beam"))]
        {
            self.caller_frames
                .iter()
                .map(|ParkedActivation::Native(n)| n.boundary_marker())
                .collect()
        }
    }

    /// Returns `true` when every field of `self` is in its default quiescent state, allowing
    /// [`Actor::reclaim_cold_if_quiescent`] to drop the cold box back to `None`.
    #[must_use]
    pub fn is_quiescent(&self) -> bool {
        self.bound_scheduler == 0
            && self.priority == ProcessPriority::Normal
            && !self.woke_into_bif
            && !self.system_process
            && self.explicit_unalias_aliases.is_empty()
            && !self.parked_on_busy_port
            && !self.parked_on_code_op
            && !self.parked_on_internal_wait
            && self.last_fault_pc == 0
            && self.fault_code == 0
            && self.reductions_overdraft == 0
            && self.virtual_reds == 0
            && !self.collect_when_scheduled
            && self.literal_copy_reds == 0
            && self.outbound_monitors.is_empty()
            && self.flushed_monitors.is_empty()
            && self.active_aliases.is_empty()
            && self.monitor_reply_demonitor.is_empty()
            && self.monitor_tags.is_empty()
            && self.fiber_monitor_owners.is_empty()
            && self.max_heap == kernel::MaxHeapSize::DEFAULT
            && !self.off_heap_message_queue
            && self.min_heap_size == 233
            && !self.async_dist
            && self.fullsweep_after.is_none()
            && self.min_bin_vheap_size == 46_422
            && self.hibernated.is_none()
            && self.caller_frames.is_empty()
            && self.staged_native_entry.is_none()
            && self.call_waits.is_empty()
            && !self.active_wake_pending
            && self.exit_term.is_none()
            && self.trace_flags == 0
            && self.tracer_pid.is_none()
            && self.return_trace_frames.is_empty()
            && self.call_time_cursors.is_empty()
            && self.call_memory_cursors.is_empty()
            && self.seq_trace_clock == 0
            && self.seq_trace_lastcnt == 0
            && self.seq_reset_epoch == 0
            && self.seq_token.is_none()
            && self.error_handler.is_none()
            && self.save_calls == 0
            && self.last_calls.is_empty()
            && self.prio_links.is_empty()
            && self.prio_remote_links.is_empty()
            && self.prio_monitors.is_empty()
            && self.session_tracers.is_empty()
            && !self.sensitive
            && self.pending_gc_traces.is_empty()
            && self.pending_receive_traces.is_empty()
            && !self.gc_delayed
            && self.max_heap_reached.is_none()
            && !self.isolate_quota_refused
            && self.process_info_wait.is_none()
            && self.port_control_wait.is_none()
            && self.process_info_reply.is_none()
            && self.trace_change_wait.is_none()
            && !self.dirty_nif_done
            && !self.parked_on_dirty_nif
            && self.dirty_slot.is_none()
            && {
                #[cfg(feature = "beam")]
                {
                    self.parked_dirty_snapshot.is_none() && self.pending_code_op.is_none()
                }
                #[cfg(not(feature = "beam"))]
                {
                    true
                }
            }
            && self.suspendees.is_empty()
            && self.suspended_by.is_empty()
            && self.suspend_timer_left.is_none()
            && self.pending_service_step.is_none()
            && self.parked_bif.is_none()
            && self.remote_links.is_empty()
            && self.shadow_ring.is_none()
            && self.shadow_backtrace_depth.is_none()
            && self.cow_step_skip.is_none()
            && self.causal_token.is_none()
            && self.state_lineage.is_none()
            && self.grain_chain_id.is_none()
    }

    /// Clones the cold actor metadata a checkpoint may carry, applying the checkpoint
    /// capture policy: returns `None` while a native continuation (`ParkedBif`, staged
    /// native entry, parked activation, active `CallWaitEntry`, pending service step)
    /// or an in-flight coordination (`TraceChangeWait`, dirty-NIF park, code operation)
    /// is parked on this actor, whether or not the parked value is itself copyable. A
    /// restored caller without its code operation's receipt would stage it again. Every
    /// other field clones as it stands; the refused slots reset to their empty values in
    /// the copy instead of carrying parked state.
    pub fn try_clone_for_checkpoint(&self) -> Option<Box<Self, OriginAlloc<Processes>>> {
        #[cfg(feature = "beam")]
        let awaits_beam_op = self.parked_dirty_snapshot.is_some() || self.pending_code_op.is_some();
        #[cfg(not(feature = "beam"))]
        let awaits_beam_op = false;
        if !self.caller_frames.is_empty()
            || self.staged_native_entry.is_some()
            || !self.call_waits.is_empty()
            || self.pending_service_step.is_some()
            || self.parked_bif.is_some()
            || self.trace_change_wait.is_some()
            || self.port_control_wait.is_some()
            || self.parked_on_dirty_nif
            || awaits_beam_op
        {
            return None;
        }
        fn clone_proc_vec<T: Clone>(
            src: &Vec<T, OriginAlloc<Processes>>,
        ) -> Vec<T, OriginAlloc<Processes>> {
            let mut dst = Vec::with_capacity_in(src.len(), OriginAlloc::new());
            for item in src {
                dst.push(item.clone());
            }
            dst
        }
        Some(Box::new_in(
            Self {
                bound_scheduler: self.bound_scheduler,
                priority: self.priority,
                woke_into_bif: self.woke_into_bif,
                system_process: self.system_process,
                explicit_unalias_aliases: clone_proc_vec(&self.explicit_unalias_aliases),
                parked_on_busy_port: self.parked_on_busy_port,
                parked_on_code_op: self.parked_on_code_op,
                parked_on_internal_wait: self.parked_on_internal_wait,
                last_fault_pc: self.last_fault_pc,
                fault_code: self.fault_code,
                reductions_overdraft: self.reductions_overdraft,
                virtual_reds: self.virtual_reds,
                collect_when_scheduled: self.collect_when_scheduled,
                literal_copy_reds: self.literal_copy_reds,
                outbound_monitors: clone_proc_vec(&self.outbound_monitors),
                flushed_monitors: self.flushed_monitors.clone(),
                active_aliases: clone_proc_vec(&self.active_aliases),
                monitor_reply_demonitor: clone_proc_vec(&self.monitor_reply_demonitor),
                monitor_tags: clone_proc_vec(&self.monitor_tags),
                fiber_monitor_owners: clone_proc_vec(&self.fiber_monitor_owners),
                max_heap: self.max_heap,
                off_heap_message_queue: self.off_heap_message_queue,
                min_heap_size: self.min_heap_size,
                async_dist: self.async_dist,
                fullsweep_after: self.fullsweep_after,
                min_bin_vheap_size: self.min_bin_vheap_size,
                hibernated: self.hibernated,
                caller_frames: Vec::new_in(OriginAlloc::new()),
                staged_native_entry: None,
                call_waits: Vec::new_in(OriginAlloc::new()),
                next_call_wait_seq: self.next_call_wait_seq,
                active_wake_pending: false,
                exit_term: self.exit_term.clone(),
                trace_flags: self.trace_flags,
                tracer_pid: self.tracer_pid,
                return_trace_frames: clone_proc_vec(&self.return_trace_frames),
                call_time_cursors: clone_proc_vec(&self.call_time_cursors),
                call_memory_cursors: clone_proc_vec(&self.call_memory_cursors),
                seq_trace_clock: self.seq_trace_clock,
                seq_trace_lastcnt: self.seq_trace_lastcnt,
                seq_reset_epoch: self.seq_reset_epoch,
                seq_token: self.seq_token,
                error_handler: self.error_handler,
                save_calls: self.save_calls,
                last_calls: self.last_calls.clone(),
                prio_links: clone_proc_vec(&self.prio_links),
                prio_remote_links: clone_proc_vec(&self.prio_remote_links),
                prio_monitors: clone_proc_vec(&self.prio_monitors),
                session_tracers: clone_proc_vec(&self.session_tracers),
                tracer_entries_made: self.tracer_entries_made,
                sensitive: self.sensitive,
                legacy_tracer_made: self.legacy_tracer_made,
                pending_gc_traces: clone_proc_vec(&self.pending_gc_traces),
                pending_receive_traces: clone_proc_vec(&self.pending_receive_traces),
                gc_delayed: self.gc_delayed,
                max_heap_reached: self.max_heap_reached,
                isolate_quota_refused: self.isolate_quota_refused,
                process_info_wait: self.process_info_wait,
                port_control_wait: None,
                process_info_reply: self.process_info_reply.clone(),
                trace_change_wait: None,
                dirty_nif_done: self.dirty_nif_done,
                parked_on_dirty_nif: self.parked_on_dirty_nif,
                dirty_slot: None,
                #[cfg(feature = "beam")]
                parked_dirty_snapshot: None,
                #[cfg(feature = "beam")]
                pending_code_op: None,
                suspendees: clone_proc_vec(&self.suspendees),
                suspended_by: clone_proc_vec(&self.suspended_by),
                suspend_prior_status: self.suspend_prior_status,
                suspend_timer_left: self.suspend_timer_left,
                pending_service_step: None,
                parked_bif: None,
                remote_links: clone_proc_vec(&self.remote_links),
                shadow_ring: self.shadow_ring.clone(),
                shadow_backtrace_depth: self.shadow_backtrace_depth,
                cow_step_skip: self.cow_step_skip,
                causal_token: self.causal_token.clone(),
                state_lineage: self.state_lineage.clone(),
                grain_chain_id: self.grain_chain_id,
            },
            OriginAlloc::new(),
        ))
    }
}

#[cfg(feature = "beam")]
pub struct BeamHome {
    pub module: Arc<CodeModule>,
    pub active_mod_id: u32,
    /// One-shot flag flipped after the actor's initial `WaitingRecv` park compacts
    /// pre-reserved JIT frame/IC/`x_ext` slack, so ordinary Turn 2+ message loops
    /// reuse the retained capacity; growth past that window (deeper recursion, wider
    /// register windows) still allocates.
    pub initial_slack_compacted: bool,
    pub ic_table: Vec<u32, OriginAlloc<Processes>>,
    pub call_frames: Vec<CallFrame, OriginAlloc<Processes>>,
    pub catch_frames: Vec<CatchFrame, OriginAlloc<Processes>>,
    pub saved_words: Vec<RawWord, OriginAlloc<Processes>>,
    /// Lowest index in `saved_words` that may still hold a `SPACE_YOUNG` pointer.
    /// Minor GC scans only `saved_words[young_stack_watermark..]`, avoiding `O(depth)`
    /// stack walks on deep recursion.
    pub young_stack_watermark: usize,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum AsyncPoll {
    Ready(RawWord),
    Yield,
    WaitRecv,
    WaitTimerMs(u64),
    Fault(u32),
}

/// Turn context lending a Rust `AsyncActorBody` direct access to the **exact same**
/// `Actor` `Pid`, `MailboxQueue`, `RegionOwner`, and `reply_alias_token` as BEAM bytecode.
///
/// Heap custody: every `RawWord` a body hands back via
/// [`AsyncActorBody::pinned_roots_mut`] must be a word in [`AsyncTurnCtx::heap`] the
/// body keeps across polls, because collections read those words as roots and
/// rewrite them in place. Payloads given to [`AsyncTurnCtx::send`] may be
/// immediates (such as `RawWord::small(1)`); a heap-backed payload must stay a
/// word of this actor's heap, and its custody transfers at the turn boundary
/// when the runtime prepares delivery, so the body must not reuse it afterwards.
pub struct AsyncTurnCtx<'a> {
    pub pid: RawWord,
    pub reply_alias_token: u64,
    pub msg_head: &'a mut u32,
    pub save_cursor: &'a mut u32,
    pub mailbox: &'a mut MailboxQueue,
    pub heap: &'a mut RegionOwner,
    pub timer_wheel: &'a mut LocalTimerWheel,
    pub outbox: &'a mut Vec<OutboundMsg>,
}

impl<'a> AsyncTurnCtx<'a> {
    #[inline(always)]
    pub fn recv_pop(&mut self) -> Option<RawWord> {
        self.mailbox.pop_front(self.msg_head, self.save_cursor)
    }

    /// Stages `payload` for delivery after this poll. Immediates are fine; a
    /// heap-backed payload must be a word on this actor's own heap and stay valid
    /// until the runtime detaches or copies it at the turn boundary, so the body
    /// must not keep or reuse the word once the turn ends.
    #[inline(always)]
    pub fn send(&mut self, target_pid: RawWord, payload: RawWord) {
        self.outbox.push(OutboundMsg {
            from_pid: self.pid,
            target_pid,
            payload,
        });
    }
}

pub trait AsyncActorBody: Send {
    fn poll_turn(&mut self, ctx: &mut AsyncTurnCtx<'_>) -> AsyncPoll;

    /// Heap words this body holds across polls, as roots for [`Actor`] collections:
    /// each entry must be a word in the turn context's `heap` that stays valid for the
    /// body's whole life, because every collection rewrites the entries in place.
    /// Roots held without this hook are dangling after the first collection. The
    /// default is an empty slice (no body-held roots).
    fn pinned_roots_mut(&mut self) -> &mut [RawWord] {
        &mut []
    }
}

pub enum ExecutionHome {
    #[cfg(feature = "beam")]
    Beam(BeamHome),
    RustAsync(Box<dyn AsyncActorBody>),
    RustFuture(Box<AsyncFutureHome>),
    RustService(Box<dyn ServiceHomeObj>),
    RustFiber(Box<FiberHome>),
    RustThread(Box<ThreadHomeHandle>),
}

/// Exact **128-byte** (`2 × 64 B` cache-line-aligned) hot actor prefix.
#[derive(Clone, Copy)]
#[repr(C, align(64))]
pub struct ActorHot {
    // --- Cache Line 0 (64 B = 0x00..0x40): Dispatch, Gates, Heap & Mailbox Cursors ---
    pub pid: RawWord,             // 0x00..0x08 (8 B)
    pub status: ActorStatus,      // 0x08       (1 B)
    pub home_tag: HomeTag,        // 0x09       (1 B)
    pub cold_flag: u8,            // 0x0A       (1 B)
    pub trap_exit: bool,          // 0x0B       (1 B)
    pub gates: u32,               // 0x0C..0x10 (4 B)
    pub pc: u32,                  // 0x10..0x14 (4 B)
    pub reds: u32,                // 0x14..0x18 (4 B)
    pub total_reds: u64,          // 0x18..0x20 (8 B)
    pub active_timer: TimerToken, // 0x20..0x28 (8 B)
    pub reply_alias_token: u64,   // 0x28..0x30 (8 B)
    pub young_top: u32,           // 0x30..0x34 (4 B); the heap's usize Young fill narrowed to u32
    pub young_limit: u32,         // 0x34..0x38 (4 B); the heap's usize Young limit narrowed to u32
    pub msg_head: u32,            // 0x38..0x3C (4 B)
    pub save_cursor: u32,         // 0x3C..0x40 (4 B)

    // --- Cache Line 1 (64 B = 0x40..0x80): Inline X0..X5 Register File & Run-Queue Links ---
    pub x: [RawWord; 6],    // 0x40..0x70 (48 B)
    pub y_top: u32,         // 0x70..0x74 (4 B)
    pub x_live: u16,        // 0x74..0x76 (2 B), then 2 B padding
    pub run_link_prev: u32, // 0x78..0x7C (4 B)
    pub run_link_next: u32, // 0x7C..0x80 (4 B)
}

pub const ACTOR_HOT_BYTE_SIZE: usize = core::mem::size_of::<ActorHot>();
const _: () = assert!(ACTOR_HOT_BYTE_SIZE == 128);
const _: () = assert!(core::mem::align_of::<ActorHot>() == 64);

/// Companion warm/cold execution state (`<= 512` bytes).
pub struct ActorColdExec {
    /// Saved `X6..` of the process's live window; empty while the window fits in
    /// [`ActorHot::x`].
    pub x_ext: XExt,
    pub heap: RegionOwner,
    pub mailbox: MailboxQueue,
    pub monitors: Vec<MonitorEntry, OriginAlloc<Processes>>,
    pub links: Vec<RawWord, OriginAlloc<Processes>>,
    pub cold_suspended: Option<Box<ColdSuspendedState, OriginAlloc<Processes>>>,
    pub home: ExecutionHome,
    /// What the collections run since the scheduler last billed them cost in
    /// reductions ([`dreamvm_core_heap::gc_cost`]), for the scheduler to take
    /// from the process's slice.
    pub gc_reductions: u32,
}

impl ActorColdExec {
    #[inline(always)]
    #[must_use]
    pub fn group_leader(&self) -> Option<RawWord> {
        self.heap.group_leader_opt()
    }

    #[inline(always)]
    #[must_use]
    pub fn process_dict(&self) -> &[(RawWord, RawWord)] {
        self.heap.process_dict_slice()
    }
}

/// `get(Key)`, or `put(Key, Value)` when `value` is given, on a process
/// dictionary; returns the previous value without allocating
/// [`ColdSuspendedState`]. `key` is matched by raw word equality, so callers must
/// pass a canonical word for the key (an interned atom; a boxed key only matches
/// the exact same word). `cold` is the owning actor's cold-state slot, which this
/// entry-level operation never touches.
pub fn exchange_pdict_entry(
    _cold: &mut Option<Box<ColdSuspendedState, OriginAlloc<Processes>>>,
    heap: &mut RegionOwner,
    key: RawWord,
    value: Option<DetachedTerm>,
) -> Option<DetachedTerm> {
    let slot = heap
        .process_dict_slice()
        .iter()
        .position(|&(k, _)| k == key);
    let previous = slot.map(|idx| heap.process_dict_slice()[idx].1);
    if let Some(value) = value {
        let word = value.materialize_into(heap);
        let dict = heap.process_dict_vec_mut();
        match slot {
            Some(idx) => dict[idx].1 = word,
            None => dict.push((key, word)),
        }
    }
    previous.map(|word| DetachedTerm::from_owner(heap, word))
}

fn find_pdict_slot_exact(
    heap: &RegionOwner,
    atoms: Option<&dreamvm_core_word::AtomTable>,
    key_w: RawWord,
) -> Option<usize> {
    let dict = heap.process_dict_slice();
    if dict.is_empty() {
        return None;
    }
    if !key_w.is_direct_ptr() {
        return dict.iter().position(|&(k, _)| k == key_w);
    }
    heap.with_turn_read(RawWord::nil(), |read, _| {
        dict.iter()
            .position(|&(k, _)| dreamvm_core_heap::compare::beam_eq_exact(*read, atoms, k, key_w))
    })
    .flatten()
}

/// Exact (`=:=`) `get(Key)` / `put(Key, Value)` on `heap`'s process dictionary for any
/// [`DetachedTerm`] key, distinguishing an absent key (`None`) from an explicitly stored
/// `undefined` atom (`Some(DetachedTerm::Immediate(ATOM_UNDEFINED))`).
pub fn exchange_pdict_entry_exact(
    heap: &mut RegionOwner,
    atoms: Option<&dreamvm_core_word::AtomTable>,
    key: &DetachedTerm,
    value: Option<&DetachedTerm>,
) -> Option<DetachedTerm> {
    if value.is_none() && heap.process_dict_slice().is_empty() {
        return None;
    }
    let mark = heap.young_mark();
    let key_w = key.materialize_into(heap);
    let slot = find_pdict_slot_exact(heap, atoms, key_w);
    let previous = slot.map(|idx| DetachedTerm::from_owner(heap, heap.process_dict_slice()[idx].1));
    match (slot, value) {
        (Some(idx), Some(val)) => {
            heap.rewind_young(mark);
            let val_w = val.materialize_into(heap);
            heap.process_dict_vec_mut()[idx].1 = val_w;
        }
        (None, Some(val)) => {
            let val_w = val.materialize_into(heap);
            heap.process_dict_vec_mut().push((key_w, val_w));
        }
        (_, None) => {
            heap.rewind_young(mark);
        }
    }
    previous
}

impl SavedCall {
    /// Maximum ring-buffer depth accepted by `process_flag(save_calls, N)` in OTP 29 (`0..=10000`).
    pub const MAX_SAVE_CALLS: u16 = 10_000;
}

impl ColdSuspendedState {
    /// Sets `process_flag(save_calls, depth)`, returning the previous depth or `None` when
    /// `depth > SavedCall::MAX_SAVE_CALLS`. Setting `0` clears recorded calls as OTP does;
    /// a positive decrease drops the oldest entries beyond the new depth (the BEAM flag
    /// path instead starts a fresh empty ring, per OTP's `process_flag(save_calls, N)`).
    pub fn set_save_calls(&mut self, depth: u16) -> Option<u16> {
        if depth > SavedCall::MAX_SAVE_CALLS {
            return None;
        }
        let prev = core::mem::replace(&mut self.save_calls, depth);
        if depth == 0 {
            self.last_calls.clear();
        } else {
            while self.last_calls.len() > usize::from(depth) {
                self.last_calls.pop_front();
            }
        }
        Some(prev)
    }

    /// Records `call` into the bounded `save_calls` ring buffer when `self.save_calls > 0`.
    #[inline]
    pub fn record_saved_call(&mut self, call: SavedCall) {
        if self.save_calls == 0 {
            return;
        }
        if self.last_calls.len() >= usize::from(self.save_calls) {
            self.last_calls.pop_front();
        }
        self.last_calls.push_back(call);
    }
}

fn empty_x_ext() -> XExt {
    Vec::new_in(OriginAlloc::new()).into_boxed_slice()
}

pub const ACTOR_COLD_EXEC_BYTE_SIZE: usize = core::mem::size_of::<ActorColdExec>();
const _: () = assert!(ACTOR_COLD_EXEC_BYTE_SIZE <= 512);

/// Composed actor record pairing `ActorHot` (`128 B`) + `ActorColdExec` (`<= 512 B`).
#[repr(C)]
pub struct Actor {
    pub hot: ActorHot,
    pub exec: ActorColdExec,
}

pub const ACTOR_BYTE_SIZE: usize = core::mem::size_of::<Actor>();
const _: () = assert!(ACTOR_BYTE_SIZE <= 2048);

impl ProcessEffect {
    /// Records this link or monitor change in the sending actor's own sets,
    /// before its driver sends the matching signal.
    pub fn record(
        &self,
        links: &mut Vec<RawWord, OriginAlloc<Processes>>,
        cold: &mut Option<Box<ColdSuspendedState, OriginAlloc<Processes>>>,
    ) {
        match *self {
            Self::Link { target } => {
                if !links.contains(&target) {
                    links.push(target);
                }
            }
            Self::Unlink { target } => links.retain(|&p| p != target),
            Self::Monitor {
                target,
                monitor_ref,
            } => {
                let cold = cold.get_or_insert_with(ColdSuspendedState::new_empty);
                // Its `DOWN` came first and was accepted: there is nothing left to own.
                if !cold.flushed_monitors.contains(monitor_ref) {
                    cold.outbound_monitors
                        .push(OriginMonitor::by_id(monitor_ref, target));
                }
            }
            // OTP turns a `DOWN` signal into a message only while its monitor is
            // still in the observer's table (`erts_proc_sig_handle_incoming`), so
            // one in flight when an active monitor is removed never arrives.
            Self::Demonitor { monitor_ref, .. } => {
                if let Some(cold) = cold.as_mut() {
                    let before = cold.outbound_monitors.len();
                    cold.outbound_monitors
                        .retain(|m| m.monitor_ref != monitor_ref);
                    if cold.outbound_monitors.len() != before {
                        cold.flushed_monitors.insert(monitor_ref);
                    }
                }
            }
            Self::Exit { .. } => {}
        }
    }
}

/// The instant `timeout` from now. A timeout past what the clock can represent
/// gets a finite fallback deadline of 36,500 days (100 × 365) from the sampled
/// now instead of saturating immediately, which is what `infinity` means for
/// these deadlines. Panics if the fallback itself cannot be represented on the
/// clock; no supported clock runs that close to `Instant`'s horizon.
#[must_use]
pub fn instant_after(timeout: std::time::Duration) -> std::time::Instant {
    const FOREVER: std::time::Duration = std::time::Duration::from_secs(100 * 365 * 24 * 60 * 60);
    let now = std::time::Instant::now();
    now.checked_add(timeout)
        .or_else(|| now.checked_add(FOREVER))
        .expect("the clock represents a century ahead")
}

/// `duration` in whole milliseconds, rounded up.
#[inline]
#[must_use]
pub fn duration_to_ms_ceil(duration: std::time::Duration) -> u64 {
    u64::try_from(duration.as_nanos().div_ceil(1_000_000)).unwrap_or(u64::MAX)
}

/// Marks each of `monitors` flushed on the process whose cold state is `cold`:
/// it was removed while active, so a `DOWN` still in flight for it is dropped
/// when it folds, as OTP drops one whose monitor has left the observer's table.
pub fn flush_monitors(
    cold: &mut Option<Box<ColdSuspendedState, OriginAlloc<Processes>>>,
    monitors: impl IntoIterator<Item = u64>,
) {
    let mut monitors = monitors.into_iter().peekable();
    if monitors.peek().is_none() {
        return;
    }
    let flushed = &mut cold
        .get_or_insert_with(ColdSuspendedState::new_empty)
        .flushed_monitors;
    for mon_ref in monitors {
        flushed.insert(mon_ref);
    }
}

/// What a refused collection measured when the heap reached `max_heap_size`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MaxHeapReached {
    /// The total heap size the collection would have reached, in words.
    pub total_words: usize,
    /// The young block the collection would have allocated.
    pub new_heap_words: usize,
    /// The old heap block it would have allocated.
    pub new_old_heap_words: usize,
}

/// The words a BEAM stack of `saved_words` and `call_frames` occupies at the end of
/// its heap block in OTP's layout: the saved `Y` registers, one continuation pointer
/// per frame, and the `beam_normal_exit` pointer every process starts with
/// (`erl_create_process`, erl_process.c).
#[cfg(feature = "beam")]
#[inline(always)]
#[must_use]
pub fn stack_words(saved_words: &[RawWord], call_frames: &[CallFrame]) -> usize {
    saved_words.len() + call_frames.len() + 1
}

impl Actor {
    /// Whether this process runs or would return into the code with module id `mod_id`, as
    /// ERTS's `check_process_code` scans a process: the running code, its call and catch
    /// frames, and any parked BEAM continuation.
    pub fn holds_mod_id(&self, mod_id: u32) -> bool {
        #[cfg(feature = "beam")]
        {
            let holds = |beam: &BeamHome| {
                dreamvm_core_code::CodeServer::frames_hold_mod_id(
                    mod_id,
                    Some(beam.active_mod_id),
                    &beam.call_frames,
                    &beam.catch_frames,
                )
            };
            if let ExecutionHome::Beam(beam) = &self.exec.home
                && holds(beam)
            {
                return true;
            }
            self.exec.cold_suspended.as_ref().is_some_and(|cold| {
                cold.caller_frames.iter().any(|frame| match frame {
                    ParkedActivation::Beam(b) => {
                        let returns_to_caller = matches!(
                            b.call_site.completion,
                            homes::CallSiteCompletion::NextInsn { .. }
                        );
                        (returns_to_caller && b.call_site.caller_mod_id == mod_id)
                            || dreamvm_core_code::CodeServer::frames_hold_mod_id(
                                mod_id,
                                returns_to_caller.then_some(b.beam.active_mod_id),
                                &b.beam.call_frames,
                                &b.beam.catch_frames,
                            )
                    }
                    ParkedActivation::Native(_) => false,
                })
            })
        }
        #[cfg(not(feature = "beam"))]
        {
            let _ = mod_id;
            false
        }
    }

    /// Makes `leader` this process's group leader without allocating [`ColdSuspendedState`].
    pub fn set_group_leader(&mut self, leader: &DetachedTerm) {
        let leader_w = leader.materialize_into(&mut self.exec.heap);
        self.hot.young_top = self.exec.heap.young_used() as u32;
        self.hot.young_limit = self.exec.heap.young_alloc_limit() as u32;
        self.exec.heap.set_group_leader_raw(leader_w);
    }

    #[inline(always)]
    #[must_use]
    pub fn group_leader(&self) -> Option<RawWord> {
        self.exec.group_leader()
    }

    #[inline(always)]
    #[must_use]
    pub fn process_dict(&self) -> &[(RawWord, RawWord)] {
        self.exec.process_dict()
    }

    /// Reads `key` from this actor's process dictionary using BEAM exact equality (`=:=`).
    ///
    /// Pass `Some(atoms)` so loaded local closures compare equal to decoded wire funs
    /// per BEAM `=:=`. Distinguishes an absent key (`None`) from an explicitly stored
    /// `undefined` atom (`Some(DetachedTerm::Immediate(ATOM_UNDEFINED))`).
    pub fn pdict_get_exact(
        &mut self,
        atoms: Option<&dreamvm_core_word::AtomTable>,
        key: &DetachedTerm,
    ) -> Option<DetachedTerm> {
        exchange_pdict_entry_exact(&mut self.exec.heap, atoms, key, None)
    }

    /// Inserts or replaces `key => val` in this actor's process dictionary using BEAM
    /// exact equality (`=:=`), returning the previous value (`None` when absent).
    ///
    /// Pass `Some(atoms)` so loaded local closures compare equal to decoded wire funs
    /// per BEAM `=:=`.
    pub fn pdict_put_exact(
        &mut self,
        atoms: Option<&dreamvm_core_word::AtomTable>,
        key: &DetachedTerm,
        val: &DetachedTerm,
    ) -> Option<DetachedTerm> {
        exchange_pdict_entry_exact(&mut self.exec.heap, atoms, key, Some(val))
    }

    /// Returns `true` on the actor's very first `WaitingRecv` park (`!initial_slack_compacted`)
    /// or when parking from `erlang:hibernate/3` / `erts_internal:hibernate/0`.
    #[cfg(feature = "beam")]
    #[inline(always)]
    #[must_use]
    pub fn should_compact_parked_beam_slack(&self) -> bool {
        let uncompacted = match &self.exec.home {
            ExecutionHome::Beam(beam) => !beam.initial_slack_compacted,
            _ => false,
        };
        uncompacted
            || self
                .exec
                .cold_suspended
                .as_ref()
                .is_some_and(|c| c.hibernated.is_some())
    }

    /// Reclaims pre-reserved JIT frame/IC/`x_ext` slack on initial `WaitingRecv` park or
    /// `hibernate`, and sets `initial_slack_compacted = true` so subsequent `WaitingRecv`
    /// hops reuse the retained capacity instead of reallocating it. Later growth past
    /// that window still allocates: saved-register growth widens the backing, and a
    /// receive loop retaining more than the kept headroom shrinks nothing.
    #[cfg(feature = "beam")]
    pub fn compact_parked_beam_slack(&mut self) {
        if let ExecutionHome::Beam(beam) = &mut self.exec.home {
            beam.initial_slack_compacted = true;
            if beam.call_frames.is_empty() {
                if beam.call_frames.capacity() > 0 {
                    beam.call_frames = Vec::new_in(OriginAlloc::new());
                }
            } else if beam.call_frames.capacity() > beam.call_frames.len() + 2 {
                beam.call_frames.shrink_to_fit();
            }
            if beam.catch_frames.is_empty() {
                if beam.catch_frames.capacity() > 0 {
                    beam.catch_frames = Vec::new_in(OriginAlloc::new());
                }
            } else if beam.catch_frames.capacity() > beam.catch_frames.len() + 2 {
                beam.catch_frames.shrink_to_fit();
            }
            if beam.saved_words.is_empty() {
                if beam.saved_words.capacity() > 0 {
                    beam.saved_words = Vec::new_in(OriginAlloc::new());
                }
            } else if beam.saved_words.capacity() > beam.saved_words.len() + 4 {
                beam.saved_words.shrink_to_fit();
            }
            if beam.ic_table.capacity() > 0 && beam.ic_table.iter().all(|&v| v == 0) {
                beam.ic_table = Vec::new_in(OriginAlloc::new());
            }
        }
        let mut needed = self.exec.x_ext.len();
        while needed > 0 && self.exec.x_ext[needed - 1] == RawWord::nil() {
            needed -= 1;
        }
        if needed == 0 {
            if !self.exec.x_ext.is_empty() {
                self.exec.x_ext = empty_x_ext();
            }
        } else if needed < self.exec.x_ext.len() {
            let mut shrunk = Vec::with_capacity_in(needed, OriginAlloc::new());
            shrunk.extend_from_slice(&self.exec.x_ext[..needed]);
            self.exec.x_ext = shrunk.into_boxed_slice();
        }
    }
}

/// Zero-swizzle `[RawWord]` actor state checkpoint (`provenance-and-replay.md` §4.1).
///
/// Because every pointer in `RegionOwner`, `BeamHome`, and `MailboxQueue` uses base-relative
/// `(SpaceId, word_idx)` coordinates rather than raw virtual addresses, capturing and
/// restoring an actor's heap, stack, registers, mailbox, `OffHeapBinTable`, `ColdCustodyTable`,
/// `MailboxSide`, and `ColdSuspendedState` is a pure safe-Rust slice `memcpy` + `Clone` with
/// zero pointer swizzling and full generational GC invariant preservation.
#[cfg(feature = "beam")]
pub struct ActorSliceCheckpoint {
    pub hot: ActorHot,
    pub x_ext: Box<[RawWord]>,
    pub gc_reductions: u32,
    pub young_words: Box<[RawWord]>,
    pub young_cap: usize,
    pub young_mature_limit: usize,
    pub old_words: Arc<[RawWord]>,
    pub old_top: usize,
    pub lit: dreamvm_core_heap::literal_pool::LiteralSnapshot,
    pub bins: dreamvm_core_heap::region::OffHeapBinTable,
    pub cold_custody: dreamvm_core_heap::cold_resources::ColdCustodyTable,
    pub bin_vheap_young: usize,
    pub bin_vheap_old: usize,
    pub bin_vheap_limit: usize,
    pub bin_old_vheap_limit: usize,
    pub needs_gc: bool,
    pub minor_gc_count: u16,
    pub gc_count: u32,
    pub alloc_counter: Option<(u64, usize)>,
    pub process_dict: Box<[(RawWord, RawWord)]>,
    pub group_leader: RawWord,
    pub active_mod_id: u32,
    pub initial_slack_compacted: bool,
    pub ic_table: Box<[u32]>,
    pub saved_words: Box<[RawWord]>,
    pub young_stack_watermark: usize,
    pub call_frames: Box<[CallFrame]>,
    pub catch_frames: Box<[CatchFrame]>,
    pub mailbox_entries: Box<[RawWord]>,
    pub mailbox_markers: [RecvMarkerSlot; RECV_MARKER_SLOTS],
    pub mailbox_unread_count: u32,
    pub mailbox_prio_count: u32,
    mailbox_side: Option<Box<MailboxSide>>,
    pub monitors_raw: Box<[(u64, RawWord, u32)]>,
    pub links: Box<[RawWord]>,
    /// Cold state as captured: [`ColdSuspendedState::try_clone_for_checkpoint`] already
    /// ran at capture and replaced refused slots with their empty values, so re-cloning
    /// this stored snapshot can never refuse again.
    cold_suspended: Option<Box<ColdSuspendedState, OriginAlloc<Processes>>>,
}

#[cfg(feature = "beam")]
impl Clone for ActorSliceCheckpoint {
    fn clone(&self) -> Self {
        let cold_suspended = self
            .cold_suspended
            .as_deref()
            .and_then(ColdSuspendedState::try_clone_for_checkpoint);
        Self {
            hot: self.hot,
            x_ext: self.x_ext.clone(),
            gc_reductions: self.gc_reductions,
            young_words: self.young_words.clone(),
            young_cap: self.young_cap,
            young_mature_limit: self.young_mature_limit,
            old_words: Arc::clone(&self.old_words),
            old_top: self.old_top,
            lit: self.lit.clone(),
            bins: self.bins.clone(),
            cold_custody: self.cold_custody.clone(),
            bin_vheap_young: self.bin_vheap_young,
            bin_vheap_old: self.bin_vheap_old,
            bin_vheap_limit: self.bin_vheap_limit,
            bin_old_vheap_limit: self.bin_old_vheap_limit,
            needs_gc: self.needs_gc,
            minor_gc_count: self.minor_gc_count,
            gc_count: self.gc_count,
            alloc_counter: self.alloc_counter,
            process_dict: self.process_dict.clone(),
            group_leader: self.group_leader,
            active_mod_id: self.active_mod_id,
            initial_slack_compacted: self.initial_slack_compacted,
            ic_table: self.ic_table.clone(),
            saved_words: self.saved_words.clone(),
            young_stack_watermark: self.young_stack_watermark,
            call_frames: self.call_frames.clone(),
            catch_frames: self.catch_frames.clone(),
            mailbox_entries: self.mailbox_entries.clone(),
            mailbox_markers: self.mailbox_markers,
            mailbox_unread_count: self.mailbox_unread_count,
            mailbox_prio_count: self.mailbox_prio_count,
            mailbox_side: self.mailbox_side.clone(),
            monitors_raw: self.monitors_raw.clone(),
            links: self.links.clone(),
            cold_suspended,
        }
    }
}

impl Actor {
    /// Whether system signals (`'DOWN'`, timers, port messages) must preserve this actor's
    /// active or queued [`observability::CausalToken`].
    #[inline(always)]
    #[must_use]
    pub fn should_preserve_causal(&self) -> bool {
        (self.hot.gates & gate_bits::SEQ_CAUSAL) != 0 || self.exec.mailbox.has_causal_tokens()
    }

    /// Captures a zero-swizzle `[RawWord]` slice checkpoint of this BEAM actor, or returns
    /// `None` if the actor runs a non-BEAM home or has transient in-flight continuations.
    #[cfg(feature = "beam")]
    #[must_use]
    pub fn capture_slice_checkpoint(&self) -> Option<ActorSliceCheckpoint> {
        let ExecutionHome::Beam(beam) = &self.exec.home else {
            return None;
        };
        let cold_suspended = match self.exec.cold_suspended.as_deref() {
            Some(cold) => Some(cold.try_clone_for_checkpoint()?),
            None => None,
        };
        let heap = &self.exec.heap;
        let young_top = heap.young_top.min(heap.young.len());
        let young_words: Box<[RawWord]> = heap.young[..young_top].into();
        let old_slice = heap.old.as_slice();
        let old_top = heap.old_top.min(old_slice.len());
        let old_words: Arc<[RawWord]> = Arc::from(&old_slice[..old_top]);
        let process_dict: Box<[(RawWord, RawWord)]> = heap.process_dict_slice().into();
        let monitors_raw: Box<[(u64, RawWord, u32)]> = self
            .exec
            .monitors
            .iter()
            .map(|m| (m.monitor_ref, m.observer_pid, m.named_target_atom))
            .collect();
        Some(ActorSliceCheckpoint {
            hot: self.hot,
            x_ext: self.exec.x_ext[..].into(),
            gc_reductions: self.exec.gc_reductions,
            young_words,
            young_cap: heap.young.len(),
            young_mature_limit: heap.young_mature_limit,
            old_words,
            old_top,
            lit: heap.lit.clone(),
            bins: heap.bins.clone(),
            cold_custody: heap.cold.clone(),
            bin_vheap_young: heap.bin_vheap_young,
            bin_vheap_old: heap.bin_vheap_old,
            bin_vheap_limit: heap.bin_vheap_limit,
            bin_old_vheap_limit: heap.bin_old_vheap_limit,
            needs_gc: heap.needs_gc,
            minor_gc_count: heap.minor_gc_count,
            gc_count: heap.gc_count,
            alloc_counter: heap.alloc_counter_snapshot(),
            process_dict,
            group_leader: heap.group_leader,
            active_mod_id: beam.active_mod_id,
            initial_slack_compacted: beam.initial_slack_compacted,
            ic_table: beam.ic_table[..].into(),
            saved_words: beam.saved_words[..].into(),
            young_stack_watermark: beam.young_stack_watermark,
            call_frames: beam.call_frames[..].into(),
            catch_frames: beam.catch_frames[..].into(),
            mailbox_entries: self.exec.mailbox.entries[..].into(),
            mailbox_markers: self.exec.mailbox.markers(),
            mailbox_unread_count: self.exec.mailbox.unread_count,
            mailbox_prio_count: self.exec.mailbox.prio_count,
            mailbox_side: self.exec.mailbox.side.clone(),
            monitors_raw,
            links: self.exec.links[..].into(),
            cold_suspended,
        })
    }

    /// Restores a previously captured [`ActorSliceCheckpoint`] in-place via zero-swizzle
    /// `[RawWord]` `copy_from_slice` and `OldSpace::from_shared`.
    ///
    /// The checkpoint supplies the hot prefix, heap and mailbox coordinates, and BEAM
    /// frame state verbatim; the caller owns their coherence with the capturing
    /// scheduler. `code_lookup` is the authoritative module resolution for
    /// `ckpt.active_mod_id`: `None` is accepted only while this actor already runs
    /// that same module id, any pid or module mismatch returns `false` without
    /// touching the actor, and scheduler-owned state (run queues, timer wheel) stays
    /// the caller's to restore alongside.
    #[cfg(feature = "beam")]
    pub fn restore_slice_checkpoint(
        &mut self,
        ckpt: &ActorSliceCheckpoint,
        code_lookup: impl FnOnce(u32) -> Option<Arc<CodeModule>>,
    ) -> bool {
        if self.hot.pid != ckpt.hot.pid {
            return false;
        }
        let ExecutionHome::Beam(beam) = &mut self.exec.home else {
            return false;
        };
        if let Some(m) = code_lookup(ckpt.active_mod_id) {
            beam.module = m;
            beam.active_mod_id = ckpt.active_mod_id;
        } else if beam.active_mod_id != ckpt.active_mod_id {
            return false;
        }
        let cloned_cold = match ckpt.cold_suspended.as_deref() {
            Some(c) => {
                let Some(cloned) = c.try_clone_for_checkpoint() else {
                    return false;
                };
                Some(cloned)
            }
            None => None,
        };

        self.hot = ckpt.hot;
        self.exec.gc_reductions = ckpt.gc_reductions;
        if ckpt.x_ext.is_empty() {
            self.exec.x_ext = empty_x_ext();
        } else {
            let mut ext = Vec::with_capacity_in(ckpt.x_ext.len(), OriginAlloc::new());
            ext.extend_from_slice(&ckpt.x_ext);
            self.exec.x_ext = ext.into_boxed_slice();
        }

        let heap = &mut self.exec.heap;
        let target_young_cap = ckpt.young_cap.max(ckpt.young_words.len());
        heap.young.resize(target_young_cap, RawWord::nil());
        heap.young[..ckpt.young_words.len()].copy_from_slice(&ckpt.young_words);
        heap.young[ckpt.young_words.len()..].fill(RawWord::nil());
        heap.young_top = ckpt.young_words.len();
        heap.young_mature_limit = ckpt.young_mature_limit.min(heap.young_top);
        heap.old = dreamvm_core_heap::region::OldSpace::from_shared(Arc::clone(&ckpt.old_words));
        heap.old_top = ckpt.old_top;
        heap.lit = ckpt.lit.clone();
        heap.bins = ckpt.bins.clone();
        heap.cold = ckpt.cold_custody.clone();
        heap.bin_vheap_young = ckpt.bin_vheap_young;
        heap.bin_vheap_old = ckpt.bin_vheap_old;
        heap.bin_vheap_limit = ckpt.bin_vheap_limit;
        heap.bin_old_vheap_limit = ckpt.bin_old_vheap_limit;
        heap.needs_gc = ckpt.needs_gc;
        heap.minor_gc_count = ckpt.minor_gc_count;
        heap.gc_count = ckpt.gc_count;
        heap.restore_alloc_counter(ckpt.alloc_counter);
        heap.group_leader = ckpt.group_leader;
        let _ = heap.take_process_dict();
        if !ckpt.process_dict.is_empty() {
            heap.process_dict_vec_mut()
                .extend_from_slice(&ckpt.process_dict);
        }
        self.hot.young_top = heap.young_used() as u32;
        self.hot.young_limit = heap.young_alloc_limit() as u32;

        beam.initial_slack_compacted = ckpt.initial_slack_compacted;
        beam.ic_table.clear();
        beam.ic_table.extend_from_slice(&ckpt.ic_table);
        beam.saved_words.clear();
        beam.saved_words.extend_from_slice(&ckpt.saved_words);
        beam.call_frames.clear();
        beam.call_frames.extend_from_slice(&ckpt.call_frames);
        let frame_base = beam
            .call_frames
            .last()
            .map_or(0, |f| f.saved_base as usize)
            .min(beam.saved_words.len());
        beam.young_stack_watermark = ckpt.young_stack_watermark.min(frame_base);
        beam.catch_frames.clear();
        beam.catch_frames.extend_from_slice(&ckpt.catch_frames);
        self.hot.y_top = beam.saved_words.len() as u32;

        self.exec.mailbox.entries.clear();
        self.exec
            .mailbox
            .entries
            .extend_from_slice(&ckpt.mailbox_entries);
        self.exec.mailbox.set_markers(ckpt.mailbox_markers);
        self.exec.mailbox.unread_count = ckpt.mailbox_unread_count;
        self.exec.mailbox.prio_count = ckpt.mailbox_prio_count;
        self.exec.mailbox.side = ckpt.mailbox_side.clone();

        self.exec.monitors.clear();
        for &(monitor_ref, observer_pid, named_target_atom) in &ckpt.monitors_raw {
            self.exec.monitors.push(MonitorEntry {
                monitor_ref,
                observer_pid,
                named_target_atom,
            });
        }
        self.exec.links.clear();
        self.exec.links.extend_from_slice(&ckpt.links);
        self.exec.cold_suspended = cloned_cold;
        true
    }

    /// The native kind and park state to publish for this actor, or `None` for a BEAM
    /// process. A native home parked under a same-pid BEAM apply is still native, whereas
    /// a BEAM process temporarily inside a native callback or reentrant BIF remains BEAM.
    #[must_use]
    pub fn native_state(&self) -> Option<(kernel::NativeKind, kernel::NativePending)> {
        use kernel::{NativeKind, NativePending};
        let root_frame = self
            .exec
            .cold_suspended
            .as_ref()
            .and_then(|c| c.caller_frames.first());
        let (home, suspended) = match root_frame {
            #[cfg(feature = "beam")]
            Some(ParkedActivation::Beam(_)) => return None,
            Some(ParkedActivation::Native(n)) => (&n.native, true),
            None => (&self.exec.home, false),
        };
        let kind = match home {
            #[cfg(feature = "beam")]
            ExecutionHome::Beam(_) => return None,
            ExecutionHome::RustAsync(_) => NativeKind::RustHome,
            ExecutionHome::RustFuture(_) => NativeKind::RustFuture,
            ExecutionHome::RustService(_) => NativeKind::RustService,
            ExecutionHome::RustFiber(_) => NativeKind::RustFiber,
            ExecutionHome::RustThread(_) => NativeKind::RustThread,
        };
        let pending = if suspended {
            NativePending::Trap
        } else if matches!(
            self.hot.status,
            ActorStatus::WaitingRecv | ActorStatus::WaitingTimer | ActorStatus::WaitingNative
        ) {
            NativePending::Await
        } else {
            NativePending::None
        };
        Some((kind, pending))
    }

    #[cfg(feature = "beam")]
    pub fn new_beam(
        pid: RawWord,
        module: Arc<CodeModule>,
        young_cap: usize,
        old_cap: usize,
    ) -> Self {
        let heap = RegionOwner::with_literals(young_cap, old_cap, module.literal_pool.clone());
        Self::new_beam_with_heap(pid, module, heap)
    }

    #[cfg(feature = "beam")]
    pub fn new_beam_with_heap(pid: RawWord, module: Arc<CodeModule>, heap: RegionOwner) -> Self {
        let young_top = heap.young_used() as u32;
        let young_limit = heap.young_alloc_limit() as u32;
        Self {
            hot: ActorHot {
                pid,
                status: ActorStatus::Runnable,
                home_tag: HomeTag::Beam,
                cold_flag: 0,
                trap_exit: false,
                gates: 0,
                pc: 0,
                reds: CONTEXT_REDS,
                total_reds: 0,
                active_timer: TimerToken::NONE,
                reply_alias_token: (pid.0 >> 8) ^ 0xA5A5_0001,
                young_top,
                young_limit,
                msg_head: 0,
                save_cursor: 0,
                x: [RawWord::nil(); 6],
                y_top: 0,
                x_live: 1,
                run_link_prev: u32::MAX,
                run_link_next: u32::MAX,
            },
            exec: ActorColdExec {
                x_ext: empty_x_ext(),
                heap,
                mailbox: MailboxQueue::new(),
                monitors: Vec::new_in(OriginAlloc::new()),
                links: Vec::new_in(OriginAlloc::new()),
                cold_suspended: None,
                home: ExecutionHome::Beam(BeamHome {
                    module,
                    active_mod_id: u32::MAX,
                    initial_slack_compacted: false,
                    ic_table: Vec::new_in(OriginAlloc::new()),
                    call_frames: Vec::new_in(OriginAlloc::new()),
                    catch_frames: Vec::new_in(OriginAlloc::new()),
                    saved_words: Vec::new_in(OriginAlloc::new()),
                    young_stack_watermark: 0,
                }),
                gc_reductions: 0,
            },
        }
    }

    pub fn new_rust_async(
        pid: RawWord,
        body: Box<dyn AsyncActorBody>,
        young_cap: usize,
        old_cap: usize,
    ) -> Self {
        Self::new_with_home(
            pid,
            HomeTag::RustAsync,
            ExecutionHome::RustAsync(body),
            young_cap,
            old_cap,
        )
    }

    /// Builds an actor from a hot dispatch tag and an execution home supplied
    /// independently. The caller must pass the matching combination, a
    /// [`HomeTag::RustAsync`] tag with an `ExecutionHome::RustAsync` home, a
    /// [`HomeTag::RustFiber`] tag with an `ExecutionHome::RustFiber` home, and so
    /// on, as every in-tree spawner does; a mismatching pair misroutes dispatch.
    /// The Young counters narrow the heap's `usize` quantities to the hot prefix's
    /// `u32` fields (heaps are far below `2^32` words).
    pub fn new_with_home(
        pid: RawWord,
        home_tag: HomeTag,
        home: ExecutionHome,
        young_cap: usize,
        old_cap: usize,
    ) -> Self {
        Self {
            hot: ActorHot {
                pid,
                status: ActorStatus::Runnable,
                home_tag,
                cold_flag: 0,
                trap_exit: matches!(&home, ExecutionHome::RustService(svc) if svc.trap_exit()),
                gates: 0,
                pc: 0,
                reds: CONTEXT_REDS,
                total_reds: 0,
                active_timer: TimerToken::NONE,
                reply_alias_token: (pid.0 >> 8) ^ 0xA5A5_0001,
                young_top: 0,
                young_limit: young_cap as u32,
                msg_head: 0,
                save_cursor: 0,
                x: [RawWord::nil(); 6],
                y_top: 0,
                x_live: 0,
                run_link_prev: u32::MAX,
                run_link_next: u32::MAX,
            },
            exec: ActorColdExec {
                x_ext: empty_x_ext(),
                heap: RegionOwner::with_capacity(young_cap, old_cap),
                mailbox: MailboxQueue::new(),
                monitors: Vec::new_in(OriginAlloc::new()),
                links: Vec::new_in(OriginAlloc::new()),
                cold_suspended: None,
                home,
                gc_reductions: 0,
            },
        }
    }

    /// `true` when this actor must stay on one scheduler: it is suspended in a
    /// continuation, or it is a fiber home, checked on both the hot dispatch tag and
    /// the stored execution home, which the constructor receives independently.
    #[inline(always)]
    pub fn is_scheduler_pinned(&self) -> bool {
        (self.hot.gates & gate_bits::SUSPENDED_CONT) != 0
            || matches!(self.hot.home_tag, HomeTag::RustFiber)
            || matches!(self.exec.home, ExecutionHome::RustFiber(_))
    }

    /// Whether this actor currently owns any in-flight `CallWaitEntry`s.
    #[inline(always)]
    #[must_use]
    pub fn has_active_call_waits(&self) -> bool {
        self.exec
            .cold_suspended
            .as_ref()
            .is_some_and(|c| !c.call_waits.is_empty())
    }

    /// Activation identifier of the currently active native frame, or `None` when running BEAM.
    #[inline]
    #[must_use]
    pub fn active_activation_id(&self) -> Option<u64> {
        match &self.exec.home {
            #[cfg(feature = "beam")]
            ExecutionHome::Beam(_) => None,
            ExecutionHome::RustAsync(_) | ExecutionHome::RustService(_) => Some(0),
            ExecutionHome::RustFuture(fh) => Some(fh.activation_id),
            ExecutionHome::RustFiber(fib) => Some(fib.activation_id),
            ExecutionHome::RustThread(th) => Some(th.bridge.activation_id),
        }
    }

    /// Delivers a shard-managed `$gen_call` outcome to the target `FiberHome` activation.
    pub fn deliver_fiber_call_outcome(&mut self, activation_id: u64, outcome: CallWaitOutcome) {
        if let ExecutionHome::RustFiber(fib) = &mut self.exec.home
            && fib.activation_id == activation_id
        {
            fib.call_outcome = Some(outcome);
            return;
        }
        if let Some(cold) = self.exec.cold_suspended.as_mut() {
            for frame in &mut cold.caller_frames {
                match frame {
                    ParkedActivation::Native(n)
                        if n.activation_id == activation_id
                            && matches!(n.native, ExecutionHome::RustFiber(_)) =>
                    {
                        if let ExecutionHome::RustFiber(fib) = &mut n.native {
                            fib.call_outcome = Some(outcome);
                        }
                        return;
                    }
                    ParkedActivation::Native(_) => {}
                    #[cfg(feature = "beam")]
                    ParkedActivation::Beam(_) => {}
                }
            }
        }
    }

    /// Reclaims `self.exec.cold_suspended` back to `None` once all cold state is quiescent.
    pub fn reclaim_cold_if_quiescent(&mut self) {
        if self
            .exec
            .cold_suspended
            .as_deref()
            .is_some_and(ColdSuspendedState::is_quiescent)
        {
            self.exec.cold_suspended = None;
            self.hot.cold_flag = 0;
        }
    }

    #[inline(always)]
    pub fn pid(&self) -> RawWord {
        self.hot.pid
    }

    #[inline(always)]
    pub fn status(&self) -> ActorStatus {
        self.hot.status
    }

    /// Reads `X(idx)` from the saved register window; registers outside it are `nil`.
    #[inline(always)]
    pub fn reg(&self, idx: usize) -> RawWord {
        match self.hot.x.get(idx) {
            Some(&w) => w,
            None => self
                .exec
                .x_ext
                .get(idx - INLINE_X_REGS)
                .copied()
                .unwrap_or(RawWord::nil()),
        }
    }

    /// Writes `X(idx)` between turns, widening the saved window to cover it. Indices
    /// at or past `MAX_X_REGS` are ignored; [`Self::reserve_x_regs`] clamps its
    /// request the same way.
    #[inline]
    pub fn set_reg(&mut self, idx: usize, val: RawWord) {
        if let Some(slot) = self.hot.x.get_mut(idx) {
            *slot = val;
        } else if idx < MAX_X_REGS {
            self.reserve_x_regs(idx + 1);
            if let Some(slot) = self.exec.x_ext.get_mut(idx - INLINE_X_REGS) {
                *slot = val;
            }
        }
    }

    /// Registers in the saved window: `X0..X(window - 1)`.
    #[inline(always)]
    pub fn x_window(&self) -> usize {
        INLINE_X_REGS + self.exec.x_ext.len()
    }

    /// The words a BEAM process's stack occupies at the end of its heap block in
    /// OTP's layout; see `stack_words`.
    #[must_use]
    pub fn stack_words(&self) -> usize {
        match &self.exec.home {
            #[cfg(feature = "beam")]
            ExecutionHome::Beam(beam) => stack_words(&beam.saved_words, &beam.call_frames),
            _ => 0,
        }
    }

    /// Delivers `payload` as a message onto this process's heap.
    pub fn materialize_message(&mut self, payload: DetachedTerm) -> RawWord {
        payload.materialize_message(&mut self.exec.heap)
    }

    /// Widens the saved window to at least `window` registers (`nil`-filled).
    pub fn reserve_x_regs(&mut self, window: usize) {
        let window = window.min(MAX_X_REGS);
        if window > self.x_window() {
            let mut ext = Vec::with_capacity_in(window - INLINE_X_REGS, OriginAlloc::new());
            ext.extend_from_slice(&self.exec.x_ext);
            ext.resize(window - INLINE_X_REGS, RawWord::nil());
            self.exec.x_ext = ext.into_boxed_slice();
        }
    }

    /// Collects all live roots across `hot.x`, `exec.x_ext`, `mailbox`, `process_dict`, and `BeamHome` /
    /// `AsyncActorBody` and runs `RegionOwner::collect_minor`.
    pub fn collect_minor_all(&mut self, overflow: Option<&OverflowScratch>) -> MinorGcStats {
        self.with_all_roots(|heap, roots| heap.collect_minor(roots, overflow))
    }

    fn clear_all_ic_tables(&mut self) {
        #[cfg(feature = "beam")]
        {
            if let ExecutionHome::Beam(beam) = &mut self.exec.home {
                beam.ic_table.fill(0);
            }
            if let Some(cold) = self.exec.cold_suspended.as_mut() {
                for frame in &mut cold.caller_frames {
                    if let ParkedActivation::Beam(b) = frame {
                        b.beam.ic_table.fill(0);
                    }
                }
            }
        }
    }

    /// Runs a full / major collection across `Young` + `Old`, optionally shrinking slab capacities
    /// (`erlang:garbage_collect/0` and `erlang:hibernate/3`).
    pub fn collect_full_all(
        &mut self,
        overflow: Option<&OverflowScratch>,
        shrink_to_live: bool,
    ) -> MinorGcStats {
        self.clear_all_ic_tables();
        self.with_all_roots(|heap, roots| heap.collect_full(roots, overflow, shrink_to_live))
    }

    /// Copies what this process names in the literal area being released onto its old
    /// heap after a full sweep, if anything it can reach names the area, as OTP's
    /// copy-literals collection does (`erts_garbage_collect_literals`). This is the
    /// whole answer for a process with no BEAM home; a BEAM process answers through
    /// its scheduler, which follows OTP's request phases.
    pub fn copy_literal_area_all(&mut self, area: &ActiveLiteralArea, old_block_words: usize) {
        let mut referenced = false;
        self.with_all_roots(|heap, roots| {
            let mut all = roots.to_vec();
            heap.push_meta_roots(&mut all);
            referenced = heap.references_literal_area(&all, area);
            MinorGcStats::default()
        });
        if referenced {
            self.clear_all_ic_tables();
            let mut reds = 0;
            self.with_all_roots(|heap, roots| {
                let stats = heap.collect_full(roots, None, false);
                let live = heap.young_top + heap.old_top;
                let mut all = roots.to_vec();
                let meta_at = all.len();
                heap.push_meta_roots(&mut all);
                heap.copy_literal_area(&mut all, area, old_block_words);
                roots.copy_from_slice(&all[..meta_at]);
                heap.write_back_meta_roots(&all[meta_at..]);
                // The full sweep's cost and the copy's, as
                // `erts_garbage_collect_literals` (erl_gc.c) adds them.
                reds = dreamvm_core_heap::gc_cost(live, 0)
                    .saturating_add(dreamvm_core_heap::gc_cost(heap.young_top + area.len(), 0));
                stats
            });
            let cold = self.cold_mut();
            cold.literal_copy_reds = cold.literal_copy_reds.saturating_add(reds);
        }
    }

    /// Runs `collect` over this process's heap with every external root the actor holds, and
    /// writes the roots back (`heap.group_leader` and `heap.process_dict` are traced directly
    /// inside `RegionOwner::collect_*_visit`).
    fn with_all_roots(
        &mut self,
        collect: impl FnOnce(&mut RegionOwner, &mut [RawWord]) -> MinorGcStats,
    ) -> MinorGcStats {
        let window = self.x_window();
        let mut roots: Vec<RawWord> = Vec::with_capacity(window + 16);
        roots.extend_from_slice(&self.hot.x);
        roots.extend_from_slice(&self.exec.x_ext);

        let mbox_start = roots.len();
        self.exec
            .mailbox
            .push_live_roots(self.hot.msg_head, &mut roots);
        let mbox_end = roots.len();

        let home_start = roots.len();
        push_home_roots(&mut self.exec.home, &mut roots);
        let home_end = roots.len();

        let cont_start = roots.len();
        if let Some(cold) = self.exec.cold_suspended.as_mut() {
            for frame in &mut cold.caller_frames {
                push_parked_activation_roots(frame, &mut roots);
            }
            if let Some(staged) = cold.staged_native_entry.as_ref() {
                roots.extend_from_slice(&staged.call_site.orig_args);
            }
        }
        let cont_end = roots.len();

        let mut seq_label_slot: Option<usize> = None;
        let mut parked_slot: Option<usize> = None;
        let mut step_slot: Option<(usize, usize)> = None;
        if let Some(cold) = self.exec.cold_suspended.as_mut() {
            if let Some(tok) = cold.seq_token.as_ref() {
                seq_label_slot = Some(roots.len());
                roots.push(tok.label);
                // A token that arrived over distribution names a remote sender, a
                // boxed external pid on this heap.
                roots.push(tok.sender);
            }
            if let Some(parked) = cold.parked_bif.as_mut() {
                parked_slot = Some(roots.len());
                parked.visit_roots(&mut |word| roots.push(*word));
            }
            // A deferred service apply's arguments are actor-heap words the next
            // service turn runs the apply with.
            if let Some(crate::homes::ServiceTurnStep::ApplyBeam { args, .. }) =
                cold.pending_service_step.as_ref()
            {
                let start = roots.len();
                roots.extend_from_slice(args);
                step_slot = Some((start, args.len()));
            }
        }

        let stats = collect(&mut self.exec.heap, &mut roots);

        self.hot.x.copy_from_slice(&roots[..INLINE_X_REGS]);
        self.exec
            .x_ext
            .copy_from_slice(&roots[INLINE_X_REGS..window]);
        self.exec
            .mailbox
            .write_back_live_roots(self.hot.msg_head, &roots[mbox_start..mbox_end]);
        let mut cur = home_start;
        write_back_home_roots(&mut self.exec.home, &roots[..home_end], &mut cur);
        if let Some(cold) = self.exec.cold_suspended.as_mut() {
            let mut ccur = cont_start;
            for frame in &mut cold.caller_frames {
                write_back_parked_activation_roots(frame, &roots[..cont_end], &mut ccur);
            }
            if let Some(staged) = cold.staged_native_entry.as_mut() {
                let n = staged.call_site.orig_args.len();
                staged
                    .call_site
                    .orig_args
                    .copy_from_slice(&roots[ccur..ccur + n]);
            }
            if let (Some(slot_idx), Some(tok)) = (seq_label_slot, cold.seq_token.as_mut()) {
                tok.label = roots[slot_idx];
                tok.sender = roots[slot_idx + 1];
            }
            if let (Some(at), Some(parked)) = (parked_slot, cold.parked_bif.as_mut()) {
                parked.write_back_roots(&roots[at..]);
            }
            if let (
                Some((start, len)),
                Some(crate::homes::ServiceTurnStep::ApplyBeam { args, .. }),
            ) = (step_slot, cold.pending_service_step.as_mut())
            {
                debug_assert_eq!(args.len(), len);
                args.copy_from_slice(&roots[start..start + len]);
            }
        }
        self.hot.young_top = self.exec.heap.young_used() as u32;
        self.hot.young_limit = self.exec.heap.young_alloc_limit() as u32;
        stats
    }

    /// The `{Module, Function, Arity}` of the BIF this process is parked in.
    ///
    /// A `running` trace reports it in the `out` event when the BIF yields and
    /// the `in` event when it resumes, as OTP reports a trapping BIF.
    pub fn parked_bif_mfa(&self) -> Option<(u32, u32, u8)> {
        self.exec
            .cold_suspended
            .as_ref()?
            .parked_bif
            .as_ref()
            .map(|parked| parked.mfa)
    }

    pub fn invalidate_reply_alias(&mut self) {
        self.hot.reply_alias_token = self.hot.reply_alias_token.wrapping_add(1);
    }

    /// Takes what this process's collections cost and its slice has not paid
    /// ([`ActorColdExec::gc_reductions`]) from what is left of the slice, at most
    /// all of it, as OTP's `BUMP_REDS` leaves `fcalls` at zero (bif.h).
    pub fn bill_unpaid_collections(&mut self) {
        let cost = core::mem::take(&mut self.exec.gc_reductions);
        self.hot.reds = self.hot.reds.saturating_sub(cost);
    }

    /// Takes the reductions this turn charged past its slice
    /// ([`ColdSuspendedState::reductions_overdraft`]).
    pub fn take_reductions_overdraft(&mut self) -> u64 {
        self.exec
            .cold_suspended
            .as_mut()
            .map_or(0, |cold| core::mem::take(&mut cold.reductions_overdraft))
    }

    /// Takes the turn's reductions that do not count toward the process's
    /// ([`ColdSuspendedState::virtual_reds`]).
    pub fn take_virtual_reds(&mut self) -> u32 {
        self.exec
            .cold_suspended
            .as_mut()
            .map_or(0, |cold| core::mem::take(&mut cold.virtual_reds))
    }

    #[inline]
    pub fn cold_mut(&mut self) -> &mut ColdSuspendedState {
        self.exec
            .cold_suspended
            .get_or_insert_with(ColdSuspendedState::new_empty)
    }

    pub fn register_outbound_monitor(&mut self, mon_ref: u64, target_pid: RawWord) {
        self.cold_mut()
            .outbound_monitors
            .push(OriginMonitor::by_id(mon_ref, target_pid));
    }

    pub fn remove_outbound_monitor(&mut self, mon_ref: u64) -> Option<OriginMonitor> {
        let cold = self.exec.cold_suspended.as_mut()?;
        let pos = cold
            .outbound_monitors
            .iter()
            .position(|m| m.monitor_ref == mon_ref)?;
        Some(cold.outbound_monitors.swap_remove(pos))
    }

    pub fn mark_monitor_flushed(&mut self, mon_ref: u64) {
        self.cold_mut().flushed_monitors.insert(mon_ref);
    }

    pub fn take_flushed_monitor(&mut self, mon_ref: u64) -> bool {
        let Some(cold) = self.exec.cold_suspended.as_mut() else {
            return false;
        };
        cold.flushed_monitors.take(mon_ref)
    }

    /// Whether `mon_ref` is flushed, leaving the mark in place so every later
    /// duplicate `DOWN` still finds it.
    #[must_use]
    pub fn has_flushed_monitor(&self, mon_ref: u64) -> bool {
        self.exec
            .cold_suspended
            .as_ref()
            .is_some_and(|cold| cold.flushed_monitors.contains(mon_ref))
    }

    pub fn register_alias(&mut self, alias_ref: u64) {
        self.cold_mut().active_aliases.push(alias_ref);
    }

    pub fn deactivate_alias(&mut self, alias_ref: u64) -> bool {
        let Some(cold) = self.exec.cold_suspended.as_mut() else {
            return false;
        };
        // An `explicit_unalias` monitor alias stays active across `DOWN` and `demonitor` until `unalias/1`.
        if cold.explicit_unalias_aliases.contains(&alias_ref) {
            return false;
        }
        let Some(pos) = cold.active_aliases.iter().position(|&r| r == alias_ref) else {
            return false;
        };
        cold.active_aliases.swap_remove(pos);
        cold.monitor_reply_demonitor
            .retain(|&(r, _)| r != alias_ref);
        true
    }

    /// Accepts a reply through `alias_ref` if it is active. A one-shot alias is
    /// consumed, and with it the monitor made by `monitor/3`, whose target is
    /// returned for the caller to demonitor. A `DOWN` already in flight is dropped
    /// when it folds, as the process no longer holds the monitor.
    pub fn consume_or_check_alias(&mut self, alias_ref: u64) -> (bool, Option<RawWord>) {
        if let Some((_, live_gen, _)) = self.hot.pid.as_pid()
            && !alias_matches_generation(alias_ref, live_gen)
        {
            return (false, None);
        }
        let Some(cold) = self.exec.cold_suspended.as_mut() else {
            return (false, None);
        };
        let Some(pos) = cold.active_aliases.iter().position(|&r| r == alias_ref) else {
            return (false, None);
        };
        let mut auto_demon_target = None;
        if (alias_ref & ALIAS_ONESHOT_REPLY_FLAG) != 0 {
            cold.active_aliases.swap_remove(pos);
            if let Some(mpos) = cold
                .monitor_reply_demonitor
                .iter()
                .position(|&(r, _)| r == alias_ref)
            {
                let (_, target) = cold.monitor_reply_demonitor.swap_remove(mpos);
                if let Some(opos) = cold
                    .outbound_monitors
                    .iter()
                    .position(|m| m.monitor_ref == alias_ref)
                {
                    cold.outbound_monitors.swap_remove(opos);
                }
                if !cold.prio_monitors.is_empty() {
                    cold.prio_monitors.retain(|&r| r != alias_ref);
                }
                if !cold.monitor_tags.is_empty() {
                    cold.monitor_tags.retain(|(r, _)| *r != alias_ref);
                }
                auto_demon_target = Some(target);
            }
        }
        (true, auto_demon_target)
    }

    /// Whether the process takes priority messages
    /// ([`ColdSuspendedState::priority_messages`]).
    pub fn priority_messages(&self) -> bool {
        self.exec
            .cold_suspended
            .as_ref()
            .is_some_and(|cold| cold.priority_messages())
    }

    /// Drops the priority mark of a monitor that fired or was removed; reports whether it
    /// had one.
    pub fn take_prio_monitor(&mut self, monitor_ref: u64) -> bool {
        let Some(cold) = self.exec.cold_suspended.as_mut() else {
            return false;
        };
        let before = cold.prio_monitors.len();
        cold.prio_monitors.retain(|&r| r != monitor_ref);
        cold.prio_monitors.len() != before
    }

    /// Removes `other` from the priority-link set, returning whether the link to it
    /// carried `link/2`'s `priority` option.
    pub fn take_prio_link(&mut self, other: RawWord) -> bool {
        let Some(cold) = self.exec.cold_suspended.as_mut() else {
            return false;
        };
        let Some(pos) = cold.prio_links.iter().position(|&p| p == other) else {
            return false;
        };
        cold.prio_links.swap_remove(pos);
        true
    }

    pub fn set_exit_term(&mut self, term: DetachedTerm) {
        self.cold_mut().exit_term = Some(term);
    }

    pub fn take_exit_term(&mut self) -> Option<DetachedTerm> {
        self.exec.cold_suspended.as_mut()?.exit_term.take()
    }

    /// Returns `true` when a non-hibernated `BeamHome` actor is suspended at a clauseless
    /// `receive after Ms -> ... end` (`timer:sleep/1`) or `receive after infinity -> ... end`,
    /// where `erlc` emits `{wait_timeout, {f, SelfPc}, _}` / `{wait, {f, SelfPc}}` with no
    /// `loop_rec` clauses so incoming mailbox messages must NOT cancel the timer or wake early.
    #[inline]
    pub fn is_clauseless_beam_wait(&self) -> bool {
        #[cfg(feature = "beam")]
        {
            if let Some(cold) = self.exec.cold_suspended.as_ref() {
                // A caller parked on another process's `process_info` reply waits for
                // that reply only.
                if cold.process_info_wait.is_some() || cold.trace_change_wait.is_some() {
                    return true;
                }
                if cold.hibernated.is_some() {
                    return false;
                }
            }
            let ExecutionHome::Beam(beam) = &self.exec.home else {
                return false;
            };
            let Some(insn) = beam.module.insns.get(self.hot.pc as usize) else {
                return false;
            };
            let op = insn.op_byte();
            (op == Opcode::BWait as u8 || op == Opcode::BWaitTimeout as u8)
                && insn.imm_u32() == self.hot.pc
        }
        #[cfg(not(feature = "beam"))]
        {
            false
        }
    }

    #[inline(always)]
    pub fn wake_on_message(&mut self, wheel: &mut LocalTimerWheel) -> bool {
        if matches!(
            self.hot.status,
            ActorStatus::WaitingRecv | ActorStatus::WaitingTimer
        ) && self.is_clauseless_beam_wait()
        {
            return false;
        }
        if self.exec.cold_suspended.as_ref().is_some_and(|c| {
            c.parked_on_busy_port || c.parked_on_code_op || c.parked_on_internal_wait
        }) {
            return false;
        }
        if let Some(cold) = self.exec.cold_suspended.as_mut()
            && self.hot.status != ActorStatus::Suspended
        {
            cold.hibernated = None;
        }
        match self.hot.status {
            ActorStatus::WaitingRecv => {
                self.hot.status = ActorStatus::Runnable;
                true
            }
            ActorStatus::WaitingTimer => {
                if self.hot.active_timer.is_some() {
                    let _ = wheel.cancel(self.hot.active_timer);
                    self.hot.active_timer = TimerToken::NONE;
                }
                self.hot.status = ActorStatus::Runnable;
                true
            }
            ActorStatus::Suspended => {
                self.note_wake_while_suspended();
                false
            }
            _ => false,
        }
    }

    /// Makes a process parked on a code load or similar wait runnable, unless it is
    /// suspended, in which case it becomes runnable when resumed. Returns whether the
    /// caller should enqueue it now.
    pub fn wake_from_park(&mut self) -> bool {
        if let Some(cold) = self.exec.cold_suspended.as_mut() {
            cold.parked_on_code_op = false;
            cold.parked_on_internal_wait = false;
        }
        if self.hot.status == ActorStatus::Suspended {
            if let Some(cold) = self.exec.cold_suspended.as_mut() {
                cold.suspend_prior_status = ActorStatus::Runnable;
                cold.suspend_timer_left = None;
            }
            return false;
        }
        self.hot.status = ActorStatus::Runnable;
        true
    }

    /// Wakes a specific native activation (`(pid, activation_id)`) without disturbing a
    /// child `BeamHome`'s `active_timer` or clearing `parked_on_busy_port`.
    pub fn wake_activation(&mut self, activation_id: u64, wheel: &mut LocalTimerWheel) -> bool {
        if self.active_activation_id() == Some(activation_id) {
            if self.exec.cold_suspended.as_ref().is_some_and(|c| {
                c.parked_on_busy_port || c.parked_on_code_op || c.parked_on_internal_wait
            }) {
                self.cold_mut().active_wake_pending = true;
                return false;
            }
            match self.hot.status {
                ActorStatus::WaitingNative | ActorStatus::WaitingRecv => {
                    self.hot.status = ActorStatus::Runnable;
                    return true;
                }
                ActorStatus::WaitingTimer => {
                    if self.hot.active_timer.is_some() {
                        let _ = wheel.cancel(self.hot.active_timer);
                        self.hot.active_timer = TimerToken::NONE;
                    }
                    self.hot.status = ActorStatus::Runnable;
                    return true;
                }
                ActorStatus::Suspended => {
                    if let Some(cold) = self.exec.cold_suspended.as_mut() {
                        cold.suspend_prior_status = ActorStatus::Runnable;
                        cold.suspend_timer_left = None;
                    }
                    return false;
                }
                ActorStatus::Runnable => {
                    self.cold_mut().active_wake_pending = true;
                    return false;
                }
                ActorStatus::Completed | ActorStatus::Faulted => return false,
            }
        }
        if let Some(cold) = self.exec.cold_suspended.as_mut() {
            for frame in &mut cold.caller_frames {
                match frame {
                    ParkedActivation::Native(n) if n.activation_id == activation_id => {
                        n.wake_pending = true;
                        break;
                    }
                    ParkedActivation::Native(_) => {}
                    #[cfg(feature = "beam")]
                    ParkedActivation::Beam(_) => {}
                }
            }
        }
        false
    }

    /// A message arrived for a suspended process that was waiting in a receive: it
    /// resumes runnable, and a paused `after` timer no longer applies.
    #[cold]
    fn note_wake_while_suspended(&mut self) {
        let Some(cold) = self.exec.cold_suspended.as_mut() else {
            return;
        };
        if !matches!(
            cold.suspend_prior_status,
            ActorStatus::WaitingRecv | ActorStatus::WaitingTimer
        ) {
            return;
        }
        if cold.hibernated.is_some() {
            cold.hibernated = None;
        } else if self.is_clauseless_beam_wait() {
            return;
        }
        let Some(cold) = self.exec.cold_suspended.as_mut() else {
            return;
        };
        cold.suspend_prior_status = ActorStatus::Runnable;
        cold.suspend_timer_left = None;
    }
}

pub fn push_boundary_outcome_roots(outcome: &Option<BoundaryOutcome>, roots: &mut Vec<RawWord>) {
    match outcome {
        Some(BoundaryOutcome::Returned(w)) => roots.push(*w),
        Some(BoundaryOutcome::Caught {
            class,
            reason,
            stacktrace,
        }) => roots.extend([*class, *reason, *stacktrace]),
        None => {}
    }
}

pub fn write_back_boundary_outcome_roots(
    outcome: &mut Option<BoundaryOutcome>,
    roots: &[RawWord],
    cursor: &mut usize,
) {
    match outcome {
        Some(BoundaryOutcome::Returned(w)) => {
            *w = roots[*cursor];
            *cursor += 1;
        }
        Some(BoundaryOutcome::Caught {
            class,
            reason,
            stacktrace,
        }) => {
            *class = roots[*cursor];
            *reason = roots[*cursor + 1];
            *stacktrace = roots[*cursor + 2];
            *cursor += 3;
        }
        None => {}
    }
}

pub fn push_parked_activation_roots(frame: &mut ParkedActivation, roots: &mut Vec<RawWord>) {
    match frame {
        #[cfg(feature = "beam")]
        ParkedActivation::Beam(b) => {
            roots.extend_from_slice(&b.beam.saved_words);
            roots.extend_from_slice(&b.call_site.orig_args);
        }
        ParkedActivation::Native(n) => {
            push_home_roots(&mut n.native, roots);
            push_boundary_outcome_roots(&n.pending_resume, roots);
        }
    }
}

pub fn write_back_parked_activation_roots(
    frame: &mut ParkedActivation,
    roots: &[RawWord],
    cursor: &mut usize,
) {
    match frame {
        #[cfg(feature = "beam")]
        ParkedActivation::Beam(b) => {
            let ns = b.beam.saved_words.len();
            b.beam
                .saved_words
                .copy_from_slice(&roots[*cursor..*cursor + ns]);
            // A GC relocating parked stack words (especially a Full GC evacuating
            // `SPACE_OLD -> SPACE_YOUNG`) may place young pointers below the prior
            // watermark, so reset to `0`; the next minor GC after resume re-advances it.
            b.beam.young_stack_watermark = 0;
            *cursor += ns;
            let na = b.call_site.orig_args.len();
            b.call_site
                .orig_args
                .copy_from_slice(&roots[*cursor..*cursor + na]);
            *cursor += na;
        }
        ParkedActivation::Native(n) => {
            write_back_home_roots(&mut n.native, roots, cursor);
            write_back_boundary_outcome_roots(&mut n.pending_resume, roots, cursor);
        }
    }
}

pub fn push_home_roots(home: &mut ExecutionHome, roots: &mut Vec<RawWord>) {
    match home {
        #[cfg(feature = "beam")]
        ExecutionHome::Beam(beam) => roots.extend_from_slice(&beam.saved_words),
        ExecutionHome::RustAsync(body) => roots.extend_from_slice(body.pinned_roots_mut()),
        ExecutionHome::RustFuture(fh) => roots.extend_from_slice(&fh.pinned_roots),
        ExecutionHome::RustFiber(fib) => {
            roots.extend_from_slice(fib.coro.pinned_roots_mut());
            push_boundary_outcome_roots(&fib.pending_resume, roots);
        }
        ExecutionHome::RustService(_) | ExecutionHome::RustThread(_) => {}
    }
}

pub fn write_back_home_roots(home: &mut ExecutionHome, roots: &[RawWord], cursor: &mut usize) {
    match home {
        #[cfg(feature = "beam")]
        ExecutionHome::Beam(beam) => {
            let n = beam.saved_words.len();
            beam.saved_words
                .copy_from_slice(&roots[*cursor..*cursor + n]);
            // `with_all_roots` may run a Full GC (`SPACE_OLD -> SPACE_YOUNG`),
            // so reset `young_stack_watermark` to `0`.
            beam.young_stack_watermark = 0;
            *cursor += n;
        }
        ExecutionHome::RustAsync(body) => {
            let slice = body.pinned_roots_mut();
            let n = slice.len();
            slice.copy_from_slice(&roots[*cursor..*cursor + n]);
            *cursor += n;
        }
        ExecutionHome::RustFuture(fh) => {
            let n = fh.pinned_roots.len();
            fh.pinned_roots
                .copy_from_slice(&roots[*cursor..*cursor + n]);
            *cursor += n;
        }
        ExecutionHome::RustFiber(fib) => {
            let slice = fib.coro.pinned_roots_mut();
            let n = slice.len();
            slice.copy_from_slice(&roots[*cursor..*cursor + n]);
            *cursor += n;
            write_back_boundary_outcome_roots(&mut fib.pending_resume, roots, cursor);
        }
        ExecutionHome::RustService(_) | ExecutionHome::RustThread(_) => {}
    }
}

// ============================================================================
// Fixed-Page `PagedActorSlots` & `ActorTable` (`O(1)` shift+mask, `0` `2x` realloc spikes)
// ============================================================================

pub const ACTOR_SLOT_PAGE_SHIFT: usize = 8;
pub const ACTOR_SLOT_PAGE_LEN: usize = 1 << ACTOR_SLOT_PAGE_SHIFT;
pub const ACTOR_SLOT_PAGE_MASK: usize = ACTOR_SLOT_PAGE_LEN - 1;

type ActorSlotPage = Box<[Option<Actor>; ACTOR_SLOT_PAGE_LEN], OriginAlloc<Processes>>;

fn alloc_actor_slot_page() -> ActorSlotPage {
    let mut vec: Vec<Option<Actor>, OriginAlloc<Processes>> =
        Vec::with_capacity_in(ACTOR_SLOT_PAGE_LEN, OriginAlloc::new());
    vec.resize_with(ACTOR_SLOT_PAGE_LEN, || None);
    match vec.into_boxed_slice().try_into() {
        Ok(page) => page,
        Err(_) => unreachable!(),
    }
}

/// Segmented slot storage backed by fixed 256-slot pages. Slot lookup is O(1)
/// and growing the table leaves existing pages in place.
pub struct PagedActorSlots {
    pages: Vec<ActorSlotPage, OriginAlloc<Processes>>,
    len: usize,
}

impl Default for PagedActorSlots {
    fn default() -> Self {
        Self::new()
    }
}

impl PagedActorSlots {
    #[inline]
    pub fn new() -> Self {
        Self {
            pages: Vec::new_in(OriginAlloc::new()),
            len: 0,
        }
    }

    #[inline(always)]
    pub const fn len(&self) -> usize {
        self.len
    }

    #[inline(always)]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Total physical slot capacity across currently allocated pages.
    #[inline(always)]
    pub fn allocated_slots(&self) -> usize {
        self.pages.len() * ACTOR_SLOT_PAGE_LEN
    }

    /// Extends the logical length to at least `need`, allocating whole pages.
    #[inline]
    pub fn ensure_len(&mut self, need: usize) {
        if need > self.len {
            let need_pages = need.div_ceil(ACTOR_SLOT_PAGE_LEN);
            while self.pages.len() < need_pages {
                self.pages.push(alloc_actor_slot_page());
            }
            self.len = need;
        }
    }

    pub fn push(&mut self, slot: Option<Actor>) -> usize {
        let idx = self.len;
        self.ensure_len(idx + 1);
        self.pages[idx >> ACTOR_SLOT_PAGE_SHIFT][idx & ACTOR_SLOT_PAGE_MASK] = slot;
        idx
    }

    /// Drops all slot pages and retains the outer vector's capacity.
    pub fn clear(&mut self) {
        self.pages.clear();
        self.len = 0;
    }

    #[inline(always)]
    pub fn get(&self, idx: usize) -> Option<&Option<Actor>> {
        if idx >= self.len {
            return None;
        }
        let page = self.pages.get(idx >> ACTOR_SLOT_PAGE_SHIFT)?;
        Some(&page[idx & ACTOR_SLOT_PAGE_MASK])
    }

    #[inline(always)]
    pub fn get_mut(&mut self, idx: usize) -> Option<&mut Option<Actor>> {
        if idx >= self.len {
            return None;
        }
        let page = self.pages.get_mut(idx >> ACTOR_SLOT_PAGE_SHIFT)?;
        Some(&mut page[idx & ACTOR_SLOT_PAGE_MASK])
    }

    /// Simultaneous disjoint mutable borrow across same-page or cross-page slot pairs
    /// in 100% `#![forbid(unsafe_code)]` Rust.
    #[inline]
    pub fn get_disjoint_mut(
        &mut self,
        [a, b]: [usize; 2],
    ) -> Result<[&mut Option<Actor>; 2], core::slice::GetDisjointMutError> {
        if a >= self.len || b >= self.len {
            return Err(core::slice::GetDisjointMutError::IndexOutOfBounds);
        }
        if a == b {
            return Err(core::slice::GetDisjointMutError::OverlappingIndices);
        }
        let pa = a >> ACTOR_SLOT_PAGE_SHIFT;
        let pb = b >> ACTOR_SLOT_PAGE_SHIFT;
        let oa = a & ACTOR_SLOT_PAGE_MASK;
        let ob = b & ACTOR_SLOT_PAGE_MASK;
        if pa == pb {
            self.pages[pa].get_disjoint_mut([oa, ob])
        } else {
            let [page_a, page_b] = self.pages.get_disjoint_mut([pa, pb])?;
            Ok([&mut page_a[oa], &mut page_b[ob]])
        }
    }

    #[inline]
    pub fn iter(&self) -> impl Iterator<Item = &Option<Actor>> + '_ {
        self.pages
            .iter()
            .flat_map(|page| page.iter())
            .take(self.len)
    }

    #[inline]
    pub fn iter_mut(&mut self) -> impl Iterator<Item = &mut Option<Actor>> + '_ {
        let len = self.len;
        self.pages
            .iter_mut()
            .flat_map(|page| page.iter_mut())
            .take(len)
    }
}

impl core::ops::Index<usize> for PagedActorSlots {
    type Output = Option<Actor>;

    #[inline(always)]
    fn index(&self, idx: usize) -> &Self::Output {
        assert!(
            idx < self.len,
            "actor slot index {idx} out of bounds {}",
            self.len
        );
        &self.pages[idx >> ACTOR_SLOT_PAGE_SHIFT][idx & ACTOR_SLOT_PAGE_MASK]
    }
}

impl core::ops::IndexMut<usize> for PagedActorSlots {
    #[inline(always)]
    fn index_mut(&mut self, idx: usize) -> &mut Self::Output {
        assert!(
            idx < self.len,
            "actor slot index {idx} out of bounds {}",
            self.len
        );
        &mut self.pages[idx >> ACTOR_SLOT_PAGE_SHIFT][idx & ACTOR_SLOT_PAGE_MASK]
    }
}

/// Paged slot-indexed actor table supporting **zero-slab same-scheduler `Send`, `Link`,
/// and `Monitor`** via [`PagedActorSlots::get_disjoint_mut`]!
pub struct ActorTable {
    /// Resident actors indexed by [`Self::pid_to_slot`]. Direct mutations must
    /// update both fields together.
    pub slots: PagedActorSlots,
    /// Index of each resident PID in [`Self::slots`].
    pub pid_to_slot: HashMap<u64, usize>,
    next_local_id: u32,
}

impl Default for ActorTable {
    fn default() -> Self {
        Self::new()
    }
}

impl ActorTable {
    pub fn new() -> Self {
        Self {
            slots: PagedActorSlots::new(),
            pid_to_slot: HashMap::new(),
            next_local_id: 1,
        }
    }

    pub fn alloc_pid(&mut self) -> RawWord {
        let id = self.next_local_id;
        self.next_local_id = self.next_local_id.wrapping_add(1);
        RawWord::pid(id, 1)
    }

    /// Inserts the actor, replacing any resident with the same PID in place.
    pub fn insert(&mut self, actor: Actor) -> RawWord {
        use std::collections::hash_map::Entry;

        let pid = actor.pid();
        match self.pid_to_slot.entry(pid.0) {
            Entry::Occupied(slot) => self.slots[*slot.get()] = Some(actor),
            Entry::Vacant(slot) => {
                slot.insert(self.slots.push(Some(actor)));
            }
        }
        pid
    }

    #[inline(always)]
    pub fn get(&self, pid: RawWord) -> Option<&Actor> {
        let &slot = self.pid_to_slot.get(&pid.0)?;
        self.slots.get(slot)?.as_ref()
    }

    #[inline(always)]
    pub fn get_mut(&mut self, pid: RawWord) -> Option<&mut Actor> {
        let &slot = self.pid_to_slot.get(&pid.0)?;
        self.slots.get_mut(slot)?.as_mut()
    }

    /// Delivers `payload` from `from_pid` directly into `target_pid` on the same scheduler:
    /// - Uses **Rust `1.86` `self.slots.get_disjoint_mut([s_slot, r_slot])`** to borrow
    ///   `(&mut sender, &mut receiver)` simultaneously in 100% `#![forbid(unsafe_code)]` Rust,
    ///   copying the DAG **straight from `sender.exec.heap` to `receiver.exec.heap`** with
    ///   **zero intermediate `RegionSlab` allocation**!
    /// - Returns `true` if `receiver` transitioned from `WaitingRecv` / `WaitingTimer` -> `Runnable`.
    pub fn send_direct(
        &mut self,
        from_pid: RawWord,
        target_pid: RawWord,
        payload: RawWord,
        wheel: &mut LocalTimerWheel,
    ) -> bool {
        let Some(&r_slot) = self.pid_to_slot.get(&target_pid.0) else {
            return false;
        };
        let Some(&s_slot) = self.pid_to_slot.get(&from_pid.0) else {
            // System / external sender: enforce immediate-only payload when no sender heap exists
            // so foreign heap pointers can never enter the receiver's mailbox.
            if !matches!(
                payload.primary_tag(),
                dreamvm_core_word::PrimaryTag::Small | dreamvm_core_word::PrimaryTag::Imm
            ) {
                return false;
            }
            if let Some(Some(receiver)) = self.slots.get_mut(r_slot)
                && !matches!(
                    receiver.hot.status,
                    ActorStatus::Completed | ActorStatus::Faulted
                )
            {
                receiver.exec.mailbox.push_back(payload);
                return receiver.wake_on_message(wheel);
            }
            return false;
        };

        if s_slot == r_slot {
            // Self-send: term already lives in `actor.exec.heap`, zero copy needed!
            if let Some(Some(actor)) = self.slots.get_mut(r_slot)
                && !matches!(
                    actor.hot.status,
                    ActorStatus::Completed | ActorStatus::Faulted
                )
            {
                actor.exec.mailbox.push_back(payload);
                return actor.wake_on_message(wheel);
            }
            return false;
        }

        let Ok([Some(sender), Some(receiver)]) = self.slots.get_disjoint_mut([s_slot, r_slot])
        else {
            return false;
        };
        if matches!(
            receiver.hot.status,
            ActorStatus::Completed | ActorStatus::Faulted
        ) {
            return false;
        }
        let copied = receiver
            .exec
            .heap
            .copy_term_from(&mut sender.exec.heap, payload);
        receiver.hot.young_top = receiver.exec.heap.young_used() as u32;
        receiver.hot.young_limit = receiver.exec.heap.young_alloc_limit() as u32;
        receiver.exec.mailbox.push_back(copied);
        receiver.wake_on_message(wheel)
    }

    /// Bidirectional link establishment via `self.slots.get_disjoint_mut([a_slot, b_slot])`.
    /// Rejects absent or already-terminated actors (`Completed | Faulted`).
    pub fn link_direct(&mut self, pid_a: RawWord, pid_b: RawWord) -> bool {
        if pid_a == pid_b {
            return self.get(pid_a).is_some_and(|a| {
                !matches!(a.hot.status, ActorStatus::Completed | ActorStatus::Faulted)
            });
        }
        let (Some(&a_slot), Some(&b_slot)) = (
            self.pid_to_slot.get(&pid_a.0),
            self.pid_to_slot.get(&pid_b.0),
        ) else {
            return false;
        };
        let Ok([Some(a), Some(b)]) = self.slots.get_disjoint_mut([a_slot, b_slot]) else {
            return false;
        };
        if matches!(a.hot.status, ActorStatus::Completed | ActorStatus::Faulted)
            || matches!(b.hot.status, ActorStatus::Completed | ActorStatus::Faulted)
        {
            return false;
        }
        if !a.exec.links.contains(&pid_b) {
            a.exec.links.push(pid_b);
        }
        if !b.exec.links.contains(&pid_a) {
            b.exec.links.push(pid_a);
        }
        true
    }

    /// Registers an OTP process monitor (`erlang:monitor(process, Target)`) using
    /// `self.slots.get_disjoint_mut([obs_slot, tgt_slot])`. If `target` is absent or has
    /// already exited, immediately delivers `{'DOWN', Ref, :process, target_pid, noproc}`
    /// into `observer` matching OTP (`erts/emulator/beam/bif.c`).
    pub fn monitor_direct(
        &mut self,
        observer_pid: RawWord,
        target_pid: RawWord,
        atom_noproc: u32,
        wheel: &mut LocalTimerWheel,
    ) -> Option<(u64, bool)> {
        let mon_ref = crate::kernel::alloc_kernel_ref_id();

        let &obs_slot = self.pid_to_slot.get(&observer_pid.0)?;
        let Some(&tgt_slot) = self.pid_to_slot.get(&target_pid.0) else {
            let obs = self.slots.get_mut(obs_slot)?.as_mut()?;
            let woke =
                enqueue_down_tuple(obs, mon_ref, target_pid, RawWord::atom(atom_noproc), wheel);
            return Some((mon_ref, woke));
        };

        if obs_slot == tgt_slot {
            return Some((mon_ref, false));
        }

        let Ok([Some(obs), Some(tgt)]) = self.slots.get_disjoint_mut([obs_slot, tgt_slot]) else {
            return None;
        };
        if matches!(
            tgt.hot.status,
            ActorStatus::Completed | ActorStatus::Faulted
        ) {
            let woke =
                enqueue_down_tuple(obs, mon_ref, target_pid, RawWord::atom(atom_noproc), wheel);
            return Some((mon_ref, woke));
        }
        tgt.exec
            .monitors
            .push(MonitorEntry::pid(mon_ref, observer_pid));
        Some((mon_ref, false))
    }
}

pub fn enqueue_down_tuple(
    observer: &mut Actor,
    mon_ref: u64,
    dead_pid: RawWord,
    reason: RawWord,
    wheel: &mut LocalTimerWheel,
) -> bool {
    let preserve_seq = observer
        .exec
        .cold_suspended
        .as_ref()
        .is_some_and(|c| c.seq_token.is_some())
        || observer.exec.mailbox.has_seq_tokens();
    crate::kernel::enqueue_down_typed_tuple(
        observer,
        mon_ref,
        ATOM_PROCESS,
        dead_pid,
        reason,
        false,
        preserve_seq,
        wheel,
    )
}

#[cfg(all(test, feature = "beam"))]
mod tests {
    use super::*;
    use dreamvm_core_code::Insn;

    #[test]
    fn saved_calls_keep_jit_excluded_when_call_tracing_stops() {
        let mut cold = ColdSuspendedState::new_empty();
        let tracer = RawWord::local_pid(0, 1, 1);
        assert_eq!(cold.set_save_calls(2), Some(0));
        let mut gates = gate_bits::JIT_EXCLUDE;
        for enabled in [true, false] {
            apply_trace_flags(
                &mut gates,
                &mut cold,
                None,
                enabled,
                actor_trace_flags::TF_CALL,
                Some(tracer),
                tracer,
            );
            assert_eq!(gates & gate_bits::TRACE_CALLS != 0, enabled);
            assert_ne!(gates & gate_bits::JIT_EXCLUDE, 0);
        }
        assert_eq!(cold.set_save_calls(0), Some(2));
        refresh_trace_gates(&mut gates, &cold);
        assert_eq!(gates & gate_bits::JIT_EXCLUDE, 0);
    }

    #[test]
    fn saved_calls_keep_jit_excluded_when_debugger_gates_stop() {
        let dir = PidSlotDirectory::new(1, 1, 2, 3);
        let (_, pid, _) = dir.reserve_pid_on(0);
        let code = Arc::new(CodeModule::new(1, &[], [], &[], 0));
        let mut actor = Actor::new_beam(pid, code, 16, 0);
        let mut wheel = LocalTimerWheel::new(0);
        assert_eq!(actor.cold_mut().set_save_calls(2), Some(0));
        for (gate, arm, disarm) in [
            (
                gate_bits::SHADOW_STACK,
                DebugControlOp::ArmShadow {
                    head_cap: 2,
                    tail_cap: 2,
                    backtrace_depth: None,
                    include_in_beam_stacktrace: false,
                },
                DebugControlOp::DisarmShadow,
            ),
            (
                gate_bits::DEBUG_BREAK,
                DebugControlOp::ArmBreak { on: true },
                DebugControlOp::ArmBreak { on: false },
            ),
            (
                gate_bits::STATE_LINEAGE,
                DebugControlOp::ArmStateLineage { on: true },
                DebugControlOp::ArmStateLineage { on: false },
            ),
        ] {
            fold_signal_into_actor(
                &mut actor,
                SignalEnvelope::DebugControl(arm),
                &dir,
                &mut wheel,
            );
            assert_ne!(actor.hot.gates & gate, 0);
            fold_signal_into_actor(
                &mut actor,
                SignalEnvelope::DebugControl(disarm),
                &dir,
                &mut wheel,
            );
            assert_eq!(actor.hot.gates & gate, 0);
            assert_ne!(
                actor.hot.gates & gate_bits::JIT_EXCLUDE,
                0,
                "disarmed gate {gate}"
            );
        }
    }

    #[test]
    fn debug_disable_without_cold_state_builds_none() {
        let dir = PidSlotDirectory::new(1, 1, 2, 3);
        let (_, pid, _) = dir.reserve_pid_on(0);
        let code = Arc::new(CodeModule::new(1, &[], [], &[], 0));
        let mut actor = Actor::new_beam(pid, code, 16, 0);
        let mut wheel = LocalTimerWheel::new(0);
        assert!(actor.exec.cold_suspended.is_none());
        for disable in [
            DebugControlOp::DisarmShadow,
            DebugControlOp::ArmBreak { on: false },
            DebugControlOp::ArmStateLineage { on: false },
            DebugControlOp::ArmCausal { token: None },
        ] {
            fold_signal_into_actor(
                &mut actor,
                SignalEnvelope::DebugControl(disable),
                &dir,
                &mut wheel,
            );
            assert!(
                actor.exec.cold_suspended.is_none(),
                "{disable:?} built cold state"
            );
        }
    }

    #[test]
    fn repeated_suspend_signal_holds_only_one_reservation() {
        let dir = PidSlotDirectory::new(1, 1, 2, 3);
        let (_, suspender, _) = dir.reserve_pid_on(0);
        let (_, target, _) = dir.reserve_pid_on(0);
        let code = Arc::new(CodeModule::new(1, &[], [], &[], 0));
        let mut actor = Actor::new_beam(target, code, 16, 0);
        let mut wheel = LocalTimerWheel::new(0);
        for _ in 0..2 {
            fold_signal_into_actor(
                &mut actor,
                SignalEnvelope::Suspend(SuspendSignal::Monitor { suspender }),
                &dir,
                &mut wheel,
            );
        }
        assert_eq!(actor.hot.status, ActorStatus::Suspended);
        fold_signal_into_actor(
            &mut actor,
            SignalEnvelope::Suspend(SuspendSignal::Demonitor { suspender }),
            &dir,
            &mut wheel,
        );
        assert_eq!(actor.hot.status, ActorStatus::Runnable);
    }

    #[test]
    fn remote_priority_link_exit_delivers_priority_and_clears_flag() {
        let dir = PidSlotDirectory::new(1, 1, 2, 3);
        let (_, pid, _) = dir.reserve_pid_on(0);
        let code = Arc::new(CodeModule::new(1, &[], [], &[], 0));
        let mut actor = Actor::new_beam(pid, code, 64, 0);
        actor.hot.trap_exit = true;
        let mut wheel = LocalTimerWheel::new(0);

        // Queue a normal message first so we can verify the trapped EXIT lands ahead of it.
        actor.exec.mailbox.push_back(RawWord::small(11));

        let link = RemoteLink {
            slot: dreamvm_core_word::NodeSlot(7),
            id_serial: 42,
        };
        let cold = actor.cold_mut();
        cold.remote_links.push(link);
        cold.prio_remote_links.push(link);
        assert!(actor.priority_messages());

        let fold = fold_signal_into_actor(
            &mut actor,
            SignalEnvelope::RemoteExit {
                link,
                sender: DetachedTerm::immediate(RawWord::small(99)),
                reason: DetachedTerm::immediate(RawWord::atom(dreamvm_core_word::ATOM_DOWN)),
                linked: true,
            },
            &dir,
            &mut wheel,
        );
        assert!(matches!(fold, SignalFoldResult::KeepRunning { .. }));
        assert!(!actor.priority_messages());
        assert!(
            actor
                .exec
                .cold_suspended
                .as_ref()
                .unwrap()
                .remote_links
                .is_empty()
        );
        assert!(
            actor
                .exec
                .cold_suspended
                .as_ref()
                .unwrap()
                .prio_remote_links
                .is_empty()
        );

        // Priority EXIT must pop BEFORE the earlier normal message `11`.
        let first = actor
            .exec
            .mailbox
            .pop_front(&mut actor.hot.msg_head, &mut actor.hot.save_cursor)
            .expect("priority EXIT message");
        assert_eq!(first.tag(), dreamvm_core_word::TAG_TUPLE);
        let second = actor
            .exec
            .mailbox
            .pop_front(&mut actor.hot.msg_head, &mut actor.hot.save_cursor)
            .expect("earlier normal message");
        assert_eq!(second, RawWord::small(11));
    }

    #[test]
    fn beam_down_requires_owned_outbound_monitor() {
        let dir = PidSlotDirectory::new(1, 1, 2, 3);
        let (_, obs, _) = dir.reserve_pid_on(0);
        let (_, tgt, _) = dir.reserve_pid_on(0);
        let code = Arc::new(CodeModule::new(1, &[], [], &[], 0));
        let mut actor = Actor::new_beam(obs, code, 64, 0);
        let mut wheel = LocalTimerWheel::new(0);

        // Unowned monitor ref (e.g. demonitored and evicted from flushed_monitors) is dropped.
        fold_signal_into_actor(
            &mut actor,
            SignalEnvelope::Down {
                monitor_ref: 500,
                dead_pid: tgt,
                named_target_atom: 0,
                reason: DetachedTerm::immediate(RawWord::atom(3)),
            },
            &dir,
            &mut wheel,
        );
        assert_eq!(actor.exec.mailbox.unread_len(actor.hot.msg_head), 0);

        // Owned monitor delivers once and drops a duplicate DOWN.
        actor.register_outbound_monitor(501, tgt);
        for _ in 0..2 {
            fold_signal_into_actor(
                &mut actor,
                SignalEnvelope::Down {
                    monitor_ref: 501,
                    dead_pid: tgt,
                    named_target_atom: 0,
                    reason: DetachedTerm::immediate(RawWord::atom(3)),
                },
                &dir,
                &mut wheel,
            );
        }
        assert_eq!(actor.exec.mailbox.unread_len(actor.hot.msg_head), 1);
    }

    #[test]
    fn monitor_direct_uses_canonical_ref_allocator() {
        let mut table = ActorTable::new();
        let mut wheel = LocalTimerWheel::new(0);
        let code = Arc::new(CodeModule::new(1, &[], [], &[], 0));
        let obs = table.alloc_pid();
        let tgt = table.alloc_pid();
        table.insert(Actor::new_beam(obs, Arc::clone(&code), 64, 0));
        table.insert(Actor::new_beam(tgt, code, 64, 0));

        let regular_before = alloc_kernel_ref_id();
        let (mon_ref, woke) = table.monitor_direct(obs, tgt, 99, &mut wheel).unwrap();
        let regular_after = alloc_kernel_ref_id();

        assert!(!woke);
        assert!(regular_before < mon_ref);
        assert!(mon_ref < regular_after);
    }

    #[test]
    fn trace_stamp_preserves_full_i64_range_without_narrowing() {
        let mut owner = RegionOwner::with_capacity(8, 0);
        let big_pos = i64::MAX;
        let big_neg = i64::MIN;

        let mono = TraceStamp::Monotonic(big_pos).alloc(&mut owner);
        assert_eq!(
            crate::homes::decode_from_owner::<i64>(&owner, mono),
            Some(big_pos)
        );

        let strict = TraceStamp::StrictMonotonic(big_neg, big_pos).alloc(&mut owner);
        assert_eq!(
            crate::homes::decode_from_owner::<(i64, i64)>(&owner, strict),
            Some((big_neg, big_pos))
        );
    }

    #[test]
    fn flushed_monitor_set_preserves_reserved_keys_across_promotion() {
        let mut set = FlushedMonitorSet::new_in_proc();
        set.insert(0);
        set.insert(u64::MAX);
        for k in 1..=(FLUSHED_SMALL_CAP as u64 + 4) {
            set.insert(k);
        }
        assert!(set.large.is_some(), "must have promoted to large table");
        assert!(set.take(0), "reserved key 0 must survive promotion");
        assert!(
            set.take(u64::MAX),
            "reserved key u64::MAX must survive promotion"
        );
        assert!(set.take(1));
        assert!(set.take(FLUSHED_SMALL_CAP as u64 + 4));
    }

    /// A parked continuation that holds one heap word.
    struct HoldsWord(RawWord);

    impl ParkedWork for HoldsWord {
        fn visit_roots(&mut self, visit: &mut dyn FnMut(&mut RawWord)) {
            visit(&mut self.0);
        }
    }

    fn held_word(parked: &ParkedBif) -> RawWord {
        let work: &dyn core::any::Any = &*parked.work;
        work.downcast_ref::<HoldsWord>().expect("HoldsWord").0
    }

    #[test]
    fn parked_bif_write_back_roots_rejects_short_slice_without_mutating_args() {
        let mut args = Vec::new_in(OriginAlloc::new());
        args.push(RawWord::small(10));
        args.push(RawWord::small(20));
        let mut roots = Vec::new_in(OriginAlloc::new());
        roots.push(RawWord::small(30));
        roots.push(RawWord::small(40));
        let mut parked = ParkedBif {
            work: Box::new(HoldsWord(RawWord::small(50))),
            args,
            roots,
            mfa: (1, 2, 2),
            trap_mfa: (1, 2, 2),
            call_pc: 0,
            is_tail: false,
            charges_return: false,
            collect_first: false,
        };
        let short = [99, 98, 97, 96].map(RawWord::small);
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            parked.write_back_roots(&short);
        }));
        assert!(res.is_err());
        assert_eq!(
            parked.args.as_slice(),
            &[RawWord::small(10), RawWord::small(20)]
        );
        assert_eq!(
            parked.roots.as_slice(),
            &[RawWord::small(30), RawWord::small(40)]
        );
        assert_eq!(held_word(&parked), RawWord::small(50));
    }

    #[test]
    fn actor_table_direct_send_link_and_monitor_enforce_boundaries_and_otp_down() {
        const ATOM_NOPROC: u32 = 99;
        let code = Arc::new(CodeModule::new(1, &[], [], &[], 0));
        let mut table = ActorTable::new();
        let mut wheel = LocalTimerWheel::new(0);

        // Tiny young heap (2 words) to verify enqueue_down_tuple reserves space without panicking.
        let pid_a = table.alloc_pid();
        let pid_b = table.alloc_pid();
        let missing = table.alloc_pid();
        table.insert(Actor::new_beam(pid_a, Arc::clone(&code), 2, 0));
        let mut actor_b = Actor::new_beam(pid_b, code, 2, 0);
        actor_b.hot.status = ActorStatus::Completed;
        table.insert(actor_b);

        // Absent sender with a non-immediate heap pointer must be rejected.
        let fake_ptr = RawWord::direct(
            dreamvm_core_word::TAG_TUPLE,
            dreamvm_core_word::SPACE_YOUNG,
            0,
        );
        assert!(!table.send_direct(missing, pid_a, fake_ptr, &mut wheel));
        assert_eq!(table.get(pid_a).unwrap().exec.mailbox.entries.len(), 0);

        // link_direct must reject absent self-link and links to terminated actors.
        assert!(!table.link_direct(missing, missing));
        assert!(!table.link_direct(pid_b, pid_b));
        assert!(!table.link_direct(pid_a, pid_b));
        assert!(table.link_direct(pid_a, pid_a));

        // monitor_direct on absent and terminated targets delivers real HDR_LOCAL_REF + noproc,
        // reserving Young space cleanly even on a 2-word heap.
        for target in [missing, pid_b] {
            let (mon_ref, _) = table
                .monitor_direct(pid_a, target, ATOM_NOPROC, &mut wheel)
                .unwrap();
            let a = table.get_mut(pid_a).unwrap();
            let msg = a
                .exec
                .mailbox
                .pop_front(&mut a.hot.msg_head, &mut a.hot.save_cursor)
                .expect("DOWN message");
            let elems = a
                .exec
                .heap
                .with_turn_read(msg, |read, bw| {
                    (1..=5)
                        .map(|i| read.tuple_element_1based(bw, i).unwrap().raw())
                        .collect::<Vec<_>>()
                })
                .expect("5-tuple");
            assert_eq!(elems[0], RawWord::atom(dreamvm_core_word::ATOM_DOWN));
            assert_eq!(
                crate::kernel::read_local_ref_id(&a.exec.heap, elems[1]),
                Some(mon_ref)
            );
            assert_eq!(elems[2], RawWord::atom(ATOM_PROCESS));
            assert_eq!(elems[3], target);
            assert_eq!(elems[4], RawWord::atom(ATOM_NOPROC));
        }
    }

    #[test]
    fn removing_a_stale_mailbox_cursor_preserves_positions() {
        let mut mailbox = MailboxQueue::new();
        mailbox.prio_count = 1;
        let mut head = 0;
        let mut cursor = 0;
        assert_eq!(
            mailbox
                .remove_at_cursor_with_seq_and_causal(&mut head, &mut cursor)
                .1,
            MessageCausalToken::Reset
        );
        assert_eq!((head, cursor, mailbox.prio_count()), (0, 0, 1));

        mailbox.push_back(RawWord::small(1));
        cursor = 2;
        mailbox.remove_at_cursor_with_seq_and_causal(&mut head, &mut cursor);
        assert_eq!((head, cursor, mailbox.prio_count()), (0, 2, 1));
        assert_eq!(mailbox.unread_len(head), 1);
    }

    #[test]
    fn priority_messages_past_u16_max_stay_in_arrival_order() {
        // More queued priority messages than a 16-bit count can describe,
        // followed by one ordinary message.
        let queued = usize::from(u16::MAX) + 1;
        let mut entries: Vec<RawWord> = (0..queued as i64).map(RawWord::small).collect();
        entries.push(RawWord::small(-1));
        let mut mailbox = MailboxQueue::from_snapshot_parts(
            &entries,
            [RecvMarkerSlot::default(); RECV_MARKER_SLOTS],
            entries.len() as u32,
            queued as u32,
        );
        let (mut head, mut cursor) = (0, 0);
        mailbox.push_priority(head, &mut cursor, RawWord::small(queued as i64));

        for n in 0..=queued as i64 {
            assert_eq!(
                mailbox.pop_front(&mut head, &mut cursor),
                Some(RawWord::small(n))
            );
        }
        assert_eq!(mailbox.prio_count(), 0);
        assert_eq!(
            mailbox.pop_front(&mut head, &mut cursor),
            Some(RawWord::small(-1))
        );
    }

    #[test]
    fn receive_markers_match_the_whole_bound_reference() {
        // References sharing low 16 bits, plus a pair sharing all 64 `word1` bits
        // and differing only in the upper 18-bit `HDR_LOCAL_REF` header payload.
        let (first, second, third) = ((0, 0x1_0007), (0, 0x2_0007), (1, 0x1_0007));
        let mut mailbox = MailboxQueue::new();
        let mut head = 0;
        let first_slot = mailbox.reserve_marker();
        mailbox.bind_marker(first_slot, first);
        mailbox.push_back(RawWord::small(1)); // the reply to `first`
        let second_slot = mailbox.reserve_marker();
        mailbox.bind_marker(second_slot, second);
        mailbox.clear_marker_by_ref(second, &mut head);
        mailbox.push_back(RawWord::small(2));
        let third_slot = mailbox.reserve_marker();
        mailbox.bind_marker(third_slot, third);

        let mut cursor = 0;
        mailbox.use_marker_by_ref(first, head, &mut cursor);
        assert_eq!(cursor, 0, "the receive for `first` starts before its reply");
        mailbox.use_marker_by_ref(third, head, &mut cursor);
        assert_eq!(cursor, 2, "distinct header payload must not alias `first`");
        mailbox.clear_marker_by_ref(third, &mut head);
        assert!(mailbox.markers()[first_slot].active());

        // A reserved but unbound slot answers no reference.
        let reserved = mailbox.reserve_marker();
        mailbox.markers_mut().swap(reserved, first_slot);
        cursor = 2;
        mailbox.use_marker_by_ref((0, 0), head, &mut cursor);
        assert_eq!(cursor, 2);
        mailbox.clear_marker_by_ref((0, 0), &mut head);
        assert!(mailbox.markers()[first_slot].active());
    }

    #[test]
    fn front_pops_retire_the_seq_token_of_the_message_they_take() {
        let mut mailbox = MailboxQueue::new();
        let (mut head, mut cursor) = (0, 0);
        // Only the first message carries a sequential trace mark; enough follow
        // it that popping past the first 1024 compacts the queue.
        mailbox.push_back_preserving(RawWord::small(0), true);
        for n in 1..1100 {
            mailbox.push_back(RawWord::small(n));
        }
        assert!(
            mailbox
                .pop_front_with_causal(&mut head, &mut cursor)
                .is_some()
        );
        for _ in 1..1024 {
            assert!(mailbox.pop_front(&mut head, &mut cursor).is_some());
        }
        assert_eq!(head, 0, "the drained prefix was compacted away");
        assert!(!mailbox.has_seq_tokens());
        let (seq, _) = mailbox.remove_at_cursor_with_seq_and_causal(&mut head, &mut cursor);
        assert!(seq.is_none(), "message 1024 was sent without a mark");
    }

    #[test]
    fn flushed_monitor_compaction_keeps_wrapped_entries_in_order() {
        let mut table = FlushedLargeTable::new_from_small(&[]);
        let cap = FLUSHED_RING_CAP as u64;
        for id in 1..=cap + 2 {
            table.insert(id);
        }
        assert_ne!(table.ring_head, 0);
        table.compact_tombstones();
        let in_order =
            (0..table.ring_len).map(|i| table.ring[(table.ring_head + i) & FLUSHED_RING_MASK]);
        assert!(in_order.eq(3..=cap + 2));
        assert!((3..=cap + 2).all(|id| table.contains(id)));
        assert!(!table.contains(2));
    }

    #[test]
    fn duplicate_actor_insert_keeps_one_resident_at_the_original_slot() {
        let mut table = ActorTable::new();
        let code = Arc::new(CodeModule::new(1, &[], [], &[], 0));
        let pid = table.alloc_pid();
        table.insert(Actor::new_beam(pid, Arc::clone(&code), 16, 0));
        let mut replacement = Actor::new_beam(pid, code, 16, 0);
        replacement.hot.x[0] = RawWord::small(42);
        assert_eq!(table.insert(replacement), pid);
        assert_eq!(table.slots.len(), 1);
        assert_eq!(table.get(pid).unwrap().hot.x[0], RawWord::small(42));
    }

    #[test]
    fn suspended_hibernation_wakes_even_when_the_saved_pc_is_a_wait() {
        let code = Arc::new(CodeModule::new(
            1,
            &[Insn::pack(Opcode::BWait, 0, 0, 0, 0)],
            [],
            &[],
            0,
        ));
        let pid = RawWord::local_pid(0, 1, 1);
        let mut actor = Actor::new_beam(pid, code, 16, 0);
        actor.hot.status = ActorStatus::Suspended;
        let mut cold = ColdSuspendedState::new_empty();
        cold.hibernated = Some(Hibernation::DiscardStack);
        cold.suspend_prior_status = ActorStatus::WaitingRecv;
        actor.exec.cold_suspended = Some(cold);

        assert!(!actor.wake_on_message(&mut LocalTimerWheel::new(0)));
        let cold = actor.exec.cold_suspended.as_ref().unwrap();
        assert_eq!(cold.hibernated, None);
        assert_eq!(cold.suspend_prior_status, ActorStatus::Runnable);
    }

    #[test]
    fn refused_alias_replies_keep_the_oneshot_and_its_monitor() {
        use dreamvm_core_heap::quota::{
            IsolateMemoryQuota, IsolateQuotaAccount, with_isolate_quota,
        };

        let dir = PidSlotDirectory::new(1, 1, 2, 3);
        let (_, pid, idx) = dir.reserve_pid_on(0);
        let (_, target, _) = dir.reserve_pid_on(0);
        let code = Arc::new(CodeModule::new(1, &[], [], &[], 0));
        let mut actor = Actor::new_beam(pid, code, 16, 0);
        let mut wheel = LocalTimerWheel::new(0);
        let quota = IsolateQuotaAccount::new(IsolateMemoryQuota {
            max_mailbox_messages: 0,
            ..IsolateMemoryQuota::default()
        });
        for causal in [false, true] {
            let alias_ref = crate::kernel::pack_alias_ref_id(0, idx, true);
            actor.register_alias(alias_ref);
            actor
                .exec
                .cold_suspended
                .as_mut()
                .unwrap()
                .monitor_reply_demonitor
                .push((alias_ref, target));
            let reply = || {
                let payload = DetachedTerm::immediate(RawWord::small(11));
                if causal {
                    SignalEnvelope::CausalAliasReply {
                        from: target,
                        alias_ref,
                        payload,
                        priority_send: false,
                        seq_token: None,
                        causal_token: Box::new(CausalToken::new_ingress(1, 0, 0, target, 0)),
                    }
                } else {
                    SignalEnvelope::AliasReply {
                        from: target,
                        alias_ref,
                        payload,
                        priority_send: false,
                        seq_token: None,
                    }
                }
            };
            with_isolate_quota(Some(&quota), || {
                fold_signal_into_actor(&mut actor, reply(), &dir, &mut wheel);
            });
            let slot = dir.slot_for_pid(target).unwrap();
            assert_eq!(slot.pending_signal_len(), 0);
            let unread = actor.exec.mailbox.unread_len(0);
            fold_signal_into_actor(&mut actor, reply(), &dir, &mut wheel);
            assert_eq!(actor.exec.mailbox.unread_len(0), unread + 1);
            let mut signals = Vec::new_in(OriginAlloc::new());
            slot.drain_into(&mut signals);
            assert!(
                matches!(&signals[..], [SignalEnvelope::Demonitor { monitor_ref, .. }]
                if *monitor_ref == alias_ref)
            );
        }
    }

    #[test]
    fn actor_hot_128b_layout_and_get_disjoint_mut_zero_slab_send_link_monitor() {
        assert_eq!(core::mem::size_of::<ActorHot>(), 128);
        assert_eq!(core::mem::align_of::<ActorHot>(), 64);
        assert!(core::mem::size_of::<ActorColdExec>() <= 512);
        assert_eq!(core::mem::size_of::<TurnOutcome>(), 16);
        assert_eq!(core::mem::size_of::<TimerEntry>(), 32);

        let mut wheel = LocalTimerWheel::new(1_000);
        let mut table = ActorTable::new();
        let code = Arc::new(CodeModule::new(
            1,
            &[Insn::load_small(0, 0), Insn::ret(0)],
            Arc::from([RawWord::nil()]),
            &[],
            0,
        ));

        let pid_a = table.alloc_pid();
        let pid_b = table.alloc_pid();
        table.insert(Actor::new_beam(pid_a, Arc::clone(&code), 64, 64));
        let mut actor_b = Actor::new_beam(pid_b, Arc::clone(&code), 64, 64);
        actor_b.hot.status = ActorStatus::WaitingRecv;
        table.insert(actor_b);

        assert!(table.link_direct(pid_a, pid_b));
        let (mon_ref, woke_early) = table.monitor_direct(pid_b, pid_a, 99, &mut wheel).unwrap();
        assert!(mon_ref > 0);
        assert_eq!(
            table
                .get(pid_a)
                .unwrap()
                .exec
                .monitors
                .last()
                .unwrap()
                .monitor_ref,
            mon_ref
        );
        assert!(!woke_early);

        let msg_on_a = table
            .get_mut(pid_a)
            .unwrap()
            .exec
            .heap
            .try_alloc_tuple2(RawWord::small(11), RawWord::small(22))
            .unwrap();

        let woke = table.send_direct(pid_a, pid_b, msg_on_a, &mut wheel);
        assert!(woke);

        let b = table.get_mut(pid_b).unwrap();
        assert_eq!(b.status(), ActorStatus::Runnable);
        let mut mh = b.hot.msg_head;
        let mut sc = b.hot.save_cursor;
        let delivered = b.exec.mailbox.pop_front(&mut mh, &mut sc).unwrap();
        b.exec
            .heap
            .with_turn_read(delivered, |read, bw| {
                assert_eq!(
                    read.tuple_element_1based(bw, 1).unwrap().as_small(),
                    Some(11)
                );
                assert_eq!(
                    read.tuple_element_1based(bw, 2).unwrap().as_small(),
                    Some(22)
                );
            })
            .unwrap();
    }

    #[test]
    fn a_collection_moves_a_parked_bif_calls_words_and_writes_them_back() {
        let code = Arc::new(CodeModule::new(
            1,
            &[Insn::ret(0)],
            Arc::from([RawWord::nil()]),
            &[],
            0,
        ));
        let pid = ActorTable::new().alloc_pid();
        let mut actor = Actor::new_beam(pid, code, 64, 64);
        let heap = &mut actor.exec.heap;
        let _garbage = heap.try_alloc_tuple2(RawWord::small(1), RawWord::small(2));
        let arg = heap
            .try_alloc_tuple2(RawWord::small(7), RawWord::small(8))
            .unwrap();
        let root = heap.try_alloc_cons(arg, RawWord::nil()).unwrap();
        let words = |w: RawWord| {
            let mut v = Vec::new_in(OriginAlloc::new());
            v.push(w);
            v
        };
        actor.cold_mut().parked_bif = Some(ParkedBif {
            work: Box::new(HoldsWord(root)),
            args: words(arg),
            roots: words(root),
            mfa: (0, 0, 1),
            trap_mfa: (0, 0, 1),
            call_pc: 0,
            is_tail: false,
            charges_return: false,
            collect_first: false,
        });

        actor.collect_minor_all(None);

        let parked = actor.exec.cold_suspended.as_ref().unwrap();
        let parked = parked.parked_bif.as_ref().unwrap();
        assert_ne!(
            parked.args[0], arg,
            "the dead tuple ahead of it moved the argument"
        );
        let heap = &actor.exec.heap;
        let read = dreamvm_core_heap::TurnRead::new(
            [
                &heap.young[..heap.young_top],
                &heap.old[..heap.old_top],
                &heap.lit,
                &[],
            ],
            &heap.bins,
        );
        assert_eq!(held_word(parked), parked.roots[0]);
        let (head, tail) = read.as_cons(read.brand(parked.roots[0])).unwrap();
        assert_eq!(
            head.raw(),
            parked.args[0],
            "the root still points at the argument"
        );
        assert!(tail.raw().is_nil());
        let space = read.space_slice(parked.args[0].0);
        let at = parked.args[0].ptr_index();
        assert_eq!(
            space[at + 1..at + 3],
            [RawWord::small(7), RawWord::small(8)]
        );
    }

    #[test]
    fn a_collection_keeps_a_deferred_service_apply_arguments_reachable_and_rewritten() {
        let code = Arc::new(CodeModule::new(
            1,
            &[Insn::ret(0)],
            Arc::from([RawWord::nil()]),
            &[],
            0,
        ));
        let pid = ActorTable::new().alloc_pid();
        let mut actor = Actor::new_beam(pid, code, 64, 64);
        // Dead heap ahead of the argument, so a collection moves it.
        let _garbage = actor
            .exec
            .heap
            .try_alloc_tuple2(RawWord::small(1), RawWord::small(2));
        let arg = actor
            .exec
            .heap
            .try_alloc_tuple2(RawWord::small(7), RawWord::small(8))
            .unwrap();
        actor.cold_mut().pending_service_step = Some(crate::homes::ServiceTurnStep::ApplyBeam {
            mod_name: "m".to_owned(),
            fun_name: "f".to_owned(),
            args: vec![arg],
            catch_exceptions: false,
        });

        // A requested collection (a `GarbageCollect` signal, or copy-literals)
        // runs between the turn that stored the step and the turn that consumes
        // it, and must keep its argument words alive and current.
        actor.collect_minor_all(None);

        let cold = actor.exec.cold_suspended.as_ref().unwrap();
        let Some(crate::homes::ServiceTurnStep::ApplyBeam { args, .. }) =
            cold.pending_service_step.as_ref()
        else {
            panic!("the step is still stored");
        };
        assert_ne!(
            args[0], arg,
            "the dead tuple ahead of it moved the argument"
        );
        let heap = &actor.exec.heap;
        let read = dreamvm_core_heap::TurnRead::new(
            [
                &heap.young[..heap.young_top],
                &heap.old[..heap.old_top],
                &heap.lit,
                &[],
            ],
            &heap.bins,
        );
        let space = read.space_slice(args[0].0);
        let at = args[0].ptr_index();
        assert_eq!(
            space[at + 1..at + 3],
            [RawWord::small(7), RawWord::small(8)],
            "the argument still names its live tuple"
        );
    }

    #[cfg(feature = "beam")]
    #[test]
    fn parked_beam_actor_and_pid_directory_avoid_eager_reservations() {
        let code = Arc::new(dreamvm_core_code::CodeModule::new(1, &[], [], &[], 128));
        let dir = PidSlotDirectory::new(4, 1, 2, 3);
        // Each shard begins with 8 pre-allocated slots and grows dynamically past 8.
        let (table_bytes, used_bytes) = dir.process_table_bytes();
        assert_eq!(used_bytes, 0);
        let single_entry = table_bytes / (4 * 8);
        assert_eq!(table_bytes, 4 * 8 * single_entry);

        // Grow shard 0 past its initial 8-slot capacity dynamically.
        let mut pids = Vec::new();
        for _ in 0..20 {
            let (pid, _, slot) = dir.shards[0].reserve_slot(None, &kernel::NewProcess::default());
            assert_eq!(slot.pending_signal_len(), 0);
            pids.push(pid);
        }
        let (grown_bytes, grown_used) = dir.process_table_bytes();
        assert_eq!(grown_used, 20 * single_entry);
        assert_eq!(grown_bytes, (20 + 3 * 8) * single_entry);
        for pid in pids {
            let _ = dir.shards[0].release_slot(pid);
        }

        // Freshly spawned BEAM process starts with 0 capacity on all lazy vectors,
        // including `ic_table` even when `module.ic_count == 128`.
        let pid = ActorTable::new().alloc_pid();
        let actor = Actor::new_beam(pid, code, 64, 0);
        assert!(actor.exec.x_ext.is_empty());
        assert_eq!(actor.exec.mailbox.entries.capacity(), 0);
        assert_eq!(actor.exec.monitors.capacity(), 0);
        assert_eq!(actor.exec.links.capacity(), 0);
        assert!(actor.exec.cold_suspended.is_none());
        let ExecutionHome::Beam(beam) = &actor.exec.home else {
            panic!("expected beam home");
        };
        assert_eq!(beam.ic_table.capacity(), 0);
        assert_eq!(beam.call_frames.capacity(), 0);
        assert_eq!(beam.catch_frames.capacity(), 0);
        assert_eq!(beam.saved_words.capacity(), 0);
    }

    #[test]
    fn ordinary_spawn_group_leader_and_proc_lib_pdict_keep_cold_suspended_none_and_root_gc() {
        assert_eq!(core::mem::size_of::<ActorHot>(), 128);
        assert_eq!(core::mem::align_of::<ActorHot>(), 64);
        assert!(core::mem::size_of::<ActorColdExec>() <= 512);

        let code = Arc::new(CodeModule::new(
            1,
            &[Insn::ret(0)],
            Arc::from([RawWord::nil()]),
            &[],
            0,
        ));
        let pid = RawWord::pid(42, 1);
        let mut actor = Actor::new_beam(pid, code, 64, 16);

        // Allocate dead young garbage ahead of boxed `group_leader` and `process_dict` values
        // so both Minor GC and Full GC relocate them!
        let _dead = actor
            .exec
            .heap
            .try_alloc_tuple2(RawWord::small(999), RawWord::small(888))
            .unwrap();

        // Use a heap-allocated tuple/external-like term as `group_leader` to verify GC relocation
        // alongside `$ancestors` (`[ParentPid]`) and `$initial_call` (`{m, f, 1}`).
        let mut scratch = RegionOwner::with_capacity(64, 0);
        let boxed_gl = scratch
            .try_alloc_tuple2(RawWord::atom(10), RawWord::small(777))
            .unwrap();
        let det_gl = DetachedTerm::from_owner(&mut scratch, boxed_gl);
        let parent_pid = RawWord::pid(1, 1);
        let ancestors_list = scratch.try_alloc_cons(parent_pid, RawWord::nil()).unwrap();
        let det_ancestors = DetachedTerm::from_owner(&mut scratch, ancestors_list);
        let init_call = scratch
            .try_alloc_tuple(&[RawWord::atom(11), RawWord::atom(12), RawWord::small(1)])
            .unwrap();
        let det_init_call = DetachedTerm::from_owner(&mut scratch, init_call);

        let k_ancestors = RawWord::atom(200);
        let k_init_call = RawWord::atom(201);

        actor.set_group_leader(&det_gl);
        assert!(
            actor.exec.cold_suspended.is_none(),
            "set_group_leader must never allocate ColdSuspendedState"
        );

        assert!(
            exchange_pdict_entry(
                &mut actor.exec.cold_suspended,
                &mut actor.exec.heap,
                k_ancestors,
                Some(det_ancestors),
            )
            .is_none()
        );
        assert!(
            exchange_pdict_entry(
                &mut actor.exec.cold_suspended,
                &mut actor.exec.heap,
                k_init_call,
                Some(det_init_call),
            )
            .is_none()
        );
        assert!(
            actor.exec.cold_suspended.is_none(),
            "$ancestors and $initial_call in process_dict must leave cold_suspended None"
        );

        let gl_before = actor.group_leader().unwrap();
        // Minor GC #1 (evacuates inside `Young`) -> Minor GC #2 (promotes to `Old`) -> Full GC (`Old` -> `Young`).
        actor.collect_minor_all(None);
        assert_ne!(
            actor.group_leader().unwrap(),
            gl_before,
            "dead young tuple ahead of group_leader must relocate group_leader"
        );
        actor.collect_minor_all(None);
        assert_eq!(
            actor.group_leader().unwrap().ptr_space(),
            dreamvm_core_word::SPACE_OLD
        );
        actor.collect_full_all(None, false);
        assert_eq!(
            actor.group_leader().unwrap().ptr_space(),
            dreamvm_core_word::SPACE_YOUNG
        );
        assert!(actor.exec.cold_suspended.is_none());

        // Verify `group_leader` and both `process_dict` entries survived intact across all 3 GCs!
        let gl_after = actor.group_leader().unwrap();
        actor
            .exec
            .heap
            .with_turn_read(gl_after, |read, bw| {
                assert_eq!(
                    read.tuple_element_1based(bw, 1).unwrap().as_atom(),
                    Some(10)
                );
                assert_eq!(
                    read.tuple_element_1based(bw, 2).unwrap().as_small(),
                    Some(777)
                );
            })
            .unwrap();
        assert_eq!(actor.process_dict().len(), 2);
        let anc_w = actor
            .process_dict()
            .iter()
            .find(|&&(k, _)| k == k_ancestors)
            .unwrap()
            .1;
        let ic_w = actor
            .process_dict()
            .iter()
            .find(|&&(k, _)| k == k_init_call)
            .unwrap()
            .1;
        actor
            .exec
            .heap
            .with_turn_read(anc_w, |read, bw| {
                let (h, t) = read.as_cons(bw).unwrap();
                assert_eq!(h.raw(), parent_pid);
                assert!(t.raw().is_nil());
                let ic = read.brand(ic_w);
                assert_eq!(
                    read.tuple_element_1based(ic, 1).unwrap().as_atom(),
                    Some(11)
                );
                assert_eq!(
                    read.tuple_element_1based(ic, 2).unwrap().as_atom(),
                    Some(12)
                );
                assert_eq!(
                    read.tuple_element_1based(ic, 3).unwrap().as_small(),
                    Some(1)
                );
            })
            .unwrap();

        // Also verify `PagedActorSlots` avoids 2x doubling at 100,000 slots (< 0.1% slack)
        // and supports cross-page `get_disjoint_mut`.
        let mut paged = PagedActorSlots::new();
        paged.ensure_len(100_000);
        assert_eq!(paged.len(), 100_000);
        assert!(
            paged.allocated_slots() <= 100_096,
            "expected <= 100,096 paged slots for 100,000 actors, got {}",
            paged.allocated_slots()
        );
        let [s0, s_far] = paged.get_disjoint_mut([3, 99_999]).unwrap();
        assert!(s0.is_none() && s_far.is_none());

        // Verify `XRegFile::save_ext` is grow-only (`0` reallocs on fluctuating `needed`)
        // and `compact_parked_beam_slack` compacts once on Turn 1 + `hibernate`, leaving
        // Turn 2+ warm slack capacity untouched.
        let mut xregs = XRegFile::new();
        xregs.save_ext(32, &mut actor.exec.x_ext);
        assert!(actor.exec.x_ext.is_empty());
        xregs.regs()[8] = RawWord::small(123);
        xregs.save_ext(32, &mut actor.exec.x_ext);
        assert_eq!(actor.exec.x_ext.len(), 3);
        assert_eq!(actor.reg(8), RawWord::small(123));
        let ext_ptr = actor.exec.x_ext.as_ptr();

        // Fluctuating `needed` (`0`, `2`, `0`) <= `ext.len()` must reuse `ext_ptr` with `0` reallocs!
        xregs.save_ext(32, &mut actor.exec.x_ext);
        assert_eq!(actor.exec.x_ext.len(), 3);
        assert_eq!(actor.exec.x_ext.as_ptr(), ext_ptr);
        assert_eq!(actor.reg(8), RawWord::nil());

        xregs.regs()[7] = RawWord::small(456);
        xregs.save_ext(32, &mut actor.exec.x_ext);
        assert_eq!(actor.exec.x_ext.len(), 3);
        assert_eq!(actor.exec.x_ext.as_ptr(), ext_ptr);
        assert_eq!(actor.reg(7), RawWord::small(456));
        assert_eq!(actor.reg(8), RawWord::nil());

        xregs.save_ext(32, &mut actor.exec.x_ext);
        assert_eq!(actor.exec.x_ext.as_ptr(), ext_ptr);

        // Turn 1 initial `WaitingRecv` park compacts `call_frames`, `catch_frames`, `ic_table`, AND `x_ext`.
        assert!(actor.should_compact_parked_beam_slack());
        if let ExecutionHome::Beam(beam) = &mut actor.exec.home {
            beam.call_frames.reserve(64);
            beam.catch_frames.reserve(32);
            beam.ic_table.resize(32, 0);
        }
        actor.compact_parked_beam_slack();
        assert!(actor.exec.x_ext.is_empty());
        if let ExecutionHome::Beam(beam) = &actor.exec.home {
            assert!(beam.initial_slack_compacted);
            assert_eq!(beam.call_frames.capacity(), 0);
            assert_eq!(beam.catch_frames.capacity(), 0);
            assert_eq!(beam.ic_table.capacity(), 0);
        }

        // Turn 2+: `should_compact_parked_beam_slack()` stays `false` so warm slack is retained!
        assert!(!actor.should_compact_parked_beam_slack());
        if let ExecutionHome::Beam(beam) = &mut actor.exec.home {
            beam.call_frames.reserve(64);
            beam.catch_frames.reserve(32);
            beam.ic_table.resize(32, 0);
        }
        let (cf_ptr, kf_ptr, ic_ptr) = match &actor.exec.home {
            ExecutionHome::Beam(beam) => (
                beam.call_frames.as_ptr(),
                beam.catch_frames.as_ptr(),
                beam.ic_table.as_ptr(),
            ),
            _ => unreachable!(),
        };
        if actor.should_compact_parked_beam_slack() {
            actor.compact_parked_beam_slack();
        }
        if let ExecutionHome::Beam(beam) = &actor.exec.home {
            assert!(beam.call_frames.capacity() >= 64);
            assert!(beam.catch_frames.capacity() >= 32);
            assert_eq!(beam.ic_table.len(), 32);
            assert_eq!(beam.call_frames.as_ptr(), cf_ptr);
            assert_eq!(beam.catch_frames.as_ptr(), kf_ptr);
            assert_eq!(beam.ic_table.as_ptr(), ic_ptr);
        }

        // Explicit `hibernate` (`cold.hibernated` set) re-enables compaction!
        actor
            .exec
            .cold_suspended
            .get_or_insert_with(ColdSuspendedState::new_empty)
            .hibernated = Some(Hibernation::KeepStack);
        assert!(actor.should_compact_parked_beam_slack());
        actor.compact_parked_beam_slack();
        if let ExecutionHome::Beam(beam) = &actor.exec.home {
            assert_eq!(beam.call_frames.capacity(), 0);
            assert_eq!(beam.catch_frames.capacity(), 0);
            assert_eq!(beam.ic_table.capacity(), 0);
        }
    }

    #[test]
    fn causal_token_64bit_serial_and_27bit_wire_downgrade_and_zero_heap_unarmed() {
        assert_eq!(core::mem::size_of::<ActorHot>(), 128);
        assert!(core::mem::size_of::<ActorColdExec>() <= 512);
        assert_eq!(
            core::mem::size_of::<Option<Box<CausalToken>>>(),
            core::mem::size_of::<usize>(),
            "unarmed CausalToken must occupy an 8 B None niche with 0 B heap allocation"
        );
        assert_eq!(
            core::mem::size_of::<Option<Box<StateLineageRing>>>(),
            core::mem::size_of::<usize>(),
            "unarmed StateLineageRing must occupy an 8 B None niche with 0 B heap allocation"
        );

        let origin = RawWord::local_pid(0, 0, 1);
        let hop1_pid = RawWord::local_pid(1, 0, 2);
        let mut tok = CausalToken::new_ingress(
            0x9F3A_1102_DEAD_BEEF,
            77,
            CAUSAL_FLAG_CRASH_REPORT | CAUSAL_FLAG_SAMPLE_OTEL,
            origin,
            123_456,
        );
        tok.serial = (1_u64 << 30) + 41;
        let next = tok.next_hop(hop1_pid);
        assert_eq!(next.serial, (1_u64 << 30) + 42);
        assert_eq!(next.parent_pid, hop1_pid);
        assert_eq!(next.origin_pid, origin);

        let (w_flags, w_label, w_serial) = next.to_external_seq_trace_27bit();
        assert_eq!(
            w_flags,
            (CAUSAL_FLAG_CRASH_REPORT | CAUSAL_FLAG_SAMPLE_OTEL) as u8
        );
        assert_eq!(
            w_label,
            (0x9F3A_1102_DEAD_BEEF_u64 & ((1 << 27) - 1)) as u32
        );
        assert_eq!(w_serial, 42);
    }

    #[test]
    fn state_lineage_ring_records_only_mutating_turns_and_caps_at_sixteen() {
        let mut ring = StateLineageRing::new();
        ring.seed_baseline_if_unset(0x100);
        let sender = RawWord::local_pid(0, 0, 9);

        ring.note_inbound_message(sender, 0xAA);
        assert!(
            !ring.record_if_changed(None, 0x100, 1_000),
            "read-only message leaving state digest unchanged must not record a transition"
        );
        assert!(ring.ordered_entries().is_empty());

        for step in 1..=20_u64 {
            ring.note_inbound_message(sender, 0x1000 + step);
            assert!(ring.record_if_changed(None, 0x100 + step, step * 10));
        }
        assert_eq!(ring.total_transitions(), 20);
        let entries = ring.ordered_entries();
        assert_eq!(entries.len(), STATE_LINEAGE_CAP);
        assert_eq!(entries[0].msg_summary_hash, 0x1005);
        assert_eq!(entries[15].msg_summary_hash, 0x1014);
        assert_eq!(entries[15].pre_state_digest, 0x100 + 19);
        assert_eq!(entries[15].post_state_digest, 0x100 + 20);
    }

    #[test]
    fn flight_ring_window_exhaustion_reports_inconclusive_never_false_none() {
        let ring = FlightRing::with_capacity_pow2(16);
        let mut seq = 1_u64;
        let victim = RawWord::local_pid(0, 0, 42);
        let noisy = RawWord::local_pid(0, 0, 7);
        let sender = RawWord::local_pid(0, 0, 3);

        // Early send to `victim`, then 24 noisy events roll the 16-slot ring past it!
        ring.record_local(
            &mut seq,
            0,
            sender,
            0,
            DescheduleReason::None,
            FlightKind::Send,
            1,
            victim.0,
            1_000_000_000,
        );
        for i in 0..24_u64 {
            ring.record_local(
                &mut seq,
                0,
                noisy,
                0,
                DescheduleReason::Preempt,
                FlightKind::SchedOut,
                10,
                i,
                1_000_000_000 + (i + 1) * 80_000_000,
            );
        }
        let snap = ring.extract_incident(victim);
        assert!(snap.recent_senders.is_empty());
        assert!(snap.recent_senders_status.is_inconclusive());
        let verdict = snap.recent_senders_status.verdict_label();
        assert!(
            verdict.starts_with("inconclusive (incomplete FlightRing history, recorded span "),
            "got verdict: {verdict}"
        );
    }

    #[cfg(feature = "beam")]
    #[test]
    fn an_actor_awaiting_a_code_operation_has_no_checkpoint() {
        let m = Arc::new(CodeModule::new(1, &[], [], &[], 0));
        let mut actor = Actor::new_beam(RawWord::local_pid(0, 0, 5), m, 64, 16);
        actor.cold_mut().pending_code_op = Some(dreamvm_core_code::PendingCodeOp {
            op_id: 1,
            kind: dreamvm_core_code::CodeOpKind::Delete,
            module: 1,
            expected_gen: None,
        });
        assert!(actor.capture_slice_checkpoint().is_none());
        actor.cold_mut().pending_code_op = None;
        assert!(actor.capture_slice_checkpoint().is_some());
    }

    #[cfg(feature = "beam")]
    #[test]
    fn actor_slice_checkpoint_captures_and_restores_zero_swizzle_heap_and_lineage() {
        let m = Arc::new(CodeModule::new(1, &[], [], &[], 0));
        let pid = RawWord::local_pid(0, 0, 5);
        let mut actor = Actor::new_beam(pid, Arc::clone(&m), 64, 16);

        // Allocate a 2-tuple `{11, 22}` on young heap at index 0.
        actor.exec.heap.reserve_young(3);
        let tup_idx = actor.exec.heap.young_top;
        actor.exec.heap.young[tup_idx] = RawWord::tuple_header(2);
        actor.exec.heap.young[tup_idx + 1] = RawWord::small(11);
        actor.exec.heap.young[tup_idx + 2] = RawWord::small(22);
        actor.exec.heap.young_top = tup_idx + 3;
        let tup_w = RawWord::direct(
            dreamvm_core_word::TAG_TUPLE,
            dreamvm_core_word::SPACE_YOUNG,
            tup_idx,
        );
        actor.hot.x[0] = tup_w;
        actor.hot.pc = 7;

        let mut lineage = StateLineageRing::new();
        lineage.seed_baseline_if_unset(0xAAA);
        lineage.note_inbound_message(pid, 0x111);
        lineage.record_if_changed(None, 0xBBB, 500);
        actor.cold_mut().state_lineage = Some(Box::new(lineage));
        actor.hot.gates |= gate_bits::STATE_LINEAGE;

        let ckpt = actor
            .capture_slice_checkpoint()
            .expect("capture slice checkpoint");

        // Mutate actor heavily: advance PC, overwrite X0, allocate more young words, add lineage.
        actor.hot.pc = 99;
        actor.hot.x[0] = RawWord::small(999);
        actor.exec.heap.reserve_young(4);
        actor.exec.heap.young[actor.exec.heap.young_top] = RawWord::small(777);
        actor.exec.heap.young_top += 4;
        actor
            .cold_mut()
            .state_lineage
            .as_mut()
            .unwrap()
            .record_if_changed(None, 0xCCC, 900);

        // Restore zero-swizzle checkpoint!
        assert!(actor.restore_slice_checkpoint(&ckpt, |_| Some(Arc::clone(&m))));
        assert_eq!(actor.hot.pc, 7);
        assert_eq!(actor.hot.x[0], tup_w);
        assert_eq!(actor.exec.heap.young_top, tup_idx + 3);
        assert_eq!(actor.exec.heap.young[tup_idx + 1], RawWord::small(11));
        assert_eq!(actor.exec.heap.young[tup_idx + 2], RawWord::small(22));
        let restored_lineage = actor
            .exec
            .cold_suspended
            .as_ref()
            .unwrap()
            .state_lineage
            .as_ref()
            .unwrap()
            .ordered_entries();
        assert_eq!(restored_lineage.len(), 1);
        assert_eq!(restored_lineage[0].post_state_digest, 0xBBB);
    }

    #[cfg(feature = "beam")]
    #[test]
    fn actor_slice_checkpoint_preserves_old_refc_bins_writable_bins_watermark_mailbox_side_and_pid_guard()
     {
        let m = Arc::new(CodeModule::new(1, &[], [], &[], 0));
        let pid = RawWord::local_pid(0, 0, 11);
        let mut actor = Actor::new_beam(pid, Arc::clone(&m), 64, 32);

        // 1. Allocate an off-heap Shared RefcBin (> 64 B) and promote its slot to `in_old = true`
        //    (not referenced from Young!), plus a freed hole + a Writable binary!
        let old_bin_id = actor.exec.heap.bins.alloc_shared_bytes(&[0xAB; 128]);
        actor.exec.heap.bins.slots[old_bin_id as usize].in_old = true;
        let hole_bin_id = actor.exec.heap.bins.alloc_shared_bytes(&[0x11; 96]);
        // Sweep `hole_bin_id` (`in_old == false`, `marked_young == false`) to populate `free_head`:
        actor.exec.heap.collect_minor(&mut [], None);
        assert!(
            actor.exec.heap.bins.slots[hole_bin_id as usize]
                .backing
                .is_none()
        );
        assert!(
            actor.exec.heap.bins.slots[old_bin_id as usize]
                .backing
                .is_some()
        );

        let writable_vec = dreamvm_core_heap::region::alloc_tracked_bin_vec(&[0xCD; 80], 64);
        let writable_id = actor.exec.heap.bins.alloc_writable(writable_vec);
        actor.exec.heap.bins.slots[writable_id as usize].in_old = true;
        assert!(actor.exec.heap.bins.is_writable(writable_id));

        // 2. Put a `SPACE_YOUNG` 2-tuple root on the Y stack (`saved_words[0]`) with `young_stack_watermark = 0`:
        actor.exec.heap.reserve_young(3);
        let y_tup_idx = actor.exec.heap.young_top;
        actor.exec.heap.young[y_tup_idx] = RawWord::tuple_header(2);
        actor.exec.heap.young[y_tup_idx + 1] = RawWord::small(701);
        actor.exec.heap.young[y_tup_idx + 2] = RawWord::small(702);
        actor.exec.heap.young_top = y_tup_idx + 3;
        let y_tup_w = RawWord::direct(
            dreamvm_core_word::TAG_TUPLE,
            dreamvm_core_word::SPACE_YOUNG,
            y_tup_idx,
        );
        if let ExecutionHome::Beam(beam) = &mut actor.exec.home {
            beam.saved_words.push(y_tup_w);
            beam.young_stack_watermark = 0;
        }
        actor.hot.y_top = 1;

        // 3. Populate `MailboxSide` (`causal_tokens` + `self_sends`) and `ColdSuspendedState::active_aliases`:
        let ctok = CausalToken::new_ingress(0x00CA_FE77, 5, 0, pid, 1_000);
        actor.exec.mailbox.push_back_with_seq_and_causal(
            RawWord::small(42),
            None,
            Some(Box::new(ctok)),
        );
        actor.exec.mailbox.hold_self_send(RawWord::small(99));
        actor.cold_mut().active_aliases.push(0xABCD_EF01);

        let ckpt = actor
            .capture_slice_checkpoint()
            .expect("capture checkpoint");

        // 4. Advance & corrupt post-checkpoint state: raise `young_stack_watermark`, drain mailbox,
        //    wipe `active_aliases`, and verify slot-reuse (`pid` mismatch) is rejected!
        if let ExecutionHome::Beam(beam) = &mut actor.exec.home {
            beam.saved_words.push(RawWord::small(1));
            beam.saved_words.push(RawWord::small(2));
            beam.young_stack_watermark = 3;
        }
        let _ = actor
            .exec
            .mailbox
            .pop_front_with_causal(&mut actor.hot.msg_head, &mut actor.hot.save_cursor);
        let _ = actor.exec.mailbox.take_self_send();
        actor.cold_mut().active_aliases.clear();

        let reused_pid = RawWord::local_pid(0, 1, 11);
        let mut reused_actor = Actor::new_beam(reused_pid, Arc::clone(&m), 64, 32);
        assert!(
            !reused_actor.restore_slice_checkpoint(&ckpt, |_| Some(Arc::clone(&m))),
            "restore_slice_checkpoint must reject generational slot reuse with mismatched pid!"
        );

        // 5. Restore checkpoint onto `actor`, then IMMEDIATELY run Minor GC (`collect_minor_all`)!
        assert!(actor.restore_slice_checkpoint(&ckpt, |_| Some(Arc::clone(&m))));
        actor.collect_minor_all(None);

        // `SPACE_OLD` RefcBin and Writable binary must survive Minor GC intact!
        assert_eq!(
            actor.exec.heap.bins.get_slice(old_bin_id, 128),
            Some(&[0xAB; 128][..]),
            "SPACE_OLD RefcBin must retain in_old=true across checkpoint restore + Minor GC"
        );
        assert!(
            actor.exec.heap.bins.is_writable(writable_id),
            "BinBacking::Writable must remain writable after checkpoint restore"
        );
        // `saved_words[0]` tuple must have been traced (because `young_stack_watermark == 0` was restored!):
        if let ExecutionHome::Beam(beam) = &actor.exec.home {
            let relocated = beam.saved_words[0];
            let pair = actor
                .exec
                .heap
                .with_turn_read(relocated, |read, bw| {
                    Some((
                        read.tuple_element_1based(bw, 1)?.as_small()?,
                        read.tuple_element_1based(bw, 2)?.as_small()?,
                    ))
                })
                .flatten();
            assert_eq!(pair, Some((701, 702)));
        }
        // `MailboxSide` causal token + `self_sends` + `active_aliases` must be intact!
        assert_eq!(
            actor.exec.mailbox.take_self_send(),
            Some(RawWord::small(99))
        );
        let popped = actor
            .exec
            .mailbox
            .pop_front_with_causal(&mut actor.hot.msg_head, &mut actor.hot.save_cursor);
        assert_eq!(
            popped,
            Some((
                RawWord::small(42),
                MessageCausalToken::Token(Box::new(ctok))
            ))
        );
        assert_eq!(
            actor
                .exec
                .cold_suspended
                .as_ref()
                .unwrap()
                .active_aliases
                .as_slice(),
            &[0xABCD_EF01]
        );
    }

    #[cfg(feature = "beam")]
    #[test]
    fn full_gc_resets_young_stack_watermark_for_active_and_parked_beam_frames() {
        let m = Arc::new(CodeModule::new(1, &[], [], &[], 0));
        let pid = RawWord::local_pid(0, 1, 77);
        let mut actor = Actor::new_beam(pid, Arc::clone(&m), 128, 64);

        // Allocate a 2-tuple on young and promote it to `SPACE_OLD` via two minor GCs
        // so it represents a genuinely tenured Y-register below `young_stack_watermark`.
        actor.exec.heap.reserve_young(3);
        let y_idx = actor.exec.heap.young_top;
        actor.exec.heap.young[y_idx] = RawWord::tuple_header(2);
        actor.exec.heap.young[y_idx + 1] = RawWord::small(111);
        actor.exec.heap.young[y_idx + 2] = RawWord::small(222);
        actor.exec.heap.young_top = y_idx + 3;
        let tup = RawWord::direct(
            dreamvm_core_word::TAG_TUPLE,
            dreamvm_core_word::SPACE_YOUNG,
            y_idx,
        );
        if let ExecutionHome::Beam(beam) = &mut actor.exec.home {
            beam.saved_words.push(tup);
        }
        actor.collect_minor_all(None);
        actor.collect_minor_all(None);
        let old_tup = match &actor.exec.home {
            ExecutionHome::Beam(beam) => beam.saved_words[0],
            _ => panic!("expected Beam home"),
        };
        assert_eq!(old_tup.ptr_space(), dreamvm_core_word::SPACE_OLD);

        let mut parked_saved = Vec::new_in(OriginAlloc::new());
        parked_saved.push(RawWord::small(1));
        parked_saved.push(RawWord::small(2));
        parked_saved.push(old_tup);
        let parked_beam = BeamHome {
            module: Arc::clone(&m),
            active_mod_id: 0,
            initial_slack_compacted: false,
            ic_table: Vec::new_in(OriginAlloc::new()),
            call_frames: Vec::new_in(OriginAlloc::new()),
            catch_frames: Vec::new_in(OriginAlloc::new()),
            saved_words: parked_saved,
            young_stack_watermark: 3,
        };

        if let ExecutionHome::Beam(beam) = &mut actor.exec.home {
            beam.young_stack_watermark = 1;
        }
        actor.cold_mut().caller_frames.push(ParkedActivation::Beam(
            crate::homes::ParkedBeamActivation {
                beam: parked_beam,
                return_trace_frames: Vec::new_in(OriginAlloc::new()),
                saved_profile_currents: Vec::new_in(OriginAlloc::new()),
                call_site: crate::homes::CommittedCallSite {
                    callee_mfa: (0, 0, 0),
                    caller_mod_id: 0,
                    call_pc: 0,
                    completion: crate::homes::CallSiteCompletion::TailReturn,
                    site_kind: crate::homes::NativeCallSiteKind::ExportBif {
                        error_info_module: None,
                    },
                    orig_args: Vec::new_in(OriginAlloc::new()),
                },
                outcome_slot: None,
            },
        ));

        // Full GC evacuates `SPACE_OLD -> SPACE_YOUNG`, so both the active `BeamHome`
        // and the parked `BeamHome` must reset `young_stack_watermark` to `0`.
        actor.collect_full_all(None, false);

        if let ExecutionHome::Beam(beam) = &actor.exec.home {
            assert_eq!(beam.young_stack_watermark, 0);
            assert_eq!(
                beam.saved_words[0].ptr_space(),
                dreamvm_core_word::SPACE_YOUNG
            );
        } else {
            panic!("expected Beam home");
        }
        let Some(ParkedActivation::Beam(parked)) = actor
            .exec
            .cold_suspended
            .as_ref()
            .and_then(|c| c.caller_frames.first())
        else {
            panic!("expected parked Beam activation");
        };
        assert_eq!(parked.beam.young_stack_watermark, 0);
        assert_eq!(
            parked.beam.saved_words[2].ptr_space(),
            dreamvm_core_word::SPACE_YOUNG
        );
    }

    #[test]
    fn slice_budget_handle_encodes_preemptive_updates_and_immutable_cooperative() {
        let h = SliceBudgetHandle::default_preemptive();
        assert!(!h.is_cooperative());
        assert_eq!(h.load_turn_budget(), CONTEXT_REDS);
        assert_eq!(h.context_reductions(), CONTEXT_REDS);
        assert_eq!(
            h.policy(),
            SlicePreemptionPolicy::Preemptive(NonZeroU32::new(CONTEXT_REDS).unwrap())
        );

        let r500 = NonZeroU32::new(500).unwrap();
        h.set_reductions(r500).expect("preemptive update 500");
        assert_eq!(h.load_turn_budget(), 500);
        assert_eq!(h.policy(), SlicePreemptionPolicy::Preemptive(r500));

        h.set_reductions(NonZeroU32::MAX)
            .expect("preemptive update MAX");
        assert_eq!(h.load_turn_budget(), u32::MAX);
        assert!(!h.is_cooperative());

        let coop = SliceBudgetHandle::cooperative();
        assert!(coop.is_cooperative());
        assert_eq!(coop.load_turn_budget(), u32::MAX);
        assert_eq!(coop.context_reductions(), u32::MAX);
        assert_eq!(coop.policy(), SlicePreemptionPolicy::Cooperative);
        assert_eq!(
            coop.set_reductions(r500),
            Err(CooperativePolicyImmutableError)
        );
        assert!(coop.is_cooperative());
    }

    #[test]
    fn cold_save_calls_validates_bounds_and_rings_oldest_entries() {
        let mut cold = ColdSuspendedState::new_empty();
        assert_eq!(cold.save_calls, 0);
        assert_eq!(cold.set_save_calls(SavedCall::MAX_SAVE_CALLS + 1), None);
        assert_eq!(cold.set_save_calls(2), Some(0));

        cold.record_saved_call(SavedCall::Send);
        cold.record_saved_call(SavedCall::Receive);
        cold.record_saved_call(SavedCall::Timeout);
        assert_eq!(cold.last_calls.len(), 2);
        assert_eq!(cold.last_calls[0], SavedCall::Receive);
        assert_eq!(cold.last_calls[1], SavedCall::Timeout);

        assert_eq!(cold.set_save_calls(0), Some(2));
        assert!(cold.last_calls.is_empty());
    }

    #[test]
    fn detach_sharing_literals_within_blocks_exponential_dag() {
        use crate::kernel::DetachedTerm;

        let mut owner = dreamvm_core_heap::RegionOwner::with_capacity(4096, 0);
        let (root, _) = owner
            .with_heap_mut(|h| {
                let mut cur = h.alloc_tuple2(RawWord::small(0), RawWord::small(0));
                for _ in 0..26 {
                    cur = h.alloc_tuple2(cur, cur);
                }
                cur
            })
            .unwrap();
        // `T26` flattens to > 2^27 words (> 1 GiB) if unbounded; budgeted detach must fail fast.
        assert!(
            DetachedTerm::from_owner_sharing_literals_within(&mut owner, root, 4096).is_err(),
            "exponential shared DAG must be rejected by word budget instead of flattening"
        );
    }

    #[test]
    fn internal_wait_park_suppresses_message_wake_and_handles_suspended_resume() {
        use crate::kernel::{
            DetachedTerm, PidSlotDirectory, SignalEnvelope, SignalFoldResult,
            fold_signal_into_actor,
        };

        let m = Arc::new(CodeModule::new(1, &[], [], &[], 0));
        let mut wheel = LocalTimerWheel::new(0);
        let mut actor = Actor::new_beam(RawWord::local_pid(0, 0, 1), Arc::clone(&m), 256, 0);
        actor.hot.status = ActorStatus::WaitingRecv;
        actor.cold_mut().parked_on_internal_wait = true;

        // Spurious normal message must NOT wake an internal wait park (`AwaitDirty` / `ProcessInfoWait` / `TraceChangeWait`).
        assert!(!actor.wake_on_message(&mut wheel));
        assert_eq!(actor.hot.status, ActorStatus::WaitingRecv);
        assert!(
            actor
                .exec
                .cold_suspended
                .as_ref()
                .unwrap()
                .parked_on_internal_wait
        );

        // `wake_from_park` clears the flag and makes the actor runnable.
        assert!(actor.wake_from_park());
        assert_eq!(actor.hot.status, ActorStatus::Runnable);
        assert!(
            !actor
                .exec
                .cold_suspended
                .as_ref()
                .unwrap()
                .parked_on_internal_wait
        );

        // Verify `TraceChanged`, `ProcessInfoReply`, and `DirtyNifDone` delivered while
        // `ActorStatus::Suspended` route through `wake_from_park()` and promote
        // `suspend_prior_status = Runnable` so a later resume wakes cleanly instead of wedging.
        let dir = PidSlotDirectory::new(1, 10, 11, 12);
        for sig in [
            SignalEnvelope::TraceChanged,
            SignalEnvelope::ProcessInfoReply {
                result: DetachedTerm::immediate(RawWord::small(0)),
            },
            SignalEnvelope::DirtyNifDone,
        ] {
            let mut a = Actor::new_beam(RawWord::local_pid(0, 0, 2), Arc::clone(&m), 256, 0);
            a.hot.status = ActorStatus::WaitingRecv;
            {
                let cold = a.cold_mut();
                cold.parked_on_internal_wait = true;
                cold.suspend_prior_status = ActorStatus::WaitingRecv;
                match &sig {
                    SignalEnvelope::TraceChanged => {
                        cold.trace_change_wait = Some(TraceChangeWait {
                            pending: 1,
                            matches: 1,
                        });
                    }
                    SignalEnvelope::ProcessInfoReply { .. } => {
                        cold.process_info_wait = Some(RawWord::local_pid(0, 0, 99));
                    }
                    _ => {}
                }
            }
            a.hot.status = ActorStatus::Suspended;

            let res = fold_signal_into_actor(&mut a, sig, &dir, &mut wheel);
            assert!(matches!(res, SignalFoldResult::KeepRunning { woke: false }));
            assert_eq!(a.hot.status, ActorStatus::Suspended);
            let cold = a.exec.cold_suspended.as_ref().unwrap();
            assert!(!cold.parked_on_internal_wait);
            assert_eq!(
                cold.suspend_prior_status,
                ActorStatus::Runnable,
                "waking a suspended internal-wait actor must promote suspend_prior_status to Runnable"
            );
        }
    }
}
