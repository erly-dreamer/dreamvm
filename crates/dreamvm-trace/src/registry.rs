//! Per-MFA match-spec storage and per-session trace registries.
//!
//! The container-independent trace state types: the per-MFA pattern table
//! ([`TraceRegistry`]), the per-session map ([`SessionMap`]), the opaque
//! session handle ([`TraceSessionHandle`]), and the stored match-spec value
//! ([`MatchSpecValue`]). They hold trace state but know nothing about where
//! that state is owned: the per-VM container (`VmRegistries` in
//! `dreamvm-bif-erlang`) embeds a [`SessionMap`] and the BIF surface drives
//! these types. Keeping the types here lets the interpreter, BIF surface,
//! and scheduler share them without reaching up into the BIF crate.
//!
//! OTP analog: the `erts_trace_session_list` linked list rooted at
//! `erts_trace_session_0`, plus the per-function `ErtsCodeInfo` breakpoint
//! metadata.

use std::any::Any;
use std::collections::{HashMap, HashSet};

use dreamvm_term::Pid as ErlPid;
use dreamvm_term::{ErasedResource, OffHeapTerm};

/// The `MatchSpec` value stored per MFA.
///
/// DREAM stores a simplified version:
/// - `Enable` = `trace_pattern(MFA, true, ...)`: trace all calls.
/// - `Disable` = `trace_pattern(MFA, false, ...)`: disable tracing.
/// - `MatchSpec(Term)` = full match-spec list, stored for read-back and
///   evaluated at the call site by the interpreter via the shared
///   `dreamvm-ets` TRACE-dialect evaluator.
#[derive(Debug, Clone)]
pub enum MatchSpecValue {
    /// All calls to this MFA are traced.
    Enable,
    /// Call tracing disabled for this MFA.
    Disable,
    /// Full match-spec stored for read-back; evaluated at the call site.
    MatchSpec(OffHeapTerm),
}

/// A session's trace pattern for one message-event class (`send` or
/// `'receive'`).
///
/// Unlike a call pattern, which is keyed per MFA, a session holds exactly one
/// send pattern and one `'receive'` pattern. `trace:send/3` and `trace:recv/3`
/// (and the legacy `erlang:trace_pattern(send | 'receive', ...)`) replace the
/// whole slot rather than adding a table entry.
///
/// A session starts with both slots enabled and unconditional, so a process
/// that gains the `send` or `'receive'` trace flag reports every message until
/// the pattern narrows it. Setting the pattern to `false` turns the slot off
/// and reports nothing; a match-spec list keeps the slot on and filters.
///
/// OTP analog: `ErtsTracingEvent` (`erts/emulator/beam/erl_trace.h:99`), held
/// per session as the `send_tracing[]` / `receive_tracing[]` arrays;
/// `erl_bif_trace.c:139` seeds both with `on = 1, match_spec = NULL` for every
/// session including the legacy one.
#[derive(Debug, Clone)]
pub struct EventTracing {
    /// Whether the event class is reported at all. `false` suppresses every
    /// event of the class for this session regardless of process trace flags.
    pub on: bool,
    /// The match-spec list filtering the reported events, or `None` for an
    /// unconditional pattern. Only meaningful while `on` is `true`.
    pub match_spec: Option<OffHeapTerm>,
}

impl Default for EventTracing {
    fn default() -> Self {
        Self {
            on: true,
            match_spec: None,
        }
    }
}

/// A per-pid call-time accumulator: how many times the MFA was entered in that
/// pid, and the (exclusive) microseconds spent inside it.
///
/// OTP analog: a `bp_pid_timem_bucket_t` (`{pid, count, accumulator}`) in the
/// per-function `bp_pid_timem_hash`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CallTimeAcc {
    /// Number of times this MFA was entered in this pid (the OTP-exact column).
    pub count: u64,
    /// Exclusive microseconds spent inside this MFA in this pid (wall-volatile).
    pub time_us: u64,
}

/// One frame of the per-pid call-time cursor stack: the instrumented MFA that
/// is currently executing and the monotonic-microsecond timestamp at which it
/// was entered (or last resumed after a nested instrumented call returned).
///
/// OTP analog: the `(ci, accumulator)` pair on `process_breakpoint_trace_t`.
#[derive(Debug, Clone)]
pub struct CallTimeFrame {
    /// The concrete MFA key whose accumulator this frame charges on exit.
    pub mfa: MfaKey,
    /// Monotonic-microsecond timestamp of the most recent (re-)entry.
    pub entered_us: u64,
}

