//! Per-MFA match-spec storage + per-session trace registries.
//!
//! These are the *container-independent* trace state types: the per-MFA
//! pattern table ([`TraceRegistry`]), the per-session map ([`SessionMap`]),
//! the opaque session handle ([`TraceSessionHandle`]), and the stored
//! match-spec value ([`MatchSpecValue`]). They hold trace state but know
//! nothing about *where* that state is owned -- the per-VM container
//! (`VmRegistries` in `dreamvm-bif-erlang`) embeds a `SessionMap` and the
//! BIF surface drives these types. Extracted from
//! `dreamvm-bif-erlang/src/trace.rs` (observability O8) so the interpreter,
//! the BIF surface, and the scheduler share one home for the types instead
//! of reaching up into the BIF crate.
//!
//! OTP analog: the `erts_trace_session_list` linked list rooted at
//! `erts_trace_session_0` (`erts/emulator/beam/erl_trace.c`) plus the
//! per-function `ErtsCodeInfo` breakpoint metadata.

use std::any::Any;
use std::collections::{HashMap, HashSet};

use dreamvm_term::{ErasedResource, Term};
use erly_symbols::Pid as ErlPid;

/// The `MatchSpec` value stored per MFA.
///
/// DREAM stores a simplified version:
///   - `Enable` = `trace_pattern(MFA, true, ...)` -- trace all calls.
///   - `Disable` = `trace_pattern(MFA, false, ...)` -- disable tracing.
///   - `MatchSpec(Term)` = full match-spec list (stored for read-back, and
///     evaluated at the call site by the L7 interpreter via the shared
///     `dreamvm-ets` TRACE-dialect evaluator -- O1).
#[derive(Debug, Clone)]
pub enum MatchSpecValue {
    /// All calls to this MFA are traced.
    Enable,
    /// Call tracing disabled for this MFA.
    Disable,
    /// Full match-spec stored for read-back; evaluated at the call site.
    MatchSpec(Term),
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
    /// Per-MFA call trace patterns.
    pub patterns: HashMap<MfaKey, MatchSpecValue>,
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
    /// OTP analog: the `tracer` field on `ErtsTraceSession`
    /// (`erts/emulator/beam/erl_trace.h`), seeded by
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
    /// stays readable -- `trace_info({M,F,A}, call_count)` still returns the
    /// preserved count, mirroring OTP. `false` (clear) removes the key from both
    /// sets and drops the counter; `restart`/`true` re-arms it.
    ///
    /// OTP: `pause` clears `ERTS_BPF_COUNT_ACTIVE` but keeps `ERTS_BPF_COUNT`
    /// (`erts/emulator/beam/beam_bp.c:2224`); `erts_is_count_break` reads the
    /// count off `ERTS_BPF_COUNT`, so a paused count is still observable.
    /// `cprof:pause/0` (`tr({'_','_','_'}, pause)`) relies on exactly this --
    /// it pauses the wildcard breakpoint, then `cprof:analyse/1` reads the
    /// per-MFA counts back.
    pub call_count_paused: HashSet<MfaKey>,
    /// Per-MFA call-count accumulators.
    ///
    /// Incremented in `emit_call_event` when the MFA is in `call_count_enabled`.
    /// Reset to 0 when `trace_pattern(MFA, restart, [call_count])` is called.
    ///
    /// OTP source: `erts/emulator/beam/erl_bif_trace.c:call_count_get_and_reset`.
    pub call_counts: HashMap<MfaKey, u64>,
    /// Per-process tracee membership for this session.
    ///
    /// Maps tracee pid -> `(flags_mask, tracer_pid)` for every process that
    /// was registered with this session via `erlang:trace/3` or
    /// `erts_internal:trace/4`.  The `flags_mask` mirrors what was stored on
    /// the process PCB at registration time (so we can re-check TRACE_CALLS
    /// without re-reading the PCB during call dispatch).
    ///
    /// OTP analog: the `ErtsTracerRef` linked-list on `ErtsPTabElementCommon`
    /// (`erts/emulator/beam/erl_ptab.h`), which chains one ref per session for
    /// each traced process.
    pub tracees: HashMap<ErlPid, (u32, ErlPid)>,
}

impl TraceRegistry {
    /// Whether a call to `(module, function, arity)` should be traced.
    pub fn is_call_traced(&self, module: &str, function: &str, arity: u32) -> bool {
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

/// Opaque trace session handle stored as an Erlang resource term.
///
/// Allocated by `erts_internal:trace_session_create/3` and freed by
/// `erts_internal:trace_session_destroy/1`. The `id` is the key into
/// [`SessionMap`] on the per-VM `VmRegistries` (in `dreamvm-bif-erlang`).
///
/// OTP analog: `ErtsTraceSession` in `erl_trace.h`.
pub struct TraceSessionHandle {
    /// Per-VM-unique session identifier. 0 is reserved for the default session.
    pub id: u64,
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
/// `erts_trace_session_0` in `erl_trace.c`.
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

    /// Remove the registry for `session_id` (called by `session_destroy`).
    ///
    /// The default session (0) cannot be destroyed; a destroy call on it
    /// is silently ignored, matching OTP's protection of `erts_trace_session_0`.
    pub fn destroy(&mut self, session_id: u64) {
        if session_id != SESSION_DEFAULT {
            self.0.remove(&session_id);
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
}