/// A per-pid call-memory accumulator: how many times the MFA was entered in
/// that pid, and the (exclusive) heap WORDS allocated while inside it.
///
/// The `call_memory` analogue of [`CallTimeAcc`]: `count` is the OTP-exact hit
/// column `tprof`'s `combine_trace` folds; `words` is the per-MFA allocated-word
/// measurement (OTP's `allocator`-dependent column). Where `CallTimeAcc` charges
/// elapsed microseconds between consecutive instrumented calls, this charges the
/// process's cumulative allocated-word delta over the same interval, the same
/// single-slot cursor model OTP runs (`get_allocated_words` read at the call seam
/// rather than the monotonic clock).
///
/// OTP analog: a `bp_pid_timem_bucket_t` in the per-function
/// `bp_pid_timem_hash`, where `accumulator` holds allocated words for the
/// memory breakpoint (`erts_trace_call_acc` with the `ERTS_PSD_CALL_MEMORY_BP`
/// slot).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CallMemoryAcc {
    /// Number of times this MFA was entered in this pid (the OTP-exact column).
    pub count: u64,
    /// Exclusive heap words allocated inside this MFA in this pid (the
    /// `call_memory` measurement column, `Words` in `trace_info`'s
    /// `[{Pid, Count, Words}]`).
    pub words: u64,
}

/// One frame of the per-pid call-memory cursor: the instrumented MFA currently
/// executing and the process's cumulative allocated-word count at the moment it
/// was (re-)entered. The `call_memory` analogue of [`CallTimeFrame`]: on the
/// next instrumented call-enter the delta `now_words - entered_words` is charged
/// to this MFA's accumulator, then the cursor advances.
///
/// OTP analog: the `(ci, accumulator)` pair on `process_breakpoint_trace_t`
/// where `accumulator` is `get_allocated_words(c_p, pbt->allocated)`.
#[derive(Debug, Clone)]
pub struct CallMemoryFrame {
    /// The concrete MFA key whose accumulator this frame charges on the next
    /// instrumented call-enter / return.
    pub mfa: MfaKey,
    /// The process's cumulative allocated-word count at the most recent
    /// (re-)entry of this MFA.
    pub entered_words: u64,
}

/// Monotonic time in microseconds, backed by a process-wide `Instant` epoch.
///
/// Used by the call-time accumulator for enter/exit timestamping. Strictly
/// non-decreasing, so `now - entered` never underflows. The absolute origin is
/// arbitrary (first-use); only deltas are meaningful, exactly as OTP's
/// `get_mtime` monotonic source is used in `erts_trace_call_acc`.
pub fn monotonic_micros() -> u64 {
    use std::sync::OnceLock;
    use std::time::Instant;
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    EPOCH.get_or_init(Instant::now).elapsed().as_micros() as u64
}

/// A key into the trace pattern table.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct MfaKey {
    /// Erlang module name string.
    pub module: String,
    /// Erlang function name string.
    pub function: String,
    /// Arity, or `u32::MAX` for a wildcard.
    pub arity: u32,
}

/// The global per-VM trace registry.
#[derive(Debug, Default)]
pub struct TraceRegistry {
    /// The session name passed to `trace:session_create(Name, Tracer, Opts)`
    /// (OTP 27+), stored as its atom-name string. `None` for the default
    /// session (the legacy `erlang:trace/3` path, which has no user name) and
    /// for sessions created before a name was seeded.
    ///
    /// `trace:session_info/1` reports the session as `{Name, Index}`, so the
    /// name must survive from `session_create` to the read-back.
    ///
    /// OTP analog: the `name` field on `ErtsTraceSession`.
    pub name: Option<String>,
    /// Per-MFA call trace patterns.
    pub patterns: HashMap<MfaKey, MatchSpecValue>,
    /// The session's `send` message-event pattern, set by `trace:send/3` and
    /// by the legacy `erlang:trace_pattern(send, MatchSpec, [])`.
    ///
    /// OTP analog: `ErtsTraceSession`'s `send_tracing[]`.
    pub send_tracing: EventTracing,
    /// The session's `'receive'` message-event pattern, set by `trace:recv/3`
    /// and by the legacy `erlang:trace_pattern('receive', MatchSpec, [])`.
    ///
    /// OTP analog: `ErtsTraceSession`'s `receive_tracing[]`.
    pub recv_tracing: EventTracing,
    /// New-process trace flags (for `trace(new, true, FlagList)`).
    pub new_process_flags: u32,
    /// Tracer PID assigned to newly-spawned processes when `new_process_flags != 0`.
    pub new_process_tracer: Option<ErlPid>,
    /// The session-level tracer, set at `trace:session_create(Name, Tracer, [])`
    /// (OTP 27+). When `erts_internal:trace/4` is called on a session whose
    /// flag list carries no explicit `{tracer, Pid}`, this is the tracer the
    /// events route to.
    ///
    /// `None` for the default session (the legacy `erlang:trace/3` path, where
    /// the tracer defaults to the calling process). `:dbg` / `:recon` /
    /// `:redbug` all create a session with a dedicated tracer process and then
    /// call `trace:process(Session, Pid, true, [call])` with no `{tracer,_}` in
    /// the flag list, relying on this session tracer to route events to that
    /// dedicated process rather than to the API caller.
    ///
    /// OTP analog: the `tracer` field on `ErtsTraceSession`, seeded by
    /// `erts_internal:trace_session_create/3`.
    pub session_tracer: Option<ErlPid>,
    /// MFAs for which call-count tracking is enabled.
    ///
    /// Set by `trace_pattern(MFA, MatchSpec, [call_count])`. Cleared when
    /// `trace_pattern(MFA, false, [call_count])` or `trace_pattern(MFA, false, [])`
    /// disables the pattern.
    ///
    /// OTP: `ERTS_PAT_META_FLAGS` + `erts_smp_atomic_t call_count` per-function
    /// on the BEAM code pointer's `ErtsCodeInfo`. DREAM stores a registry-level
    /// set to avoid embedding counters in the code layout.
    pub call_count_enabled: HashSet<MfaKey>,
    /// MFAs whose call-count breakpoint is installed but *paused*.
    ///
    /// Set by `trace_pattern(MFA, pause, [call_count])`. A paused counter stops
    /// incrementing (so the key leaves `call_count_enabled`) but its accumulator
    /// stays readable: `trace_info({M,F,A}, call_count)` still returns the
    /// preserved count, mirroring OTP. `false` (clear) removes the key from both
    /// sets and drops the counter; `restart`/`true` re-arms it.
    ///
    /// OTP: `pause` clears `ERTS_BPF_COUNT_ACTIVE` but keeps `ERTS_BPF_COUNT`;
    /// `erts_is_count_break` reads the count off `ERTS_BPF_COUNT`, so a paused
    /// count is still observable. `cprof:pause/0` (`tr({'_','_','_'}, pause)`)
    /// relies on exactly this: it pauses the wildcard breakpoint, then
    /// `cprof:analyse/1` reads the per-MFA counts back.
    pub call_count_paused: HashSet<MfaKey>,
    /// Per-MFA call-count accumulators.
    ///
    /// Incremented in `emit_call_event` when the MFA is in `call_count_enabled`.
    /// Reset to 0 when `trace_pattern(MFA, restart, [call_count])` is called.
    ///
    /// OTP analog: `call_count_get_and_reset`.
    pub call_counts: HashMap<MfaKey, u64>,
    /// MFAs for which call-time tracking is enabled (`:eprof` substrate).
    ///
    /// Set by `trace_pattern(MFA, MatchSpec, [call_time])`. The `call_time`
    /// analogue of [`Self::call_count_enabled`]: where `call_count` records
    /// only a per-MFA hit count, `call_time` additionally accumulates the
    /// (exclusive) wall time spent inside the function, broken out per pid.
    ///
    /// OTP: `ERTS_BPF_TIME_TRACE | ERTS_BPF_TIME_TRACE_ACTIVE` set by
    /// `erts_set_time_trace_bif`; the per-function `BpDataTime` word holds the
    /// accumulator. `eprof:set_pattern_trace/2` installs `[call_time]` on the
    /// `{'_','_','_'}` wildcard.
    pub call_time_enabled: HashSet<MfaKey>,
    /// MFAs whose call-time breakpoint is installed but *paused*.
    ///
    /// Set by `trace_pattern(MFA, pause, [call_time])`. `eprof` pauses the
    /// pattern on `profile_stop` and *then* reads the accumulators back via
    /// `trace_info(Mfa, call_time)`, so a paused breakpoint must keep its
    /// per-pid accumulators readable while no longer accumulating new samples,
    /// exactly the `call_count` pause contract. `false` clears the accumulator;
    /// `restart` zeroes it.
    ///
    /// OTP: `pause` clears `ERTS_BPF_TIME_TRACE_ACTIVE` but keeps
    /// `ERTS_BPF_TIME_TRACE`, so the count list survives.
    pub call_time_paused: HashSet<MfaKey>,
    /// Per-MFA, per-pid call-time accumulators.
    ///
    /// `call_times[mfa][pid] = (count, time_us)`: the per-pid call count and
    /// the (exclusive) microseconds spent inside that MFA. Read back by
    /// `trace_info(Mfa, call_time)` as `[{Pid, Count, Sec, USec}]` where
    /// `Sec = time_us / 1_000_000` and `USec = time_us rem 1_000_000`.
    ///
    /// `count` is the deterministic, OTP-exact column (eprof reports it);
    /// `time_us` is wall-volatile (asserted present, never by value).
    ///
    /// OTP analog: `erts_build_timem_info` builds `TUPLE4(pid, count, sec,
    /// usec)` per bucket from the `bp_pid_timem_hash`.
    pub call_times: HashMap<MfaKey, HashMap<ErlPid, CallTimeAcc>>,
    /// Per-pid call-time cursor: the instrumented MFA currently executing in
    /// that pid plus when it was entered (microseconds, monotonic).
    ///
    /// Mirrors the enter-side of OTP's per-process `process_breakpoint_trace_t`
    /// (`pbt`, the `ERTS_PROC_GET_CALL_TIME` slot): on each call-enter the
    /// previously active instrumented MFA's elapsed time (`now - entered`) is
    /// flushed into its accumulator, then the cursor advances to the new callee
    /// at `now`. A single slot per pid (not a stack), so this charges each
    /// instrumented MFA the wall time from its entry until the *next*
    /// instrumented call in the same pid: bounded, leak-free, and requiring no
    /// return-pairing (which would entangle the interpreter's tail-call
    /// machinery). The per-pid CALL COUNT is exact regardless; the microseconds
    /// are wall-volatile (asserted present, never by value, per the eprof
    /// differential discipline).
    ///
    /// OTP keeps the slot in process-local PSD and additionally restores the
    /// caller on `return_to` for *exclusive* (self) time; DREAM keeps the slot
    /// in the registry keyed by pid and drops the return-restore refinement.
    ///
    /// OTP analog: `erts_trace_call_acc`.
    pub call_time_cursors: HashMap<ErlPid, CallTimeFrame>,
    /// MFAs for which call-memory tracking is enabled (`tprof` `call_memory`
    /// type, OTP 27+).
    ///
    /// Set by `trace_pattern(MFA, MatchSpec, [call_memory])`. The `call_memory`
    /// analogue of [`Self::call_time_enabled`]: OTP accounts the per-call heap
    /// words allocated, broken out per pid, alongside the hit count
    /// (`trace_info(MFA, call_memory)` -> `[{Pid, Count, Words}]`).
    ///
    /// DREAM accounts both the per-pid hit count and cumulative allocated heap
    /// words. The interpreter maintains a process-level allocated-word counter
    /// while call-memory tracing is active. Call-enter and return hooks snapshot
    /// that counter and charge each delta through
    /// [`Self::call_memory_cursors`] into [`Self::call_memories`].
    ///
    /// OTP: `ERTS_BPF_MEM_TRACE | ERTS_BPF_MEM_TRACE_ACTIVE` set by
    /// `erts_set_memory_trace_bif`; the per-function `BpDataTime`-shaped
    /// accumulator holds `{count, allocated}`. `tprof`'s `enable_pattern`
    /// installs `[call_memory]` on the `{'_','_','_'}` wildcard.
    pub call_memory_enabled: HashSet<MfaKey>,
    /// MFAs whose call-memory breakpoint is installed but *paused*.
    ///
    /// `tprof` pauses the wildcard pattern (`trace:function(Session,
    /// {'_','_','_'}, pause, [call_memory])`) after the profiled run and *then*
    /// reads each MFA back with `trace_info(MFA, call_memory)`, so a paused
    /// breakpoint must keep its per-pid counts readable while no longer
    /// accumulating. Mirrors the `call_count` / `call_time` pause contract.
    /// `false` clears the counts; `restart` zeroes them.
    pub call_memory_paused: HashSet<MfaKey>,
    /// Per-MFA, per-pid call-memory accumulators (hit count + allocated words).
    ///
    /// `call_memories[mfa][pid] = CallMemoryAcc { count, words }`. Read back by
    /// `trace_info(Mfa, call_memory)` as `[{Pid, Count, Words}]`. The `Count`
    /// column is OTP-exact: it is the same per-call hit count `call_count`
    /// records, which is what `tprof`'s `combine_trace({call_memory, Mem})`
    /// sums. The `Words` column is the cumulative heap words allocated while
    /// inside this MFA, charged by the per-pid [`Self::call_memory_cursors`]
    /// delta (the `call_time` allocated-words analogue); a non-zero `Words` is
    /// what lets `tprof`'s `Words > 0` filter keep the entry.
    pub call_memories: HashMap<MfaKey, HashMap<ErlPid, CallMemoryAcc>>,
    /// Per-pid call-memory cursor: the instrumented MFA currently executing in
    /// that pid plus the process's cumulative allocated-word count when it was
    /// entered.
    ///
    /// The `call_memory` analogue of [`Self::call_time_cursors`]: a single slot
    /// per pid (not a stack). On each instrumented call-enter the previously
    /// active MFA's allocated-word delta (`now_words - entered_words`) is flushed
    /// into its accumulator, then the cursor advances to the new callee at the
    /// current word count. This charges each instrumented MFA the words
    /// allocated from its entry until the *next* instrumented call in the same
    /// pid: bounded, leak-free, no return-pairing required, mirroring the
    /// `call_time` model exactly.
    ///
    /// OTP analog: `erts_trace_call_acc` with the `ERTS_PSD_CALL_MEMORY_BP`
    /// slot; `accum` is `get_allocated_words(c_p, pbt->allocated)`.
    pub call_memory_cursors: HashMap<ErlPid, CallMemoryFrame>,
    /// Per-process tracee membership for this session.
    ///
    /// Maps tracee pid -> `(flags_mask, tracer_pid)` for every process that
    /// was registered with this session via `erlang:trace/3` or
    /// `erts_internal:trace/4`.  The `flags_mask` mirrors what was stored on
    /// the process PCB at registration time (so we can re-check TRACE_CALLS
    /// without re-reading the PCB during call dispatch).
    ///
    /// OTP analog: the `ErtsTracerRef` linked-list on `ErtsPTabElementCommon`,
    /// which chains one ref per session for each traced process.
    pub tracees: HashMap<ErlPid, (u32, ErlPid)>,
    /// MFAs whose call-trace pattern was installed with the `local` scope
    /// (`trace_pattern(MFA, MS, [local])`), as opposed to the default `global`
    /// scope. Tracks only the scope of an *active* pattern in [`Self::patterns`];
    /// a key here is also present in `patterns` with a non-`Disable` value.
    ///
    /// `trace_info({M,F,A}, traced)` reports `local` when the covering pattern
    /// key is in this set, `global` when it is in `patterns` but NOT here, and
    /// `false` when no active pattern covers the MFA. OTP distinguishes the two
    /// because only a `local` pattern arms the per-call `return_to` breakpoint;
    /// a `global` pattern traces the exported entry only.
    ///
    /// OTP analog: the `BeamInstr` breakpoint distinguishes
    /// `ERTS_BPF_GLOBAL_TRACE` from `ERTS_BPF_LOCAL_TRACE`; DREAM records the
    /// scope registry-side rather than embedding it in the code layout.
    pub local_patterns: HashSet<MfaKey>,
}

impl TraceRegistry {
    /// Whether a call to `(module, function, arity)` should be traced.
    ///
    /// Matches the exact key only; a wildcard pattern
    /// (`trace_pattern({M, '_', '_'}, ...)`) does not answer here.
    pub fn is_call_traced(&self, module: &str, function: &str, arity: u32) -> bool {
        // The overwhelmingly common state is a session with no patterns at
        // all. Answering it from the map's length costs nothing, where
        // building the owned key first allocates two `String`s per query.
        if self.patterns.is_empty() {
            return false;
        }
        let key = MfaKey {
            module: module.to_string(),
            function: function.to_string(),
            arity,
        };
        match self.patterns.get(&key) {
            Some(MatchSpecValue::Enable) | Some(MatchSpecValue::MatchSpec(_)) => true,
            Some(MatchSpecValue::Disable) | None => false,
        }
    }
}

/// Session ID for the legacy (session-less) `erlang:trace/3` path.
///
/// OTP uses an implicit `erts_trace_session_0` as the default session for the
/// pre-27 `erlang:trace/3` API. DREAM uses session ID 0 as the same sentinel.
pub const SESSION_DEFAULT: u64 = 0;

/// Opaque trace session handle stored in the resource slot of the strong
/// `{Resource, WeakRef}` Erlang session term.
///
/// Allocated by `erts_internal:trace_session_create/3` and freed by
/// `erts_internal:trace_session_destroy/1`. The `id` is the key into
/// [`SessionMap`] on the per-VM `VmRegistries` (in `dreamvm-bif-erlang`).
///
/// OTP analog: `ErtsTraceSession`.
pub struct TraceSessionHandle {
    /// Per-VM-unique session identifier. 0 is reserved for the default session.
    pub id: u64,
    /// Name copied into the weak half of the strong session handle.
    pub name: String,
    /// Weak identity copied into the weak half of the strong session handle.
    pub weak_id: u64,
}

impl ErasedResource for TraceSessionHandle {
    fn is_closed(&self) -> bool {
        false
    }

    fn force_close(&self) {}

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// Per-VM map from session ID to its independent trace registry.
///
/// Session 0 (`SESSION_DEFAULT`) is the legacy path used by
/// `erlang:trace/3` and `erlang:trace_pattern/3`.  IDs >= 1 are allocated
/// by `session_create` and freed by `session_destroy`.
///
/// `get_or_default_mut` lazily inserts an empty `TraceRegistry` for any
/// session that has not been written to yet, matching OTP's semantics where
/// the default session always exists and custom sessions exist from
/// `session_create` until `session_destroy`.
///
/// OTP analog: the `erts_trace_session_list` linked list rooted at
/// `erts_trace_session_0`.
#[derive(Debug, Default)]
pub struct SessionMap(pub HashMap<u64, TraceRegistry>);

impl SessionMap {
    /// Borrow the registry for `session_id`, inserting a default entry
    /// if absent (lazy init for the default session and for newly-created
    /// sessions whose first write arrives before any explicit initialisation).
    pub fn get_or_default_mut(&mut self, session_id: u64) -> &mut TraceRegistry {
        self.0.entry(session_id).or_default()
    }

    /// Borrow the registry for `session_id` immutably; returns `None` if
    /// the session has not been written to (i.e. has no state).
    ///
    /// For the default session (`SESSION_DEFAULT`), we lazily return a
    /// static default rather than `None` so legacy read paths always
    /// succeed without prior writes.
    pub fn get(&self, session_id: u64) -> Option<&TraceRegistry> {
        self.0.get(&session_id)
    }

    /// Remove and return the registry for `session_id` (called by
    /// `session_destroy`).
    ///
    /// The default session (0) cannot be destroyed; a destroy call on it
    /// is silently ignored, matching OTP's protection of `erts_trace_session_0`.
    /// Returning the removed state lets the per-VM owner retire any fast-path
    /// counters derived from that session without duplicating map access.
    pub fn destroy(&mut self, session_id: u64) -> Option<TraceRegistry> {
        if session_id != SESSION_DEFAULT {
            self.0.remove(&session_id)
        } else {
            None
        }
    }

    /// Read the `new_process_flags` + `new_process_tracer` for `session_id`.
    ///
    /// Returns `(0, None)` when the session has no state yet (same as a
    /// fresh `TraceRegistry`).
    pub fn new_process_trace(&self, session_id: u64) -> (u32, Option<ErlPid>) {
        match self.0.get(&session_id) {
            Some(reg) => (reg.new_process_flags, reg.new_process_tracer.clone()),
            None => (0, None),
        }
    }

    /// The session-level tracer for `session_id`, set at `session_create`
    /// time. `None` when the session has no state yet or was created without
    /// a tracer (the legacy default-session path).
    pub fn session_tracer(&self, session_id: u64) -> Option<ErlPid> {
        self.0
            .get(&session_id)
            .and_then(|r| r.session_tracer.clone())
    }

    /// The session name for `id`, falling back to the atom `session` when a
    /// session was created without a name (the placeholder OTP uses for an
    /// unnamed session).
    fn session_name(&self, id: u64) -> String {
        self.0
            .get(&id)
            .and_then(|r| r.name.clone())
            .unwrap_or_else(|| "session".to_string())
    }

    /// The OTP `Index` for a custom session: its 0-based RANK in the ascending-
    /// sorted list of all live custom session ids.
    ///
    /// OTP's `trace:session_info/1` reports each session as `{Name, Index}`,
    /// where `Index` is the session's slot in the (compacted) live session
    /// array, NOT its allocation counter. DREAM's session ids come from a
    /// monotonic allocator that is not reset between sessions, so the rank, not
    /// the id, is the stable OTP-equivalent index. Returns `None` if `id` is not
    /// a live custom session.
    fn custom_session_index(&self, id: u64) -> Option<u64> {
        if id == SESSION_DEFAULT || !self.0.contains_key(&id) {
            return None;
        }
        let rank = self
            .0
            .keys()
            .filter(|&&k| k != SESSION_DEFAULT && k < id)
            .count();
        Some(rank as u64)
    }

    /// Enumerate the custom sessions matching `pred`, sorted by ascending
    /// session id, as `(Name, Index)` pairs (`Index` = rank per
    /// [`Self::custom_session_index`]).
    ///
    /// The default session ([`SESSION_DEFAULT`]) is never included here; callers
    /// that need it (the `any`-target `session_info(all)` probe) append
    /// `{legacy, default}` themselves, matching OTP's
    /// `erts_internal:trace_info(any, any, session)` shape.
    fn custom_sessions_where<F>(&self, pred: F) -> Vec<(String, u64)>
    where
        F: Fn(u64, &TraceRegistry) -> bool,
    {
        let mut ids: Vec<u64> = self
            .0
            .iter()
            .filter(|(id, reg)| **id != SESSION_DEFAULT && pred(**id, reg))
            .map(|(id, _)| *id)
            .collect();
        ids.sort_unstable();
        ids.into_iter()
            .map(|id| {
                (
                    self.session_name(id),
                    self.custom_session_index(id).unwrap_or(0),
                )
            })
            .collect()
    }

    /// `(Name, Index)` for every custom session that has any trace state at
    /// all: the `session_info(all)` probe (excluding `{legacy, default}`,
    /// which the caller appends). A session created via `session_create` is
    /// included even before any `process/4` or `function/4` call, matching OTP
    /// (the session exists from create until destroy).
    pub fn all_custom_sessions(&self) -> Vec<(String, u64)> {
        self.custom_sessions_where(|_, _| true)
    }

    /// `(Name, Index)` for every custom session tracing `pid`: the
    /// `session_info(Pid)` probe. A session traces `pid` when `pid` is in its
    /// `tracees` membership map.
    pub fn custom_sessions_tracing(&self, pid: &ErlPid) -> Vec<(String, u64)> {
        self.custom_sessions_where(|_, reg| reg.tracees.contains_key(pid))
    }

    /// `(Name, Index)` for every custom session with an active call pattern on
    /// `mfa`: the `session_info(MFA)` probe. A session covers `mfa` when its
    /// pattern table holds a non-`Disable` entry for the exact key.
    pub fn custom_sessions_with_pattern(&self, mfa: &MfaKey) -> Vec<(String, u64)> {
        self.custom_sessions_where(|_, reg| {
            matches!(
                reg.patterns.get(mfa),
                Some(MatchSpecValue::Enable | MatchSpecValue::MatchSpec(_))
            )
        })
    }
}
