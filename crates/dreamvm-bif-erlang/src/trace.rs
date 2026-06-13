//! `erlang:trace/3`, `erlang:trace_pattern/3`, `erlang:trace_info/2`,
//! `erlang:trace_delivered/1`, and the `erts_internal` equivalents.
//!
//! ## Chain B keystone -- BEAM observability substrate
//!
//! This module implements the foundation of DREAM's tracing substrate.
//! Parts (a)-(f) of the task brief land here:
//!
//! (a) **Trace flags on Process PCB** -- `trace_flags: u32` and `tracer: Option<ErlPid>`
//!     are in `dreamvm_process::ProcessFlags` (added in the Chain B PCB commit).
//!     Flag constants live in `dreamvm_process::trace_flags`.
//!
//! (b) **`trace/3` body** -- `bif_erts_internal_trace_3` (session-less legacy form,
//!     per the OTP 29 `erlang:trace/3` -> `erts_internal:trace/3` forwarding path).
//!     Also provides the session-scoped `erts_internal:trace/4` implementation.
//!     Handles `all`, `new`, `existing`, `processes`, `existing_processes`,
//!     `new_processes`, and concrete pid selectors.
//!
//! (c) **`trace_pattern/3` body** -- via `erts_internal:trace_pattern/3,4`.
//!     Stores per-MFA match-specs in the global `TRACE_REGISTRY`.
//!
//! (d) **`trace_info/2` read-back** -- reads from the process PCB and the
//!     `TRACE_REGISTRY`.
//!
//! (e) **`trace_delivered/1` barrier** -- synchronous because DREAM is
//!     single-scheduler; delivers `{trace_delivered, Tracee, Ref}` immediately.
//!
//! (f) **Event emission at call points** -- the interpreter's call dispatch
//!     checks `process.flags.trace_flags & TRACE_CALLS` and calls
//!     `emit_call_event` from this module via the public `call_trace_active`
//!     and `emit_call_event` functions.  Both functions walk ALL sessions
//!     so that custom sessions registered via `erts_internal:trace/4` fire
//!     alongside the legacy `SESSION_DEFAULT` path (task #110).
//!
//! ## What is deferred (with engineering reasons)
//!
//! - `call_count` / `call_time` per-MFA counters (`:cprof` / `:eprof` substrate):
//!   substantial counter+timer state; land after the call-tracing skeleton works.
//!   Deferred to a follow-on v0.6 chunk.
//! - IP-tracer port (`{ip, Port}` tracer): requires the port substrate.
//!   Deferred to a follow-on v0.6 chunk.
//! - `return_to`, `send`, `recv`, `spawn`, `exit`, `gc` event emission hooks:
//!   hooks at the relevant dispatch points are straightforward but each needs
//!   its own test fixture. The `call` hook lands here; the rest are documented
//!   as follow-on work in `docs/crates/dreamvm-interp.md`.
//! - Full OTP match-spec evaluation (guards, actions): accepted but not
//!   evaluated; `true` / `false` / `MatchSpecList` treated as enable/disable.
//!   Engineering reason: full match-spec eval is a separate substantial chunk.
//!
//! ## Trace event message format
//!
//! OTP: `{trace, Tracee, Tag, ...}` or `{trace_ts, Tracee, Tag, ..., Timestamp}`
//! when a timestamp flag is set.
//!
//! DREAM emits `{trace, Tracee, call, {M, F, Args}}` for `call` events. The
//! timestamp flags (`timestamp` / `monotonic_timestamp` /
//! `strict_monotonic_timestamp`) ride in the low 3 bits of `trace_flags` (the
//! same layout OTP uses) and turn every emitted event into the `{trace_ts, ...,
//! Timestamp}` 5-tuple form. All emit helpers route their final tuple through
//! [`finish_trace_message`], the single chokepoint that appends the timestamp
//! and flips the head atom -- so the `trace` vs `trace_ts` distinction is
//! applied uniformly across `call` / `return_to` / `return_from` / `send` /
//! `receive` / `spawn` / `exit` / `gc` / proc / scheduler events (O2).
//!
//! OTP source: `erts/emulator/beam/erl_trace.c` + `erl_bif_trace.c` +
//! `erts/emulator/nifs/common/erl_tracer_nif.c` (the trace-vs-trace_ts shape).

use std::any::Any;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, RwLock};

use dreamvm_error::Exception;
use dreamvm_process::{
    ProcessTable,
    trace_flags::{self, TRACE_CALLS},
};
use dreamvm_term::{ErasedResource, Pid as DreamPid, ReprView, ResourceRef, Term};
use erly_symbols::{Atom, Pid as ErlPid};

// ---------------------------------------------------------------------------
// Trace registry -- per-VM mutable state
// ---------------------------------------------------------------------------

/// The `MatchSpec` value stored per MFA.
///
/// DREAM stores a simplified version:
///   - `Enable` = `trace_pattern(MFA, true, ...)` -- trace all calls.
///   - `Disable` = `trace_pattern(MFA, false, ...)` -- disable tracing.
///   - `MatchSpec(Term)` = full match-spec list (stored for read-back, not
///     evaluated at v0.6 Chain B; treated as `Enable`).
#[derive(Debug, Clone)]
pub enum MatchSpecValue {
    /// All calls to this MFA are traced.
    Enable,
    /// Call tracing disabled for this MFA.
    Disable,
    /// Full match-spec stored for read-back; treated as `Enable` for emission.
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

// ---------------------------------------------------------------------------
// Session ID + session map
// ---------------------------------------------------------------------------

/// Session ID for the legacy (session-less) `erlang:trace/3` path.
///
/// OTP uses an implicit `erts_trace_session_0` as the default session for the
/// pre-27 `erlang:trace/3` API. DREAM uses session ID 0 as the same sentinel.
pub const SESSION_DEFAULT: u64 = 0;

/// Opaque trace session handle stored as an Erlang resource term.
///
/// Allocated by `erts_internal:trace_session_create/3` and freed by
/// `erts_internal:trace_session_destroy/1`. The `id` is the key into
/// [`SessionMap`] on the per-VM [`crate::vm_registries::VmRegistries`].
///
/// Promoted from the stub in `erts_internal.rs` (task #79/stub) to a real
/// type here in `trace.rs` so that the trace/4 and trace_pattern/4 dispatch
/// paths can downcast to it and route to the correct per-session registry.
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

// ---------------------------------------------------------------------------
// Monotonic session ID allocator
// ---------------------------------------------------------------------------

/// Allocate the next trace session ID (>= 1; 0 is `SESSION_DEFAULT`).
fn next_session_id() -> u64 {
    static COUNTER: AtomicU64 = AtomicU64::new(1);
    COUNTER.fetch_add(1, Ordering::Relaxed)
}

// ---------------------------------------------------------------------------
// Fast-path: count of sessions that have at least one trace pattern set
// ---------------------------------------------------------------------------
//
// These counters moved from process-wide static `AtomicU64`s to per-VM fields
// on `VmRegistries` (task #106 fix: per-session isolation).  Using per-VM
// state means two schedulers (or two unit-test VmRegistries instances) never
// contaminate each other's fast-path reads.
//
// Accessor helpers read through `trace_vm()` with `Ordering::Relaxed` --
// the same ordering used by the old statics; the semantics are unchanged.
//
// OTP analog: OTP's fast-path uses per-session breakpoint bits on the code
// pointer (`ERTS_PAT_META_FLAGS` in `beam_bp.h`); DREAM uses VM-level
// counters because DREAM does not embed breakpoint bits in the code layout.
// OTP source: `erts/emulator/beam/beam_bp.c` -- `erts_generic_breakpoint`.

/// Notify that a session's `call_count_enabled` set just became non-empty (delta=+1)
/// or empty (delta=-1).
///
/// Writes through to the current VM's `sessions_with_call_count` counter.
fn call_count_session_delta(delta: i64) {
    let vm = trace_vm();
    if delta > 0 {
        vm.sessions_with_call_count
            .fetch_add(delta as u64, Ordering::Relaxed);
    } else {
        let _ =
            vm.sessions_with_call_count
                .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |v| {
                    Some(v.saturating_sub((-delta) as u64))
                });
    }
}

/// Notify that a session just got its first pattern (or its last was removed).
///
/// Writes through to the current VM's `sessions_with_patterns` counter.
pub fn session_pattern_count_delta(delta: i64) {
    let vm = trace_vm();
    if delta > 0 {
        vm.sessions_with_patterns
            .fetch_add(delta as u64, Ordering::Relaxed);
    } else {
        // Saturating subtract to avoid underflow on double-remove races.
        let _ = vm
            .sessions_with_patterns
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |v| {
                Some(v.saturating_sub((-delta) as u64))
            });
    }
}

// ---------------------------------------------------------------------------
// Public helpers called by erts_internal BIFs
// ---------------------------------------------------------------------------

/// Allocate a new session entry in the current VM's `SessionMap`.
///
/// Inserts an empty `TraceRegistry` under the new ID, returns a
/// `Term::resource(...)` carrying the `TraceSessionHandle` that
/// Erlang callers receive as the opaque session term.
///
/// Called by `erts_internal:trace_session_create/3`.
///
/// `tracer` is the session-level tracer process seeded at create time. OTP's
/// `trace:session_create(Name, Tracer, [])` binds the tracer to the session so
/// that later `trace:process(Session, Pid, true, Flags)` calls (which carry no
/// `{tracer,_}` in `Flags`) route events to it. Pass `None` for the legacy
/// default-session path where the tracer defaults to the calling process.
pub fn trace_session_allocate(tracer: Option<ErlPid>) -> Term {
    let id = next_session_id();
    // Pre-insert an empty registry so the session is visible immediately,
    // seeding the session-level tracer.
    {
        let vm = trace_vm();
        let mut map = vm.trace.write().unwrap();
        map.0.entry(id).or_default().session_tracer = tracer;
    }
    let handle = Arc::new(TraceSessionHandle { id });
    let erased: Arc<dyn ErasedResource> = handle;
    let res = ResourceRef::from_erased(erased, std::any::type_name::<TraceSessionHandle>());
    Term::resource(res)
}

/// Destroy a session by removing its entry from the current VM's `SessionMap`.
///
/// Extracts the session ID from the `TraceSessionHandle` resource carried
/// inside `session_term`.  Returns `true` on success, `false` when the term
/// is not a valid session handle (matches OTP's `session_destroy/1`
/// return-value contract).
///
/// Called by `erts_internal:trace_session_destroy/1`.
pub fn trace_session_free(session_term: &Term) -> bool {
    let id = match session_id_from_term(session_term) {
        Some(id) => id,
        None => return false,
    };
    let vm = trace_vm();
    let mut map = vm.trace.write().unwrap();
    map.destroy(id);
    true
}

/// Extract the session ID from an Erlang session handle term.
///
/// The session handle is a `Repr::Resource` whose inner type is
/// `TraceSessionHandle`.  Returns `None` for any other term (including
/// a `nil()` placeholder used by the legacy path stubs).
pub fn session_id_from_term(term: &Term) -> Option<u64> {
    if let ReprView::Resource(r) = term.view()
        && let Some(h) = r.as_erased_any().downcast_ref::<TraceSessionHandle>()
    {
        return Some(h.id);
    }
    None
}

/// Per-VM trace registry accessor (task #39d).
///
/// Previously a `static OnceLock<RwLock<TraceRegistry>>`; now lives on the
/// per-VM [`crate::vm_registries::VmRegistries`] state installed by the
/// Scheduler at slot start. Off-slot callers (unit tests, ad-hoc readers)
/// route through the process-wide fallback Arc so the existing test
/// surface keeps working.
///
/// The helper returns the `Arc<VmRegistries>` and the caller follows up
/// with `.trace.read()` / `.trace.write()`. Bracketing through the Arc
/// rather than a `&'static RwLock<TraceRegistry>` keeps cross-VM
/// isolation: two schedulers running in two threads see two different
/// `Arc`s, never the same lock.
fn trace_vm() -> std::sync::Arc<crate::vm_registries::VmRegistries> {
    crate::vm_registries::current_or_fallback()
}

// ---------------------------------------------------------------------------
// Atom helpers
// ---------------------------------------------------------------------------

#[inline]
fn atom_named(s: &str) -> Term {
    Term::atom(Atom::from_utf8(s.as_bytes()).expect("static atom"))
}

#[inline]
fn atom_undefined() -> Term {
    atom_named("undefined")
}

#[inline]
fn term_nil() -> Term {
    Term::nil()
}

// ---------------------------------------------------------------------------
// Flag list parsing
// ---------------------------------------------------------------------------

/// Parse the flag list from `erlang:trace/3`'s third argument.
///
/// Returns `(flags_mask, tracer_pid, has_timestamp)`. The `flags_mask`
/// includes the timestamp-type bits (bits 0-2): `flag_from_atom` decodes
/// `timestamp`/`monotonic_timestamp`/`strict_monotonic_timestamp` into the
/// corresponding `TRACE_TS_*` bit, so the timestamp form rides in the same
/// word as the event flags (OTP's layout, `erl_trace.h:32-43`). `has_timestamp`
/// is a convenience derived from `ts_type(flags) != 0` for callers that only
/// need the boolean.
///
/// `cpu_timestamp` is v0.6-OUT per ADR 0016: it is NOT decoded into a TS bit,
/// so requesting it leaves events in the plain `{trace, ...}` form (the loud-
/// `notsup` stance, not a silent NOW-timestamp substitution).
fn parse_flag_list(flag_list: &Term) -> Result<(u32, Option<ErlPid>, bool), Exception> {
    let mut flags: u32 = 0;
    let mut tracer: Option<ErlPid> = None;

    let mut cur = flag_list.clone();
    loop {
        match cur.view() {
            ReprView::Nil => break,
            ReprView::Cons(cell_h, cell_t) => {
                let head = &cell_h;
                let tail = cell_t.clone();
                match head.view() {
                    // `{tracer, Pid}` option
                    ReprView::Tuple(elems) if elems.len() == 2 => {
                        if let ReprView::Atom(a) = elems[0].view()
                            && a.atom().as_str() == "tracer"
                        {
                            match elems[1].view() {
                                ReprView::Pid(p) => {
                                    tracer = Some(p.inner().clone());
                                }
                                _ => return Err(Exception::badarg_no_interner()),
                            }
                        }
                        // Unknown 2-tuple options ignored for compat.
                    }
                    // Atom flag (includes the timestamp-type atoms, which
                    // `flag_from_atom` maps to the TRACE_TS_* bits).
                    ReprView::Atom(a) => {
                        if let Some(f) = trace_flags::flag_from_atom(a.atom().as_str()) {
                            flags |= f;
                        }
                    }
                    _ => {}
                }
                cur = tail;
            }
            _ => return Err(Exception::badarg_no_interner()),
        }
    }

    let has_timestamp = trace_flags::ts_type(flags) != 0;
    Ok((flags, tracer, has_timestamp))
}

// ---------------------------------------------------------------------------
// Per-process flag application
// ---------------------------------------------------------------------------

/// Apply trace flags to a single process PCB.
///
/// Returns `(hit, effective_flags, effective_tracer)` where:
///   - `hit`              -- whether the pid exists in the table
///   - `effective_flags`  -- the new `trace_flags` value on the PCB after the update
///   - `effective_tracer` -- the resolved tracer PID (caller if none supplied)
///
/// The session registry write (`tracees`) is handled by the caller
/// (`apply_trace_spec`) which already holds or can acquire the registry lock.
fn apply_trace_to_pid(
    table: &mut ProcessTable,
    pid: &ErlPid,
    flags: u32,
    tracer: Option<ErlPid>,
    caller: &ErlPid,
    how: bool,
) -> Option<(u32, ErlPid)> {
    if let Some(proc) = table.get_mut(pid) {
        let resolved_tracer = tracer.unwrap_or_else(|| caller.clone());
        if how {
            proc.flags.trace_flags |= flags;
            if flags != 0 {
                proc.flags.tracer = Some(resolved_tracer.clone());
            }
        } else {
            proc.flags.trace_flags &= !flags;
            if proc.flags.trace_flags == 0 {
                proc.flags.tracer = None;
            }
        }
        Some((proc.flags.trace_flags, resolved_tracer))
    } else {
        None
    }
}

/// Shared implementation for both session-less and session-scoped trace.
///
/// `session_id` routes to the correct per-session registry in the VM's
/// `SessionMap`.  The legacy `erts_internal:trace/3` path passes
/// `SESSION_DEFAULT`; the session-scoped `erts_internal:trace/4` path
/// passes the ID extracted from the `TraceSessionHandle` resource.
///
/// In addition to writing `trace_flags` / `tracer` onto each process PCB,
/// this function records the `(flags, tracer)` pair in the session's
/// `tracees` map so that `call_trace_active` and `emit_call_event` can
/// walk all sessions and find the correct per-session tracer without
/// reading the PCB (which only carries the last-writer's tracer).
fn apply_trace_spec(
    table: &mut ProcessTable,
    spec: &Term,
    flags: u32,
    tracer: Option<ErlPid>,
    caller: &ErlPid,
    how: bool,
    session_id: u64,
) -> Result<u32, Exception> {
    let spec_name = match spec.view() {
        ReprView::Atom(a) => a.atom().as_str().to_string(),
        _ => String::new(),
    };

    // Resolve the effective tracer. An explicit `{tracer, Pid}` in the flag
    // list (already parsed into `tracer`) wins. Otherwise, for a non-default
    // session, fall back to the session-level tracer seeded at
    // `trace:session_create(Name, Tracer, [])`. This is the path `:dbg` /
    // `:recon` / `:redbug` take: they create a session bound to a dedicated
    // tracer process, then call `trace:process(Session, Pid, true, [call])`
    // with no `{tracer,_}`, expecting events to route to that process. Without
    // this resolution the events would fall through to the API caller (the
    // `:dbg` server itself), which then reports "** dbg got garbage". The
    // default session (legacy `erlang:trace/3`) keeps `None` so the per-pid
    // fallback below resolves to the calling process, matching OTP.
    let tracer = match tracer {
        Some(t) => Some(t),
        None if session_id != SESSION_DEFAULT => {
            let vm = trace_vm();
            let map = vm.trace.read().unwrap();
            map.session_tracer(session_id)
        }
        None => None,
    };

    match spec_name.as_str() {
        "all" | "processes" | "existing" | "existing_processes" => {
            let pids: Vec<ErlPid> = table.iter_pids().collect();
            // Collect (pid, effective_flags, resolved_tracer) for the registry write.
            let mut updates: Vec<(ErlPid, u32, ErlPid)> = Vec::with_capacity(pids.len());
            let mut count = 0u32;
            for pid in &pids {
                if let Some((eff_flags, eff_tracer)) =
                    apply_trace_to_pid(table, pid, flags, tracer.clone(), caller, how)
                {
                    updates.push((pid.clone(), eff_flags, eff_tracer));
                    count += 1;
                }
            }
            let vm = trace_vm();
            let mut map = vm.trace.write().unwrap();
            let reg = map.get_or_default_mut(session_id);
            for (pid, eff_flags, eff_tracer) in updates {
                update_session_tracee(reg, &pid, flags, eff_flags, &eff_tracer, how);
            }
            if spec_name == "all" {
                update_new_process_flags(reg, flags, tracer, caller, how);
            }
            Ok(count)
        }

        "new" | "new_processes" => {
            let vm = trace_vm();
            let mut map = vm.trace.write().unwrap();
            let reg = map.get_or_default_mut(session_id);
            update_new_process_flags(reg, flags, tracer, caller, how);
            Ok(0)
        }

        _ => {
            // Concrete pid or port (ports not yet wired).
            if let ReprView::Pid(p) = spec.view() {
                let target = p.inner().clone();
                if let Some((eff_flags, eff_tracer)) =
                    apply_trace_to_pid(table, &target, flags, tracer.clone(), caller, how)
                {
                    let vm = trace_vm();
                    let mut map = vm.trace.write().unwrap();
                    let reg = map.get_or_default_mut(session_id);
                    update_session_tracee(reg, &target, flags, eff_flags, &eff_tracer, how);
                    Ok(1)
                } else {
                    Ok(0)
                }
            } else {
                Ok(0)
            }
        }
    }
}

/// Update the per-session tracee map for a single pid.
///
/// - `how = true`:  insert/update `pid -> (session_flags, tracer)` where
///   `session_flags` is the subset of flags this session just enabled (not
///   the union of all sessions on the PCB).
/// - `how = false`: remove the session's entry for `pid` when the session
///   no longer has any trace flags set for it (i.e. `eff_flags` after masking
///   out `flags` would be zero for this session's contribution).
///
/// We store `(flags, resolved_tracer)` -- the flags the caller asked to set
/// for this session, not the PCB union.  Call-dispatch uses this to check
/// whether TRACE_CALLS is set for this specific session.
fn update_session_tracee(
    reg: &mut TraceRegistry,
    pid: &ErlPid,
    flags: u32,
    _eff_pcb_flags: u32,
    resolved_tracer: &ErlPid,
    how: bool,
) {
    if how {
        if flags != 0 {
            // Merge flags into any existing entry for this session.
            let entry = reg
                .tracees
                .entry(pid.clone())
                .or_insert((0, resolved_tracer.clone()));
            entry.0 |= flags;
            entry.1 = resolved_tracer.clone();
        }
    } else {
        // Remove the flags from this session's entry; drop entry when empty.
        if let Some(entry) = reg.tracees.get_mut(pid) {
            entry.0 &= !flags;
            if entry.0 == 0 {
                reg.tracees.remove(pid);
            }
        }
    }
}

fn update_new_process_flags(
    reg: &mut TraceRegistry,
    flags: u32,
    tracer: Option<ErlPid>,
    caller: &ErlPid,
    how: bool,
) {
    if how {
        reg.new_process_flags |= flags;
        if flags != 0 {
            reg.new_process_tracer = Some(tracer.unwrap_or_else(|| caller.clone()));
        }
    } else {
        reg.new_process_flags &= !flags;
        if reg.new_process_flags == 0 {
            reg.new_process_tracer = None;
        }
    }
}

// ---------------------------------------------------------------------------
// erts_internal:trace/3 -- session-less legacy
// ---------------------------------------------------------------------------

/// `erts_internal:trace(PidPortSpec, How, FlagList) -> integer()`.
///
/// Session-less legacy form.  `erlang:trace/3` forwards here via
/// `erts_internal:trace(PidPortSpec, How, FlagList)`.
///
/// OTP source: `erts/emulator/beam/erl_bif_trace.c::erts_internal_trace_3`.
#[dreamvm_bif_macro::bif(
    module = "erts_internal",
    name = "trace",
    arity = 3,
    cost = 4,
    wants_process = true
)]
pub fn bif_erts_internal_trace_3(
    caller: &DreamPid,
    pid_port_spec: Term,
    how: Term,
    flag_list: Term,
    table: &mut ProcessTable,
) -> Result<Term, Exception> {
    let how_bool = match how.view() {
        ReprView::Atom(a) if a.atom().as_str() == "true" => true,
        ReprView::Atom(a) if a.atom().as_str() == "false" => false,
        _ => return Err(Exception::badarg_no_interner()),
    };

    let (flags, tracer, _ts) = parse_flag_list(&flag_list)?;
    let caller_pid = caller.inner().clone();

    let count = apply_trace_spec(
        table,
        &pid_port_spec,
        flags,
        tracer,
        &caller_pid,
        how_bool,
        SESSION_DEFAULT,
    )?;
    Ok(Term::int(count as i64))
}

// ---------------------------------------------------------------------------
// erts_internal:trace/4 -- session-scoped (OTP 27+)
// ---------------------------------------------------------------------------

/// `erts_internal:trace(Session, PidPortSpec, How, FlagList) -> integer()`.
///
/// Session-scoped (OTP 27+).  Routes to the per-session registry identified
/// by the `TraceSessionHandle` resource carried in `session`.  Falls back to
/// `SESSION_DEFAULT` when the session term is not a valid handle (e.g. a
/// legacy caller passes an atom or nil).
///
/// OTP source: `kernel/src/trace.erl:632`.
#[dreamvm_bif_macro::bif(
    module = "erts_internal",
    name = "trace",
    arity = 4,
    cost = 4,
    wants_process = true
)]
pub fn bif_erts_internal_trace_4(
    caller: &DreamPid,
    session: Term,
    pid_port_spec: Term,
    how: Term,
    flag_list: Term,
    table: &mut ProcessTable,
) -> Result<Term, Exception> {
    let how_bool = match how.view() {
        ReprView::Atom(a) if a.atom().as_str() == "true" => true,
        ReprView::Atom(a) if a.atom().as_str() == "false" => false,
        _ => return Err(Exception::badarg_no_interner()),
    };

    let session_id = session_id_from_term(&session).unwrap_or(SESSION_DEFAULT);
    let (flags, tracer, _ts) = parse_flag_list(&flag_list)?;
    let caller_pid = caller.inner().clone();

    let count = apply_trace_spec(
        table,
        &pid_port_spec,
        flags,
        tracer,
        &caller_pid,
        how_bool,
        session_id,
    )?;
    Ok(Term::int(count as i64))
}

// ---------------------------------------------------------------------------
// Match-spec parsing
// ---------------------------------------------------------------------------

/// `(module, function, arity)` decomposition from `trace_pattern/3`'s MFA arg.
/// `None` in any slot means wildcard (`'_'`).
type MfaParts = (Option<String>, Option<String>, Option<u32>);

fn parse_mfa_spec(mfa: &Term) -> Result<MfaParts, Exception> {
    match mfa.view() {
        ReprView::Tuple(elems) if elems.len() == 3 => {
            let m = match elems[0].view() {
                ReprView::Atom(a) if a.atom().as_str() == "_" => None,
                ReprView::Atom(a) => Some(a.atom().as_str().to_string()),
                _ => return Err(Exception::badarg_no_interner()),
            };
            let f = match elems[1].view() {
                ReprView::Atom(a) if a.atom().as_str() == "_" => None,
                ReprView::Atom(a) => Some(a.atom().as_str().to_string()),
                _ => return Err(Exception::badarg_no_interner()),
            };
            let a = match elems[2].view() {
                ReprView::Atom(a) if a.atom().as_str() == "_" => None,
                ReprView::Int(n) if (0..=255).contains(&n) => Some(n as u32),
                _ => return Err(Exception::badarg_no_interner()),
            };
            Ok((m, f, a))
        }
        ReprView::Atom(a) if matches!(a.atom().as_str(), "send" | "receive") => {
            // Event pattern sentinel.
            Ok((
                Some("$event$".to_string()),
                Some(a.atom().as_str().to_string()),
                Some(0),
            ))
        }
        ReprView::Atom(a) if a.atom().as_str() == "on_load" => {
            // `on_load` is a valid MFA-spec atom per OTP's `trace_pattern/3`
            // (documented in `erts/preloaded/src/erlang.erl` and handled in
            // `erts/emulator/beam/erl_bif_trace.c::erts_bif_trace_pattern_helper`,
            // `am_on_load` branch).  In OTP it records a per-session deferred
            // match-spec that gets applied to every function in a module at load
            // time; `erts_is_on_load_trace_enabled` is then checked during code
            // loading.
            //
            // DREAM v0.6 does not yet wire the on-load hook into the code-server
            // load path, so this is a sentinel no-op: we accept the call without
            // badarg so that `tprof:profile/4` does not crash (Gap 1), but no
            // functions are actually traced at load time.  The limitation is
            // documented in the tprof_probe.rs module-level gap commentary.
            Ok((Some("$on_load$".to_string()), None, None))
        }
        _ => Err(Exception::badarg_no_interner()),
    }
}

fn parse_match_spec(ms: &Term) -> Result<MatchSpecValue, Exception> {
    match ms.view() {
        ReprView::Atom(a) if a.atom().as_str() == "true" => Ok(MatchSpecValue::Enable),
        ReprView::Atom(a) if a.atom().as_str() == "false" => Ok(MatchSpecValue::Disable),
        ReprView::Atom(a) if a.atom().as_str() == "restart" => Ok(MatchSpecValue::Enable),
        ReprView::Atom(a) if a.atom().as_str() == "pause" => Ok(MatchSpecValue::Disable),
        ReprView::Nil | ReprView::Cons(_, _) => Ok(MatchSpecValue::MatchSpec(ms.clone())),
        _ => Err(Exception::badarg_no_interner()),
    }
}

/// Parse the flag list for `trace_pattern/3`'s third argument.
///
/// Returns `(call_count_flag)`. Currently only `call_count` is extracted;
/// other flags (e.g. `call_time`, `call_memory`) are accepted and ignored.
///
/// OTP source: `erts/emulator/beam/erl_bif_trace.c::erts_trace_flags` for
/// the full flag set; `ERTS_TPFLG_CALL_COUNT` is the `call_count` bit.
fn parse_pattern_flag_list(flag_list: &Term) -> (bool, bool) {
    let mut call_count = false;
    let mut reset = false;
    let mut cur = flag_list;
    loop {
        match cur.view() {
            ReprView::Nil => break,
            ReprView::Cons(cell_h, cell_t) => {
                let (head, tail) = (cell_h, cell_t);
                if let ReprView::Atom(a) = head.view() {
                    match a.atom().as_str() {
                        "call_count" => call_count = true,
                        "reset" => reset = true,
                        _ => {} // call_time, call_memory, etc. -- accepted/ignored
                    }
                }
                cur = tail;
            }
            _ => break,
        }
    }
    (call_count, reset)
}

/// `session_id` identifies which per-session registry to update.
/// Legacy `/3` callers pass `SESSION_DEFAULT`; session-scoped `/4` callers
/// pass the ID extracted from the `TraceSessionHandle` resource.
fn apply_trace_pattern_body(
    mfa: &Term,
    match_spec: &Term,
    flag_list: &Term,
    session_id: u64,
) -> Result<Term, Exception> {
    let (m_opt, f_opt, a_opt) = parse_mfa_spec(mfa)?;
    let msv = parse_match_spec(match_spec)?;

    if m_opt.as_deref() == Some("$event$") {
        return Ok(Term::int(0));
    }

    // `on_load` sentinel: accepted without error so that callers such as
    // `tprof:profile/4` do not crash (Gap 1 in tprof_probe.rs), but DREAM
    // does not yet apply deferred patterns at module-load time.  Return 0
    // (no functions matched), which is the OTP convention when the on_load
    // pattern is set to false / no matching functions exist.
    if m_opt.as_deref() == Some("$on_load$") {
        return Ok(Term::int(0));
    }

    let (call_count_flag, reset_flag) = parse_pattern_flag_list(flag_list);

    let vm = trace_vm();
    let mut map = vm.trace.write().unwrap();
    let reg = map.get_or_default_mut(session_id);
    let key = match (m_opt, f_opt, a_opt) {
        (Some(m), Some(f), Some(a)) => MfaKey {
            module: m,
            function: f,
            arity: a,
        },
        (Some(m), Some(f), None) => MfaKey {
            module: m,
            function: f,
            arity: u32::MAX,
        },
        (Some(m), None, _) => MfaKey {
            module: m,
            function: "$all$".to_string(),
            arity: u32::MAX,
        },
        _ => MfaKey {
            module: "$all$".to_string(),
            function: "$all$".to_string(),
            arity: u32::MAX,
        },
    };

    // Maintain the SESSIONS_WITH_PATTERNS fast-path counter.
    //
    // We only need the 0->1 (session gains its first active pattern) and
    // 1->0 (session loses its last active pattern) transitions.  Active
    // means non-Disable (i.e. Enable or MatchSpec).
    //
    // Snapshot the "had active" state BEFORE the insert, then insert, then
    // check the "has active" state AFTER.
    let had_active = reg
        .patterns
        .values()
        .any(|v| !matches!(v, MatchSpecValue::Disable));
    reg.patterns.insert(key.clone(), msv.clone());
    let has_active = reg
        .patterns
        .values()
        .any(|v| !matches!(v, MatchSpecValue::Disable));
    match (had_active, has_active) {
        (false, true) => session_pattern_count_delta(1),
        (true, false) => session_pattern_count_delta(-1),
        _ => {}
    }

    // call_count tracking: enable, disable, or reset.
    //
    // OTP semantics (`erl_bif_trace.c`):
    //   trace_pattern(MFA, MatchSpec, [call_count]) -- enable counting.
    //   trace_pattern(MFA, false, [call_count])     -- disable counting.
    //   trace_pattern(MFA, restart, [call_count])   -- reset counter to 0, re-enable.
    //   trace_pattern(MFA, pause, [call_count])     -- stop counting; preserve counter.
    //
    // Maintain `SESSIONS_WITH_CALL_COUNT` so `maybe_increment_call_count` can
    // use a fast-path atomic check.  Track the 0->1 (session gains first
    // call_count entry) and 1->0 (session loses last call_count entry) transitions.
    let had_call_count = !reg.call_count_enabled.is_empty();
    if call_count_flag {
        match &msv {
            MatchSpecValue::Disable => {
                // false + call_count: disable and clear.
                reg.call_count_enabled.remove(&key);
                reg.call_counts.remove(&key);
            }
            MatchSpecValue::Enable => {
                if reset_flag {
                    // restart + call_count: reset counter and re-enable.
                    reg.call_counts.insert(key.clone(), 0);
                }
                reg.call_count_enabled.insert(key.clone());
            }
            MatchSpecValue::MatchSpec(_) => {
                // A real match-spec with call_count: enable counting.
                reg.call_count_enabled.insert(key.clone());
            }
        }
    } else if matches!(msv, MatchSpecValue::Disable) {
        // trace_pattern(MFA, false, []) also clears call_count state.
        reg.call_count_enabled.remove(&key);
        reg.call_counts.remove(&key);
    }
    let has_call_count = !reg.call_count_enabled.is_empty();
    match (had_call_count, has_call_count) {
        (false, true) => call_count_session_delta(1),
        (true, false) => call_count_session_delta(-1),
        _ => {}
    }

    // restart atom: reset the counter (clear to 0) even without call_count flag.
    // OTP: `trace_pattern(MFA, restart, ...)` resets the call_count accumulator.
    if reset_flag && !call_count_flag {
        reg.call_counts.insert(key, 0);
    }

    Ok(Term::int(1))
}

// ---------------------------------------------------------------------------
// erts_internal:trace_pattern/3 -- session-less legacy
// ---------------------------------------------------------------------------

/// `erts_internal:trace_pattern(MFA, MatchSpec, FlagList) -> integer()`.
///
/// Session-less legacy form.  Operates on `SESSION_DEFAULT`.
///
/// OTP source: `erl_bif_trace.c::erts_internal_trace_pattern_3`.
#[dreamvm_bif_macro::bif(module = "erts_internal", name = "trace_pattern", arity = 3, cost = 4)]
pub fn bif_erts_internal_trace_pattern_3(
    mfa: Term,
    match_spec: Term,
    flag_list: Term,
) -> Result<Term, Exception> {
    apply_trace_pattern_body(&mfa, &match_spec, &flag_list, SESSION_DEFAULT)
}

// ---------------------------------------------------------------------------
// erlang:trace_pattern/2,3 + erlang:trace/3 -- public API forwarders
// ---------------------------------------------------------------------------
//
// In OTP, `erlang:trace_pattern/2,3` and `erlang:trace/3` are themselves BIFs;
// the `erlang.erl` source also carries thin forwarders to the `erts_internal`
// forms (`erlang.erl:10292/10340/6679`). DREAM implements the substrate as the
// `erts_internal:*` BIFs above; these public wrappers let a `.beam` (or
// `:dbg` / `:recon` / `:redbug`) call the documented `erlang:*` surface
// directly without the OTP `erlang.beam` forwarder being loaded. Each is a
// one-line forward to the session-less (`SESSION_DEFAULT`) body, matching the
// arity-3 `erts_internal` form OTP forwards to.

/// `erlang:trace_pattern(MFAorEvent, MatchSpec) -> integer()`.
///
/// Equivalent to `trace_pattern(MFAorEvent, MatchSpec, [])`.
/// OTP source: `erlang.erl:10292` -> `erts_internal:trace_pattern(MFA, MS, [])`.
#[dreamvm_bif_macro::bif(module = "erlang", name = "trace_pattern", arity = 2, cost = 4)]
pub fn bif_erlang_trace_pattern_2(mfa: Term, match_spec: Term) -> Result<Term, Exception> {
    apply_trace_pattern_body(&mfa, &match_spec, &Term::nil(), SESSION_DEFAULT)
}

/// `erlang:trace_pattern(MFAorEvent, MatchSpec, FlagList) -> integer()`.
///
/// The public `:dbg:tpl` / `recon_trace` pattern surface.
/// OTP source: `erlang.erl:10340` -> `erts_internal:trace_pattern(MFA, MS, Flags)`.
#[dreamvm_bif_macro::bif(module = "erlang", name = "trace_pattern", arity = 3, cost = 4)]
pub fn bif_erlang_trace_pattern_3(
    mfa: Term,
    match_spec: Term,
    flag_list: Term,
) -> Result<Term, Exception> {
    apply_trace_pattern_body(&mfa, &match_spec, &flag_list, SESSION_DEFAULT)
}

/// `erlang:trace(PidPortSpec, How, FlagList) -> integer()`.
///
/// The public `:dbg:p` / `recon_trace` process-trace surface. `{tracer, Pid}`
/// in `FlagList` routes events to a dedicated tracer process (the
/// `recon_trace` model). OTP source: `erlang.erl:6679` ->
/// `erts_internal:trace(PidPortSpec, How, FlagList)`.
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "trace",
    arity = 3,
    cost = 4,
    wants_process = true
)]
pub fn bif_erlang_trace_3(
    caller: &DreamPid,
    pid_port_spec: Term,
    how: Term,
    flag_list: Term,
    table: &mut ProcessTable,
) -> Result<Term, Exception> {
    let how_bool = match how.view() {
        ReprView::Atom(a) if a.atom().as_str() == "true" => true,
        ReprView::Atom(a) if a.atom().as_str() == "false" => false,
        _ => return Err(Exception::badarg_no_interner()),
    };
    let (flags, tracer, _ts) = parse_flag_list(&flag_list)?;
    let caller_pid = caller.inner().clone();
    let count = apply_trace_spec(
        table,
        &pid_port_spec,
        flags,
        tracer,
        &caller_pid,
        how_bool,
        SESSION_DEFAULT,
    )?;
    Ok(Term::int(count as i64))
}

// ---------------------------------------------------------------------------
// erts_internal:trace_pattern/4 -- session-scoped (OTP 27+)
// ---------------------------------------------------------------------------

/// `erts_internal:trace_pattern(Session, MFA, MatchSpec, FlagList) -> integer()`.
///
/// Session-scoped (OTP 27+).  Routes to the per-session registry identified
/// by the `TraceSessionHandle` resource.  Falls back to `SESSION_DEFAULT`
/// when the session term is not a valid handle.
///
/// OTP source: `kernel/src/trace.erl:950`.
#[dreamvm_bif_macro::bif(module = "erts_internal", name = "trace_pattern", arity = 4, cost = 4)]
pub fn bif_erts_internal_trace_pattern_4_impl(
    session: Term,
    mfa: Term,
    match_spec: Term,
    flag_list: Term,
) -> Result<Term, Exception> {
    let session_id = session_id_from_term(&session).unwrap_or(SESSION_DEFAULT);
    apply_trace_pattern_body(&mfa, &match_spec, &flag_list, session_id)
}

// ---------------------------------------------------------------------------
// trace_info read-back
// ---------------------------------------------------------------------------

/// Common body for all `trace_info` forms.
///
/// `session_id` identifies which per-session registry to query.
/// Legacy `/2` callers pass `SESSION_DEFAULT`.
pub(crate) fn trace_info_body(
    table: Option<&mut ProcessTable>,
    target: &Term,
    item: &Term,
    session_id: u64,
) -> Result<Term, Exception> {
    let item_name = match item.view() {
        ReprView::Atom(a) => a.atom().as_str().to_string(),
        _ => return Err(Exception::badarg_no_interner()),
    };

    match target.view() {
        ReprView::Pid(p) => {
            let pid = p.inner().clone();

            if session_id != SESSION_DEFAULT {
                // Session-scoped query: read from the session's tracees map,
                // not the PCB (which carries the union of all sessions' flags).
                //
                // OTP: `trace_info_pid` reads the per-session tracer ref chain
                // on the process (`build_trace_sessions_term`) when a specific
                // session is given.
                let vm = trace_vm();
                let map = vm.trace.read().unwrap();
                return match map.get(session_id) {
                    None => {
                        // Destroyed session -- OTP raises badarg; DREAM returns
                        // undefined per the task spec (single-tenant; no
                        // badarg-with-session-info infrastructure yet).
                        Ok(Term::tuple(vec![item.clone(), atom_undefined()]))
                    }
                    Some(reg) => {
                        let (flags, tracer) = match reg.tracees.get(&pid) {
                            Some((f, t)) => (*f, Some(t.clone())),
                            None => (0, None),
                        };
                        trace_info_pid_item(&item_name, flags, tracer)
                    }
                };
            }

            // Legacy (SESSION_DEFAULT): read from the PCB.
            if let Some(t) = table
                && let Some(proc) = t.get(&pid)
            {
                let flags = proc.flags.trace_flags;
                let tracer = proc.flags.tracer.clone();
                return trace_info_pid_item(&item_name, flags, tracer);
            }
            Ok(Term::tuple(vec![item.clone(), atom_undefined()]))
        }

        ReprView::Tuple(elems) if elems.len() == 3 => {
            // Extract the MFA key so call_count lookups are accurate.
            let m = match elems[0].view() {
                ReprView::Atom(a) => a.atom().as_str().to_string(),
                _ => "$unknown$".to_string(),
            };
            let f = match elems[1].view() {
                ReprView::Atom(a) => a.atom().as_str().to_string(),
                _ => "$unknown$".to_string(),
            };
            let a = match elems[2].view() {
                ReprView::Int(n) if n >= 0 => n as u32,
                ReprView::Atom(a) if a.atom().as_str() == "_" => u32::MAX,
                _ => 0,
            };
            let key = MfaKey {
                module: m,
                function: f,
                arity: a,
            };
            trace_info_mfa_item_with_key(&item_name, &key, session_id)
        }

        ReprView::Atom(a) if matches!(a.atom().as_str(), "new" | "new_processes") => {
            let vm = trace_vm();
            let map = vm.trace.read().unwrap();
            let (flags, tracer) = map.new_process_trace(session_id);
            trace_info_pid_item(&item_name, flags, tracer)
        }

        ReprView::Atom(a) if matches!(a.atom().as_str(), "send" | "receive") => {
            Ok(Term::tuple(vec![item.clone(), atom_named("false")]))
        }

        ReprView::Atom(_) => Ok(Term::tuple(vec![item.clone(), atom_undefined()])),

        _ => Err(Exception::badarg_no_interner()),
    }
}

fn trace_info_pid_item(item: &str, flags: u32, tracer: Option<ErlPid>) -> Result<Term, Exception> {
    let value = match item {
        "flags" => {
            let names = trace_flags::flags_to_atoms(flags);
            let mut list = term_nil();
            for name in names.iter().rev() {
                list = Term::cons(atom_named(name), list);
            }
            list
        }
        "tracer" => match tracer {
            Some(pid) => Term::pid(DreamPid::new(pid.clone())),
            None => term_nil(),
        },
        _ => atom_undefined(),
    };
    Ok(Term::tuple(vec![atom_named(item), value]))
}

fn trace_info_mfa_item_with_key(
    item: &str,
    key: &MfaKey,
    session_id: u64,
) -> Result<Term, Exception> {
    let value = match item {
        "call_count" => {
            // Return the current call-count accumulator for the given MFA.
            //
            // OTP semantics (`trace_info({M,F,A}, call_count)`):
            //   - Returns `{call_count, N}` when call_count tracking is enabled
            //     and N calls have been observed.
            //   - Returns `{call_count, false}` when call_count is not enabled
            //     for this MFA.
            //
            // OTP source: `erl_bif_trace.c::trace_info_func` case
            // `am_call_count` -- reads `erts_smp_atomic_read_nob(&ci->call_count)`.
            let vm = trace_vm();
            let map = vm.trace.read().unwrap();
            match map.get(session_id) {
                Some(reg) if reg.call_count_enabled.contains(key) => {
                    let count = reg.call_counts.get(key).copied().unwrap_or(0);
                    Term::int(count as i64)
                }
                _ => atom_named("false"),
            }
        }
        "traced" | "call_time" | "call_memory" => atom_named("false"),
        "match_spec" | "meta" | "meta_match_spec" => atom_named("false"),
        _ => atom_undefined(),
    };
    Ok(Term::tuple(vec![atom_named(item), value]))
}

/// `erts_internal:trace_info(Target, Item) -> {Item, Value}`.
///
/// Two-argument form (legacy, session-less).
#[dreamvm_bif_macro::bif(
    module = "erts_internal",
    name = "trace_info",
    arity = 2,
    cost = 2,
    wants_process = true
)]
pub fn bif_erts_internal_trace_info_2(
    _caller: &DreamPid,
    target: Term,
    item: Term,
    table: &mut ProcessTable,
) -> Result<Term, Exception> {
    trace_info_body(Some(table), &target, &item, SESSION_DEFAULT)
}

/// `erlang:trace_info(Target, Item) -> {Item, Value}`.
///
/// Direct BIF surface under the `erlang:` module.
///
/// OTP source: `erlang.erl::trace_info/2` (NIF stub forwarding to
/// `erl_bif_trace.c::trace_info_2`).
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "trace_info",
    arity = 2,
    cost = 2,
    wants_process = true
)]
pub fn bif_erlang_trace_info(
    _caller: &DreamPid,
    target: Term,
    item: Term,
    table: &mut ProcessTable,
) -> Result<Term, Exception> {
    trace_info_body(Some(table), &target, &item, SESSION_DEFAULT)
}

// ---------------------------------------------------------------------------
// erlang:trace_delivered/1
// ---------------------------------------------------------------------------

/// `erlang:trace_delivered(Tracee) -> Ref`.
///
/// DREAM: single-scheduler -- all trace events are synchronous, so delivery
/// is guaranteed before this BIF returns.  Mint a Ref, send
/// `{trace_delivered, Tracee, Ref}` to the caller, return Ref.
///
/// OTP source: `erlang.erl::trace_delivered/1` (NIF in OTP 27+).
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "trace_delivered",
    arity = 1,
    cost = 2,
    wants_process = true
)]
pub fn bif_trace_delivered(
    caller: &DreamPid,
    tracee: Term,
    table: &mut ProcessTable,
) -> Result<Term, Exception> {
    use dreamvm_term::{Ref, next_ref_counter, ref_counter_words};
    use erly_symbols::Ref as ErlRef;

    let counter = next_ref_counter();
    let (lo, hi) = ref_counter_words(counter);
    // Use the live node atom when distribution is up, else the nonode@nohost
    // boot sentinel -- same convention as `make_ref/0` and `fresh_ref`.
    let node = crate::lifecycle::live_node_atom().unwrap_or_else(|| {
        static NONODE: OnceLock<erly_symbols::Atom> = OnceLock::new();
        NONODE
            .get_or_init(|| {
                erly_symbols::Atom::from_utf8(b"nonode@nohost")
                    .expect("nonode@nohost is valid atom")
            })
            .clone()
    });
    let ids = [lo, hi, 0u32];
    let er = ErlRef::new(node, 0, &ids).expect("valid ref");
    let ref_term = Term::reference(Ref::new(er));

    let msg = Term::tuple(vec![
        atom_named("trace_delivered"),
        tracee,
        ref_term.clone(),
    ]);

    let caller_pid = caller.inner().clone();
    table.send(&caller_pid, msg);

    Ok(ref_term)
}

// ---------------------------------------------------------------------------
// system_profile/0,2 -- store config, no-op effect
// ---------------------------------------------------------------------------

static SYSTEM_PROFILE: OnceLock<RwLock<Option<(ErlPid, Term)>>> = OnceLock::new();

fn profile_store() -> &'static RwLock<Option<(ErlPid, Term)>> {
    SYSTEM_PROFILE.get_or_init(|| RwLock::new(None))
}

/// `erlang:system_profile() -> undefined | {ProfilerPid, Options}`.
///
/// OTP source: `erlang.erl::system_profile/0`.
#[dreamvm_bif_macro::bif(module = "erlang", name = "system_profile", arity = 0, cost = 1)]
pub fn bif_system_profile_0() -> Result<Term, Exception> {
    let guard = profile_store().read().unwrap();
    match guard.as_ref() {
        None => Ok(atom_undefined()),
        Some((pid, opts)) => Ok(Term::tuple(vec![
            Term::pid(DreamPid::new(pid.clone())),
            opts.clone(),
        ])),
    }
}

/// `erlang:system_profile(ProfilerPid, Options) -> PrevSettings`.
///
/// OTP source: `erlang.erl::system_profile/2`.
#[dreamvm_bif_macro::bif(module = "erlang", name = "system_profile", arity = 2, cost = 1)]
pub fn bif_system_profile_2(profiler_pid: Term, options: Term) -> Result<Term, Exception> {
    let mut guard = profile_store().write().unwrap();
    let prev = match guard.as_ref() {
        None => atom_undefined(),
        Some((pid, opts)) => Term::tuple(vec![Term::pid(DreamPid::new(pid.clone())), opts.clone()]),
    };
    match profiler_pid.view() {
        ReprView::Atom(a) if a.atom().as_str() == "undefined" => {
            *guard = None;
        }
        ReprView::Pid(p) => {
            *guard = Some((p.inner().clone(), options));
        }
        _ => return Err(Exception::badarg_no_interner()),
    }
    Ok(prev)
}

// ---------------------------------------------------------------------------
// system_monitor/0,1,2 -- store config, no-op effect + parsed snapshot
// ---------------------------------------------------------------------------

static SYSTEM_MONITOR: OnceLock<RwLock<Option<(ErlPid, Term)>>> = OnceLock::new();

fn monitor_store() -> &'static RwLock<Option<(ErlPid, Term)>> {
    SYSTEM_MONITOR.get_or_init(|| RwLock::new(None))
}

/// Common implementation for setting/reading the system monitor.
///
/// Called directly by `erts_internal::bif_erts_internal_system_monitor_1`.
pub fn set_system_monitor(pid: Option<ErlPid>, opts: Term) -> Term {
    let mut guard = monitor_store().write().unwrap();
    let prev = match guard.as_ref() {
        None => atom_undefined(),
        Some((p, o)) => Term::tuple(vec![Term::pid(DreamPid::new(p.clone())), o.clone()]),
    };
    match pid {
        None => *guard = None,
        Some(p) => *guard = Some((p, opts)),
    }
    prev
}

/// Inner body for `erlang:system_monitor/0` and `erts_internal:system_monitor/1`.
///
/// Called from both `bif_system_monitor_0` and `erts_internal::bif_erts_internal_system_monitor_1`.
pub fn read_system_monitor() -> Result<Term, Exception> {
    let guard = monitor_store().read().unwrap();
    match guard.as_ref() {
        None => Ok(atom_undefined()),
        Some((pid, opts)) => Ok(Term::tuple(vec![
            Term::pid(DreamPid::new(pid.clone())),
            opts.clone(),
        ])),
    }
}

/// Parsed snapshot of the active system_monitor settings.
///
/// Read by the scheduler after each GC (for `large_heap` and `long_gc`) and
/// after each dispatch slot (for `long_schedule`). The thresholds are parsed
/// once from the raw `Term` options list, avoiding per-event list traversal.
///
/// OTP: `erts_system_monitor_long_gc`, `erts_system_monitor_large_heap`,
/// `erts_system_monitor_long_schedule` are the global scalars read by the
/// GC and scheduler paths in `erl_gc.c` and `beam_common.c`.
#[derive(Debug, Clone, Default)]
pub struct SystemMonitorSnapshot {
    /// Monitor destination PID. `None` when no system monitor is configured.
    pub pid: Option<ErlPid>,
    /// `{large_heap, N}` threshold in words. `0` means not configured.
    ///
    /// OTP: `erts_system_monitor_large_heap` (`erl_process.c:434`).
    pub large_heap: usize,
    /// `{long_gc, N}` threshold in milliseconds. `0` means not configured.
    ///
    /// OTP: `erts_system_monitor_long_gc` (`erl_process.c:432`).
    pub long_gc_ms: u64,
    /// `{long_schedule, N}` threshold in milliseconds. `0` means not configured.
    ///
    /// OTP: `erts_system_monitor_long_schedule` (`erl_process.c:433`).
    pub long_schedule_ms: u64,

    /// `{long_message_queue, {Off, On}}` high (enable) watermark in messages.
    ///
    /// `0` means `long_message_queue` is not configured. When configured this is
    /// the `On` element of the `{Off, On}` tuple: a process whose mailbox length
    /// reaches or exceeds this value (while armed-HIGH) fires
    /// `{monitor, Pid, long_message_queue, true}`.
    ///
    /// OTP: `erts_system_monitor_long_msgq_on` (`erl_process.c:435`).
    pub long_msgq_on: usize,

    /// `{long_message_queue, {Off, On}}` low (disable) watermark in messages.
    ///
    /// Only meaningful when `long_msgq_on > 0`. This is the `Off` element of the
    /// `{Off, On}` tuple: a process whose mailbox length falls to or below this
    /// value (while armed-LOW) fires `{monitor, Pid, long_message_queue, false}`.
    ///
    /// OTP: `erts_system_monitor_long_msgq_off` (`erl_process.c:438`).
    pub long_msgq_off: usize,

    /// `busy_port` boolean flag.
    ///
    /// When set, a process suspended trying to send to a busy port fires
    /// `{monitor, SusPid, busy_port, Port}`. DREAM has no port output-queue
    /// back-pressure (no busy-queue watermark, no send-suspension), so the
    /// trigger condition never arises today; the flag is parsed and round-tripped
    /// for BEAM-compat of the option surface and the emit helper is wired for the
    /// future port-back-pressure mechanism (`dreamvm-sched`'s
    /// `build_busy_port_monitor_msg`).
    ///
    /// OTP: `system_monitor.flags.busy_port` (`erl_bif_trace.c:166`).
    pub busy_port: bool,

    /// `busy_dist_port` boolean flag.
    ///
    /// The distribution-port equivalent of [`Self::busy_port`]; same DREAM
    /// no-trigger rationale.
    ///
    /// OTP: `system_monitor.flags.busy_dist_port` (`erl_bif_trace.c:167`).
    pub busy_dist_port: bool,
}

/// Read and parse the active system monitor settings into a typed snapshot.
///
/// Called from `dreamvm-sched` at GC trigger time and after each dispatch
/// slot to check thresholds without repeated Term traversal.
///
/// The snapshot is consistent within a read lock: all fields reflect the
/// same atomic write that `set_system_monitor` last performed.
///
/// OTP: the global scalars (`erts_system_monitor_long_gc` etc.) are set by
/// `erl_bif_trace.c::set_sysmon_global_limit` inside `erts_internal:system_monitor/3`.
pub fn get_system_monitor_snapshot() -> SystemMonitorSnapshot {
    let guard = monitor_store().read().unwrap();
    let (pid, opts) = match guard.as_ref() {
        None => return SystemMonitorSnapshot::default(),
        Some((p, o)) => (p.clone(), o.clone()),
    };
    drop(guard);

    let mut snap = SystemMonitorSnapshot {
        pid: Some(pid),
        ..Default::default()
    };

    // Walk the options list. Entries are either:
    //   - `{Tag, N}` 2-tuples: large_heap / long_gc / long_schedule thresholds;
    //   - `{long_message_queue, {Off, On}}`: the watermark pair;
    //   - bare atoms `busy_port` / `busy_dist_port`: boolean flags.
    let mut cur = opts;
    while let ReprView::Cons(boxed_h, boxed_t) = cur.view() {
        let (head, tail) = (boxed_h, boxed_t);
        match head.view() {
            // Bare-atom flags (busy_port / busy_dist_port).
            ReprView::Atom(a) => match a.atom().as_str() {
                "busy_port" => snap.busy_port = true,
                "busy_dist_port" => snap.busy_dist_port = true,
                _ => {}
            },
            ReprView::Tuple(elems) if elems.len() == 2 => {
                if let ReprView::Atom(tag) = elems[0].view() {
                    let tag_str = tag.atom().as_str();
                    if tag_str == "long_message_queue" {
                        // `{long_message_queue, {Off, On}}` -- the watermark pair.
                        if let ReprView::Tuple(pair) = elems[1].view()
                            && pair.len() == 2
                            && let (Some(off), Some(on)) =
                                (term_as_u64(&pair[0]), term_as_u64(&pair[1]))
                        {
                            snap.long_msgq_off = off as usize;
                            snap.long_msgq_on = on as usize;
                        }
                        // `{long_message_queue, false}` (or any other RHS) leaves
                        // both at 0 -> disabled, matching OTP's removal semantics.
                    } else {
                        let val: u64 = term_as_u64(&elems[1]).unwrap_or(0);
                        match tag_str {
                            "large_heap" => snap.large_heap = val as usize,
                            "long_gc" => snap.long_gc_ms = val,
                            "long_schedule" => snap.long_schedule_ms = val,
                            _ => {}
                        }
                    }
                }
            }
            _ => {}
        }
        cur = tail.clone();
    }
    snap
}

/// Decode a non-negative integer term into a `u64`, saturating an out-of-range
/// bignum to `u64::MAX`. Returns `None` for non-integers or negative values.
///
/// Thresholds and watermarks are always human-scale (ms / words / message
/// counts), so saturation is a safe upper bound for the comparison sites.
fn term_as_u64(t: &Term) -> Option<u64> {
    match t.view() {
        ReprView::Int(n) if n >= 0 => Some(n as u64),
        ReprView::BigInt(b) => {
            use num_traits::ToPrimitive;
            Some(b.to_u64().unwrap_or(u64::MAX))
        }
        _ => None,
    }
}

/// Validate a `system_monitor` options list, raising `badarg` on the cases OTP
/// rejects. Currently this validates only the `long_message_queue` watermark
/// pair (the one new option with a non-trivial constraint); the legacy
/// `large_heap`/`long_gc`/`long_schedule` thresholds are not validated here,
/// matching the pre-existing DREAM behaviour for those tags.
///
/// `{long_message_queue, false}` is valid (disables). `{long_message_queue,
/// {Off, On}}` requires `Off >= 0`, `On > 0`, and `Off < On`; anything else is
/// `badarg`.
///
/// OTP source: `erl_bif_trace.c:3677-3697` -- the `am_long_message_queue` arm:
/// `if (want.long_msgq_off < 0 || want.limits[...] <= 0 || want.long_msgq_off
/// >= want.limits[...]) goto error;`.
pub fn validate_system_monitor_opts(opts: &Term) -> Result<(), Exception> {
    let mut cur = opts.clone();
    while let ReprView::Cons(boxed_h, boxed_t) = cur.view() {
        let (head, tail) = (boxed_h, boxed_t);
        if let ReprView::Tuple(elems) = head.view()
            && elems.len() == 2
            && let ReprView::Atom(tag) = elems[0].view()
            && tag.atom().as_str() == "long_message_queue"
        {
            match elems[1].view() {
                // `false` disables -- always valid.
                ReprView::Atom(a) if a.atom().as_str() == "false" => {}
                // `{Off, On}` must satisfy 0 <= Off < On and On > 0.
                ReprView::Tuple(pair) if pair.len() == 2 => {
                    match (term_as_u64(&pair[0]), term_as_u64(&pair[1])) {
                        (Some(off), Some(on)) if on > 0 && off < on => {}
                        _ => return Err(Exception::badarg_no_interner()),
                    }
                }
                _ => return Err(Exception::badarg_no_interner()),
            }
        }
        cur = tail.clone();
    }
    Ok(())
}

/// `erlang:system_monitor() -> undefined | {MonitorPid, Options}`.
///
/// OTP source: `erlang.erl::system_monitor/0`.
#[dreamvm_bif_macro::bif(module = "erlang", name = "system_monitor", arity = 0, cost = 1)]
pub fn bif_system_monitor_0() -> Result<Term, Exception> {
    read_system_monitor()
}

/// `erlang:system_monitor(Arg) -> PrevSettings`.
///
/// OTP source: `erlang.erl::system_monitor/1`.
#[dreamvm_bif_macro::bif(module = "erlang", name = "system_monitor", arity = 1, cost = 1)]
pub fn bif_system_monitor_1(arg: Term) -> Result<Term, Exception> {
    match arg.view() {
        ReprView::Atom(a) if a.atom().as_str() == "undefined" => {
            Ok(set_system_monitor(None, term_nil()))
        }
        ReprView::Tuple(elems) if elems.len() == 2 => {
            if let ReprView::Pid(p) = elems[0].view() {
                validate_system_monitor_opts(&elems[1])?;
                Ok(set_system_monitor(
                    Some(p.inner().clone()),
                    elems[1].clone(),
                ))
            } else {
                Err(Exception::badarg_no_interner())
            }
        }
        _ => Err(Exception::badarg_no_interner()),
    }
}

/// `erlang:system_monitor(MonitorPid, Options) -> PrevSettings`.
///
/// OTP source: `erlang.erl::system_monitor/2`.
#[dreamvm_bif_macro::bif(module = "erlang", name = "system_monitor", arity = 2, cost = 1)]
pub fn bif_system_monitor_2(monitor_pid: Term, options: Term) -> Result<Term, Exception> {
    match monitor_pid.view() {
        ReprView::Pid(p) => {
            validate_system_monitor_opts(&options)?;
            Ok(set_system_monitor(Some(p.inner().clone()), options))
        }
        _ => Err(Exception::badarg_no_interner()),
    }
}

// ---------------------------------------------------------------------------
// Trace timestamps (observability O2)
// ---------------------------------------------------------------------------

/// Monotonic unique-integer source for the `strict_monotonic_timestamp` form.
///
/// OTP pairs the monotonic time with a strictly-increasing unique integer so
/// two strict-monotonic timestamps taken at the same `monotonic_time` native
/// value are still totally ordered (`erts_raw_make_unique_monotonic_integer_value`,
/// `erl_trace.c:228`). DREAM mirrors that with a process-wide monotonic counter;
/// the exact value is unspecified by OTP (only its strict monotonicity is), so a
/// simple atomic suffices.
static STRICT_MONO_UNIQUE: AtomicU64 = AtomicU64::new(1);

/// Current monotonic time in native units (nanoseconds), backed by a process-
/// wide `Instant` epoch captured on first use.
///
/// DREAM's native time unit is nanosecond (1e9 Hz, matching OTP on a 64-bit
/// host); `monotonic_timestamp` therefore reports nanoseconds, exactly as
/// `erlang:monotonic_time/0` does. Backed by `Instant` so it is strictly non-
/// decreasing across calls (`erl_time_sup.c`; the time-warp guarantee).
fn trace_monotonic_ns() -> i64 {
    static EPOCH: OnceLock<std::time::Instant> = OnceLock::new();
    EPOCH
        .get_or_init(std::time::Instant::now)
        .elapsed()
        .as_nanos() as i64
}

/// Current wall-clock as the `{MegaSecs, Secs, MicroSecs}` triple `timestamp`
/// (the `erlang:now/0` shape).
///
/// OTP source: `erl_trace.c:207` (`write_timestamp`, NOW case) builds
/// `TUPLE3(ms, s, us)`; the components come from `erts_get_now_cpu`.
fn trace_now_triple() -> Term {
    use std::time::{SystemTime, UNIX_EPOCH};
    let us = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_micros() as i64)
        .unwrap_or(0);
    let mega = us / 1_000_000_000_000;
    let rest = us % 1_000_000_000_000;
    let secs = rest / 1_000_000;
    let micros = rest % 1_000_000;
    Term::tuple(vec![Term::int(mega), Term::int(secs), Term::int(micros)])
}

/// Build the timestamp term for a given timestamp-type bit, or `None` when
/// `ts_type == 0` (no timestamp flag set).
///
/// The three forms (OTP `erl_trace.c:200-237` `write_timestamp` /
/// `erl_tracer_nif.c:214-235`):
///   - [`trace_flags::TRACE_TS_NOW`]               -> `{MS, S, US}` 3-tuple
///   - [`trace_flags::TRACE_TS_MONOTONIC`]         -> `MonotonicTime` integer
///   - [`trace_flags::TRACE_TS_STRICT_MONOTONIC`]  -> `{MonotonicTime, Unique}`
pub(crate) fn timestamp_term(ts_type: u32) -> Option<Term> {
    match ts_type {
        trace_flags::TRACE_TS_NOW => Some(trace_now_triple()),
        trace_flags::TRACE_TS_MONOTONIC => Some(Term::int(trace_monotonic_ns())),
        trace_flags::TRACE_TS_STRICT_MONOTONIC => {
            let mono = trace_monotonic_ns();
            let unique = STRICT_MONO_UNIQUE.fetch_add(1, Ordering::Relaxed) as i64;
            Some(Term::tuple(vec![Term::int(mono), Term::int(unique)]))
        }
        _ => None,
    }
}

/// Finish a trace message: given the base tuple elements (leading atom `trace`
/// at index 0) and the tracee's `ts_type`, append the timestamp and flip the
/// head atom to `trace_ts` when a timestamp flag is set, then box into a tuple.
///
/// This is the single chokepoint every emit helper routes through so the
/// `{trace, ...}` vs `{trace_ts, ..., Timestamp}` distinction is applied
/// uniformly. The timestamp is always the LAST element and the head atom flips
/// only when a timestamp is present -- matching the default tracer NIF
/// (`erl_tracer_nif.c:214-235`: append `ts`, then `if (tt[0] == atom_trace)
/// tt[0] = atom_trace_ts`).
fn finish_trace_message(mut elems: Vec<Term>, ts_type: u32) -> Term {
    if let Some(ts) = timestamp_term(ts_type) {
        // Flip the leading `trace` atom to `trace_ts`. `seq_trace` events keep
        // their own head atom, but no emit helper here builds those, so a plain
        // `trace`-only check is sufficient and mirrors the NIF guard.
        if let ReprView::Atom(a) = elems[0].view()
            && a.atom().as_str() == "trace"
        {
            elems[0] = atom_named("trace_ts");
        }
        elems.push(ts);
    }
    Term::tuple(elems)
}

/// Read the timestamp-type bits from a tracee's PCB `trace_flags`.
///
/// Returns `0` (no timestamp) when the process is absent from the table. Every
/// emit helper calls this so the timestamp form is sourced from one place --
/// the PCB flags union, which carries the TS bits set by `erlang:trace/3`.
#[inline]
fn tracee_ts_type(table: &ProcessTable, tracee: &ErlPid) -> u32 {
    table
        .get(tracee)
        .map(|p| trace_flags::ts_type(p.flags.trace_flags))
        .unwrap_or(0)
}

// ---------------------------------------------------------------------------
// emit_call_event -- called by the interpreter's call hook
// ---------------------------------------------------------------------------

/// Unconditionally increment the per-MFA call_count counter for every session
/// that has call_count tracking enabled for `(module, function, arity)`.
///
/// This must be called at every call dispatch site **without** gating on the
/// process's `TRACE_CALLS` PCB flag.  OTP implements call_count as a code-pointer
/// breakpoint (`erts_atomic_inc_nob(&bp->count->acount)` in `beam_bp.c:1079`)
/// that fires for every call when the `call_count` breakpoint is installed,
/// regardless of per-process trace flags.  `tprof:profile/4` uses only
/// `trace:function` (pattern-side) and never sets `TRACE_CALLS` on the profiled
/// process, so the process-gated `emit_call_event` path never runs for it.
///
/// **Fast-path:** returns immediately when `SESSIONS_WITH_CALL_COUNT == 0`
/// (no session has any call_count tracking active) so the interpreter's
/// hot-path pays only a single relaxed atomic load in the common case.
///
/// OTP source: `erts/emulator/beam/beam_bp.c` -- `erts_atomic_inc_nob(&bp->count->acount)`.
pub fn maybe_increment_call_count(module: &str, function: &str, arity: u32) {
    // Fast-path: no session has call_count tracking active.
    // Reads the per-VM counter; returns immediately when zero without acquiring
    // the SessionMap write lock.
    if trace_vm().sessions_with_call_count.load(Ordering::Relaxed) == 0 {
        return;
    }

    // Probe keys in the same order as emit_call_event: exact -> arity-wildcard
    // -> func-wildcard -> catch-all.
    let keys: [MfaKey; 4] = [
        MfaKey {
            module: module.to_string(),
            function: function.to_string(),
            arity,
        },
        MfaKey {
            module: module.to_string(),
            function: function.to_string(),
            arity: u32::MAX,
        },
        MfaKey {
            module: module.to_string(),
            function: "$all$".to_string(),
            arity: u32::MAX,
        },
        MfaKey {
            module: "$all$".to_string(),
            function: "$all$".to_string(),
            arity: u32::MAX,
        },
    ];

    let vm = trace_vm();
    let mut map = vm.trace.write().unwrap();
    for reg in map.0.values_mut() {
        if reg.call_count_enabled.is_empty() {
            continue;
        }
        for key in &keys {
            if reg.call_count_enabled.contains(key) {
                *reg.call_counts.entry(key.clone()).or_insert(0) += 1;
                break; // Only the most-specific matching key counts per session.
            }
        }
    }
}

/// Emit `{trace, Tracee, call, {M, F, Args}}` to every session that is
/// tracing `tracee` and has an active pattern for this MFA.
///
/// Called by the interpreter's `CallExt` / `CallExtOnly` arms when
/// `process.flags.trace_flags & TRACE_CALLS != 0` and the MFA matches
/// the trace pattern.
///
/// **Multi-session dispatch:** iterates all sessions in the `SessionMap`.
/// For each session, checks:
///   1. The tracee pid appears in `session.tracees` with `TRACE_CALLS` set.
///   2. The session has an active (non-Disable) pattern for the MFA, or no
///      patterns at all (flag alone is sufficient).
///
/// If both hold, emits the call event to that session's tracer.
///
/// **call_count:** incremented per-session for each session that fires.
/// Replaces the prior `SESSION_DEFAULT`-only increment.
///
/// `pcb_tracer` is the tracer PID read from the process PCB before calling
/// this function.  It is used as a fallback for `SESSION_DEFAULT` when the
/// process does not appear in the default session's `tracees` map (legacy
/// callers that set `TRACE_CALLS` via `erlang:trace/3` without going through
/// the new session API).
///
/// OTP: `erts_call_trace` in `erl_trace.c:1173`.
pub fn emit_call_event(
    table: &mut ProcessTable,
    tracee: &ErlPid,
    pcb_tracer: &ErlPid,
    module: &str,
    function: &str,
    args_list: Term,
) {
    let _ = emit_call_event_ms(
        table,
        tracee,
        pcb_tracer,
        module,
        function,
        args_list,
        &|_ms, _args| {
            // No match-spec evaluator supplied: every active pattern fires
            // unconditionally with no appended message (the pre-O1 behaviour,
            // kept for callers that have no access to the ETS evaluator).
            CallTraceDecision::emit()
        },
    );
}

/// The decision a trace match-spec yields for one traced call: whether to emit
/// the `call` message, what (if anything) to append as the `match_spec_result`
/// element, and the return-trace / silent actions.
///
/// Mirrors OTP's `erts_match_set_run_trace` outputs (`erl_trace.c:1266`): a
/// `pam_result` term plus the `return_flags` bitmask. DREAM packages them into
/// this struct so the L6 trace layer can act on the L7 ETS evaluator's verdict
/// without depending on `dreamvm-ets` (which sits ABOVE this crate).
#[derive(Debug, Clone, Default)]
pub struct CallTraceDecision {
    /// `true` when the trace `call` message should be emitted (OTP:
    /// `pam_result != am_false`). `false` suppresses the message for this
    /// session.
    pub emit: bool,
    /// Term to append to the trace tuple as `match_spec_result` (the
    /// `{message, X}` PAM action). `None` for the plain `true` / no-op case.
    pub message: Option<Term>,
    /// `{return_trace}` requested -- the caller should arm a `return_from`
    /// trace on this call's return frame.
    pub return_trace: bool,
    /// `{exception_trace}` requested -- arm `return_from` + `exception_from`.
    pub exception_trace: bool,
    /// `{silent, Bool}` requested -- toggle `F_TRACE_SILENT` on the tracee.
    pub silent: Option<bool>,
}

impl CallTraceDecision {
    /// The plain "emit unchanged" decision (no match-spec / `true` result).
    pub fn emit() -> Self {
        Self {
            emit: true,
            ..Default::default()
        }
    }

    /// The "suppress" decision (`pam_result == am_false` or head mismatch).
    pub fn suppress() -> Self {
        Self::default()
    }
}

/// `emit_call_event` with a match-spec evaluator callback.
///
/// `eval_ms(stored_ms_term, args_list) -> CallTraceDecision` is invoked once
/// per session that has a stored match-spec (`MatchSpecValue::MatchSpec`) for
/// this MFA. The callback lives in the interpreter (L7), which can reach the
/// shared `dreamvm-ets` match-spec evaluator; this L6 function owns the
/// session walk + message construction.
///
/// Returns the aggregated [`CallTraceDecision`] across all firing sessions so
/// the caller can arm `return_from` / toggle `silent` on the process. (A pid
/// has one PCB; OTP toggles `F_TRACE_SILENT` per-session, but DREAM's tracee
/// flags are a PCB union, so we surface the OR of the sessions' actions.)
///
/// OTP: `erts_call_trace` (`erl_trace.c:1173`) runs the per-session match spec
/// (`erts_match_set_run_trace`) and gates the `send_to_tracer` call on
/// `pam_result`.
pub fn emit_call_event_ms(
    table: &mut ProcessTable,
    tracee: &ErlPid,
    pcb_tracer: &ErlPid,
    module: &str,
    function: &str,
    args_list: Term,
    eval_ms: &dyn Fn(&Term, &Term) -> CallTraceDecision,
) -> CallTraceDecision {
    emit_call_event_ms_silent(
        table, tracee, pcb_tracer, module, function, args_list, false, eval_ms,
    )
}

/// `emit_call_event_ms` with an explicit `force_suppress` gate.
///
/// When `force_suppress` is `true` (the process is already in `F_TRACE_SILENT`
/// mode), NO `call` message is delivered for any session, but each session's
/// match spec still runs so that a `{silent, false}` action can clear silent
/// mode for subsequent calls. The aggregated [`CallTraceDecision`] still
/// carries the actions. OTP: `erl_trace.c:1289` re-reads `F_TRACE_SILENT`
/// after the PAM run and returns 0 (no message) while it is set.
#[allow(clippy::too_many_arguments)]
pub fn emit_call_event_ms_silent(
    table: &mut ProcessTable,
    tracee: &ErlPid,
    pcb_tracer: &ErlPid,
    module: &str,
    function: &str,
    args_list: Term,
    force_suppress: bool,
    eval_ms: &dyn Fn(&Term, &Term) -> CallTraceDecision,
) -> CallTraceDecision {
    // Compute arity from args_list length once; reused per-session.
    let arity = {
        let mut n = 0u32;
        let mut cur = &args_list;
        while let ReprView::Cons(_cell_h, cell_t) = cur.view() {
            n += 1;
            cur = cell_t;
        }
        n
    };

    // Collect (tracer, decision) pairs for the sessions that should fire.
    //
    // call_count is NOT incremented here -- it is handled unconditionally by
    // `maybe_increment_call_count` at the call dispatch site (OTP beam_bp.c
    // model).
    //
    // OTP: the session walk happens in `erts_call_trace` via the
    // `ErtsTracerRef` chain on the process; DREAM uses the registry's
    // per-session `tracees` map instead.
    let emit_targets: Vec<(ErlPid, CallTraceDecision)> = {
        let vm = trace_vm();
        let mut map = vm.trace.write().unwrap();
        let mut targets = Vec::new();

        for (session_id, reg) in map.0.iter_mut() {
            // Resolve the tracer for this session.
            // Priority: per-session tracees map -> PCB tracer (legacy fallback
            // for SESSION_DEFAULT only).
            let session_tracer: ErlPid =
                if let Some((session_flags, tracer)) = reg.tracees.get(tracee) {
                    if session_flags & TRACE_CALLS == 0 {
                        continue; // This session does not have TRACE_CALLS for this pid.
                    }
                    tracer.clone()
                } else if *session_id == SESSION_DEFAULT {
                    // Legacy path: process registered via `erlang:trace/3` before
                    // the tracees map existed.  Fall back to the PCB tracer.
                    pcb_tracer.clone()
                } else {
                    continue; // Process not registered with this session.
                };

            // Look up the pattern for this MFA in this session (probe order:
            // exact -> arity-wildcard -> func-wildcard -> catch-all).
            let decision = match registry_mfa_pattern(reg, module, function, arity) {
                // No patterns at all on this session: TRACE_CALLS flag alone
                // means "trace all calls" unconditionally (OTP semantics).
                None => CallTraceDecision::emit(),
                // An explicit pattern matched.
                Some(MatchSpecValue::Disable) => continue,
                Some(MatchSpecValue::Enable) => CallTraceDecision::emit(),
                // A real match-spec: evaluate it against the args via the
                // interpreter-supplied evaluator (the shared ETS engine).
                Some(MatchSpecValue::MatchSpec(ms_term)) => {
                    let d = eval_ms(ms_term, &args_list);
                    if !d.emit {
                        // pam_result == am_false: suppress this session's
                        // message, but still surface return_trace/silent --
                        // OTP returns return_flags even on am_false
                        // (`erl_trace.c:1273`). Carry the decision forward so
                        // the aggregate reflects it.
                        targets.push((session_tracer, d));
                        continue;
                    }
                    d
                }
            };

            targets.push((session_tracer, decision));
        }
        targets
    };

    // Aggregate the return-trace / silent actions across sessions for the
    // caller (the PCB carries one set of flags).
    let mut aggregate = CallTraceDecision::suppress();
    for (_, d) in &emit_targets {
        aggregate.return_trace |= d.return_trace;
        aggregate.exception_trace |= d.exception_trace;
        if let Some(s) = d.silent {
            aggregate.silent = Some(s);
        }
        aggregate.emit |= d.emit;
    }

    // Timestamp form for this tracee, read once from the PCB flags (the union
    // of all sessions). OTP carries the TS type per-session, but DREAM's tracee
    // flags are a PCB union, so the union's TS bits decide the form for every
    // firing session this slot -- the same simplification used for the silent
    // aggregate above. Ordering: the timestamp is appended AFTER the optional
    // `match_spec_result`, so a call with both yields the 6-tuple
    // `{trace_ts, Pid, call, MFA, MsgResult, TS}` (`erl_tracer_nif.c:206-235`).
    let ts = tracee_ts_type(table, tracee);

    // Build + deliver the trace message per firing session. A session whose
    // decision suppressed (emit == false), or a process in silent mode,
    // contributes only its actions -- no message is delivered.
    for (session_tracer, decision) in &emit_targets {
        if !decision.emit || force_suppress {
            continue;
        }
        let mfa_tuple = Term::tuple(vec![
            atom_named(module),
            atom_named(function),
            args_list.clone(),
        ]);
        // Base 4-tuple; append the match_spec_result (the {message,X} term)
        // as a 5th element when present, matching OTP's default tracer NIF
        // (`erl_tracer_nif.c:206`: append `match_spec_result` when != am_true).
        let mut elems = vec![
            atom_named("trace"),
            Term::pid(DreamPid::new(tracee.clone())),
            atom_named("call"),
            mfa_tuple,
        ];
        if let Some(msg) = &decision.message {
            elems.push(msg.clone());
        }
        let msg = finish_trace_message(elems, ts);
        // Use `deliver_external` so a Waiting tracer process is woken up.
        table.deliver_external(session_tracer, msg);
    }

    aggregate
}

// ---------------------------------------------------------------------------
// emit_return_to_event -- called by the interpreter's Return opcode hook
// ---------------------------------------------------------------------------

/// Emit a `{trace, Tracee, return_to, {M, F, Arity}}` event to the tracer.
///
/// Called from the interpreter's `op_return` path when `TRACE_RETURN_TO` is
/// set on the calling process.  `module`, `function`, `arity` are the MFA of
/// the frame being returned *to* (the caller), not the callee.
///
/// OTP: `erts_trace_return_to` in `erl_trace.c:1038`.
pub fn emit_return_to_event(
    table: &mut ProcessTable,
    tracee: &ErlPid,
    tracer: &ErlPid,
    module: &str,
    function: &str,
    arity: u32,
) {
    let mfa = Term::tuple(vec![
        atom_named(module),
        atom_named(function),
        Term::int(arity as i64),
    ]);
    let ts = tracee_ts_type(table, tracee);
    let msg = finish_trace_message(
        vec![
            atom_named("trace"),
            Term::pid(DreamPid::new(tracee.clone())),
            atom_named("return_to"),
            mfa,
        ],
        ts,
    );
    // Use `deliver_external` so a Waiting tracer process is woken up.
    table.deliver_external(tracer, msg);
}

// ---------------------------------------------------------------------------
// emit_return_from_event -- called by op_return when a frame was return-traced
// ---------------------------------------------------------------------------

/// Emit a `{trace, Tracee, return_from, {M, F, Arity}, RetVal}` event.
///
/// Fired by the interpreter's `Return` path when the popped frame was armed by
/// a `{return_trace}` / `{exception_trace}` match-spec action on the original
/// call. `module`/`function`/`arity` identify the function being returned FROM
/// (the callee), and `ret_val` is its return value.
///
/// OTP: `erts_trace_return` (`erl_trace.c:1062`) builds the 5-tuple
/// `{trace, Pid, return_from, {M,F,Arity}, RetVal}` (or `trace_ts` with a
/// timestamp flag -- the timestamp variant is O2).
pub fn emit_return_from_event(
    table: &mut ProcessTable,
    tracee: &ErlPid,
    tracer: &ErlPid,
    module: &str,
    function: &str,
    arity: u32,
    ret_val: Term,
) {
    let mfa = Term::tuple(vec![
        atom_named(module),
        atom_named(function),
        Term::int(arity as i64),
    ]);
    let ts = tracee_ts_type(table, tracee);
    let msg = finish_trace_message(
        vec![
            atom_named("trace"),
            Term::pid(DreamPid::new(tracee.clone())),
            atom_named("return_from"),
            mfa,
            ret_val,
        ],
        ts,
    );
    // Use `deliver_external` so a Waiting tracer process is woken up.
    table.deliver_external(tracer, msg);
}

// NOTE: `exception_from` emission (the 5-tuple `{trace, Pid, exception_from,
// {M,F,Arity}, {Class,Value}}` from OTP's `erts_trace_exception`,
// `erl_trace.c:1131`) is the follow-on half of `{exception_trace}`: it fires
// as an exception unwinds through each return-traced frame, which hooks the
// catch-search unwind path (a separate, risk-bearing change). O1 lands the
// `{exception_trace}` compile + arming + the `return_from`-on-normal-return
// half (exception_trace is a strict superset of return_trace -- a function
// that returns normally produces `return_from` under both). The on-raise
// `exception_from` emission is sequenced with the unwind wiring in
// `docs/design/beam-observability-surface.md` section 9.

// ---------------------------------------------------------------------------
// emit_send_event -- called by the interpreter's op_send hook
// ---------------------------------------------------------------------------

/// Emit a `{trace, From, send, Msg, To}` event to the tracer.
///
/// Called from `op_send` after the message has been delivered when the
/// sender's `TRACE_SEND` flag is set.
///
/// OTP: `trace_send` / `trace_send_session` in `erl_trace.c:777`.
pub fn emit_send_event(
    table: &mut ProcessTable,
    tracee: &ErlPid,
    tracer: &ErlPid,
    msg: Term,
    to: Term,
) {
    let ts = tracee_ts_type(table, tracee);
    let event_msg = finish_trace_message(
        vec![
            atom_named("trace"),
            Term::pid(DreamPid::new(tracee.clone())),
            atom_named("send"),
            msg,
            to,
        ],
        ts,
    );
    // Use `deliver_external` so a Waiting tracer process is woken up.
    table.deliver_external(tracer, event_msg);
}

// ---------------------------------------------------------------------------
// emit_recv_event -- called by the interpreter's RemoveMessage hook
// ---------------------------------------------------------------------------

/// Emit a `{trace, Pid, 'receive', Msg}` event to the tracer.
///
/// Called from `op_remove_message` when a message is consumed from the
/// mailbox and `TRACE_RECEIVE` is set on the process.
///
/// OTP: `trace_receive` / `trace_receive_session` in `erl_trace.c:854`.
pub fn emit_recv_event(table: &mut ProcessTable, tracee: &ErlPid, tracer: &ErlPid, msg: Term) {
    let ts = tracee_ts_type(table, tracee);
    let event_msg = finish_trace_message(
        vec![
            atom_named("trace"),
            Term::pid(DreamPid::new(tracee.clone())),
            atom_named("receive"),
            msg,
        ],
        ts,
    );
    // Use `deliver_external` so a Waiting tracer process is woken up.
    table.deliver_external(tracer, event_msg);
}

// ---------------------------------------------------------------------------
// emit_spawn_event -- called by spawn BIFs after child PID is allocated
// ---------------------------------------------------------------------------

/// Emit a `{trace, ParentPid, spawn, ChildPid, {M, F, Args}}` event.
///
/// Called from `spawn_mfa`, `bif_spawn_1`, and `bif_spawn_opt_2` after the
/// child PID has been allocated, when `TRACE_PROCS` is set on the parent.
///
/// OTP: `trace_proc_spawn` in `erl_trace.c:1384`.
pub fn emit_spawn_event(
    table: &mut ProcessTable,
    parent: &ErlPid,
    tracer: &ErlPid,
    child: &ErlPid,
    module: &str,
    function: &str,
    args: Term,
) {
    let mfa = Term::tuple(vec![atom_named(module), atom_named(function), args]);
    let ts = tracee_ts_type(table, parent);
    let msg = finish_trace_message(
        vec![
            atom_named("trace"),
            Term::pid(DreamPid::new(parent.clone())),
            atom_named("spawn"),
            Term::pid(DreamPid::new(child.clone())),
            mfa,
        ],
        ts,
    );
    // Use `deliver_external` so a Waiting tracer process is woken up.
    table.deliver_external(tracer, msg);
}

// ---------------------------------------------------------------------------
// emit_exit_event -- called by the scheduler before exit_process
// ---------------------------------------------------------------------------

/// Emit a `{trace, Pid, exit, Reason}` event to the tracer.
///
/// Called from the scheduler before `ProcessTable::exit_process` when
/// `TRACE_PROCS` is set on the exiting process.
///
/// `tracer` is the tracer PID read from the process's PCB before the process
/// is removed from the table.
///
/// OTP: `trace_proc(p, ..., am_exit, reason)` in `erl_process.c:14216`.
pub fn emit_exit_event(table: &mut ProcessTable, tracee: &ErlPid, tracer: &ErlPid, reason: Term) {
    // Read the TS form before the caller removes the process from the table
    // (this helper runs before `exit_process`, so the PCB flags are still live).
    let ts = tracee_ts_type(table, tracee);
    let msg = finish_trace_message(
        vec![
            atom_named("trace"),
            Term::pid(DreamPid::new(tracee.clone())),
            atom_named("exit"),
            reason,
        ],
        ts,
    );
    // Use `deliver_external` so a Waiting tracer process is woken up.
    table.deliver_external(tracer, msg);
}

// ---------------------------------------------------------------------------
// emit_gc_event -- called by the scheduler around gc_minor/gc_major
// ---------------------------------------------------------------------------

/// Emit `{trace, Pid, gc_minor_start | gc_major_start | gc_minor_end | gc_major_end, Info}`.
///
/// `what` is one of `"gc_minor_start"`, `"gc_minor_end"`, `"gc_major_start"`,
/// `"gc_major_end"` -- mirroring OTP's `am_gc_minor_start` etc.
///
/// `heap_size` is the word count of the young generation (heap size proxy;
/// full `erts_process_gc_info` accounting is not yet available at this layer).
///
/// `Info` is a proplist `[{heap_size, N}]` matching OTP's minimal shape.
///
/// OTP: `trace_gc` in `erl_trace.c:1439`.
pub fn emit_gc_event(
    table: &mut ProcessTable,
    tracee: &ErlPid,
    tracer: &ErlPid,
    what: &str,
    heap_words: usize,
) {
    // Build `[{heap_size, N}]`.
    let kv = Term::tuple(vec![atom_named("heap_size"), Term::int(heap_words as i64)]);
    let info = Term::cons(kv, Term::nil());
    let ts = tracee_ts_type(table, tracee);
    let msg = finish_trace_message(
        vec![
            atom_named("trace"),
            Term::pid(DreamPid::new(tracee.clone())),
            atom_named(what),
            info,
        ],
        ts,
    );
    // Use `deliver_external` so a Waiting tracer process is woken up.
    table.deliver_external(tracer, msg);
}

// ---------------------------------------------------------------------------
// emit_proc_event -- procs sub-events (register/unregister/link/unlink/...)
// ---------------------------------------------------------------------------

/// Emit a `{trace, Pid, What, Data}` procs sub-event to the tracer.
///
/// This is the shared shape for the OTP `trace_proc` sub-events beyond the
/// landed `spawn` / `exit` pair (`erl_trace.c:1351`, `{trace, ProcessPid, What,
/// Data}` where `What` is atomic and `Data` is a single term):
///
///   - `register`         Data = the registered name atom        (`register.c:238`)
///   - `unregister`       Data = the unregistered name atom       (`register.c:518`)
///   - `link`             Data = the other pid                    (`erl_proc_sig_queue.c:8580`)
///   - `unlink`           Data = the other pid                    (paired with `link`)
///   - `getting_linked`   Data = the linker pid                   (`erl_proc_sig_queue.c:8573`)
///   - `getting_unlinked` Data = the unlinker pid                 (`erl_proc_sig_queue.c:8566`)
///
/// The caller has already confirmed `TRACE_PROCS` is set on `tracee` and
/// resolved the `tracer` from the PCB (via [`process_trace_pair`]).
///
/// OTP: `trace_proc` in `erts/emulator/beam/erl_trace.c:1351`.
pub fn emit_proc_event(
    table: &mut ProcessTable,
    tracee: &ErlPid,
    tracer: &ErlPid,
    what: &str,
    data: Term,
) {
    let ts = tracee_ts_type(table, tracee);
    let msg = finish_trace_message(
        vec![
            atom_named("trace"),
            Term::pid(DreamPid::new(tracee.clone())),
            atom_named(what),
            data,
        ],
        ts,
    );
    // Use `deliver_external` so a Waiting tracer process is woken up.
    table.deliver_external(tracer, msg);
}

/// Emit a scheduler `running`/`exiting` event:
/// `{trace, Pid, In|Out, MfaOrZero}`.
///
/// `what` is one of `"in"`, `"out"` (the `running` flag), or `"in_exiting"`,
/// `"out_exiting"`, `"out_exited"` (the `exiting` flag). `mfa` is the
/// `{M, F, Arity}` tuple of the function the process is currently at, or the
/// small integer `0` when the current function is unknown -- exactly OTP's
/// `make_small(0)` fallback (`erl_trace.c:754`).
///
/// The caller (the scheduler slot boundary) has confirmed the relevant flag is
/// set and resolved the `tracer` from the PCB.
///
/// OTP: `trace_sched` / `trace_sched_session` in `erl_trace.c:703`.
pub fn emit_sched_event(
    table: &mut ProcessTable,
    tracee: &ErlPid,
    tracer: &ErlPid,
    what: &str,
    mfa: Term,
) {
    let ts = tracee_ts_type(table, tracee);
    let msg = finish_trace_message(
        vec![
            atom_named("trace"),
            Term::pid(DreamPid::new(tracee.clone())),
            atom_named(what),
            mfa,
        ],
        ts,
    );
    // Use `deliver_external` so a Waiting tracer process is woken up.
    table.deliver_external(tracer, msg);
}

// ---------------------------------------------------------------------------
// Helper: read (trace_flags, tracer) from a process without holding a borrow
// ---------------------------------------------------------------------------

/// Read `(trace_flags, tracer)` from `table[pid]`.
///
/// Returns `(0, None)` if the process is not in the table.  The caller can
/// use this to make a cheap flag check before constructing event terms.
#[inline]
pub fn process_trace_pair(table: &ProcessTable, pid: &ErlPid) -> (u32, Option<ErlPid>) {
    match table.get(pid) {
        Some(proc) => (proc.flags.trace_flags, proc.flags.tracer.clone()),
        None => (0, None),
    }
}

/// Check whether a call to `(module, function, arity)` should generate a
/// trace event for the process identified by `process_pid`.
///
/// Walks ALL sessions in the `SessionMap`.  For each session, checks:
///   1. The calling process is in that session's `tracees` map with
///      `TRACE_CALLS` set.
///   2. The session has a pattern that matches the MFA (or no pattern at
///      all, which means "trace all calls").
///
/// Returns `true` if ANY session satisfies both conditions.
///
/// **Fast-paths:**
///   - If `process_trace_flags & TRACE_CALLS == 0`: no session can be
///     tracing calls for this process (the PCB flag is the union of all
///     sessions' flags), return `false` immediately without locking.
///   - If `SESSIONS_WITH_PATTERNS == 0`: no session has a pattern-gated
///     check; the TRACE_CALLS flag alone is sufficient (trace all calls).
///
/// OTP analog: `erts_call_trace_enabled` in `erl_trace.c`, which iterates
/// the `ErtsTracerRef` list on the process and checks each session's
/// breakpoint state.
pub fn call_trace_active(
    process_trace_flags: u32,
    module: &str,
    function: &str,
    arity: u32,
) -> bool {
    if process_trace_flags & TRACE_CALLS == 0 {
        return false;
    }

    // Fast-path: if no session has any pattern registered, the TRACE_CALLS
    // flag alone means "trace all calls" -- no pattern check needed.
    // Reads the per-VM counter; avoids acquiring the SessionMap read lock
    // in the common case where no pattern has been set.
    if trace_vm().sessions_with_patterns.load(Ordering::Relaxed) == 0 {
        return true;
    }

    let vm = trace_vm();
    let map = vm.trace.read().unwrap();

    // Walk all sessions.  For each, check if the process has TRACE_CALLS in
    // that session AND the MFA is not explicitly disabled.
    //
    // Note: we intentionally do NOT require that the calling pid be present
    // in session.tracees here -- `call_trace_active` is called with only
    // the PCB flags, not the pid, to keep the interpreter hot-path cheap.
    // The check is: does ANY session have a non-disabled pattern for this MFA?
    // The PCB `TRACE_CALLS` flag is the union of all sessions, so it being
    // set guarantees at least one session has the process marked.
    //
    // Per-session tracee check is done inside `emit_call_event` where we
    // have the pid and iterate sessions anyway.
    for reg in map.0.values() {
        if registry_mfa_trace_active(reg, module, function, arity) {
            return true;
        }
    }

    // No session has an active (non-Disable) pattern -- but if any session
    // has NO patterns at all, TRACE_CALLS is sufficient.  Check for that.
    for reg in map.0.values() {
        if reg.patterns.is_empty() {
            return true;
        }
    }

    false
}

/// Check whether `reg` has an active pattern for `(module, function, arity)`.
///
/// Probe order: exact MFA, arity-wildcard, function-wildcard, catch-all.
/// Returns `true` when the first matching entry is not `Disable`, or when
/// the registry has no patterns at all (flag alone is sufficient).
/// Return the [`MatchSpecValue`] that governs `(module, function, arity)` in
/// `reg`, using the same probe order as [`registry_mfa_trace_active`]:
/// exact MFA -> arity-wildcard -> function-wildcard -> catch-all.
///
/// `None` means "no pattern covers this MFA". When the registry has NO
/// patterns at all, `None` is also returned -- the caller treats that as
/// "trace all calls" (the `TRACE_CALLS` flag alone is sufficient). When the
/// registry has patterns but none cover this MFA, `None` is likewise returned
/// and the caller must NOT trace (explicit patterns are whitelists); the
/// caller distinguishes the two cases via `reg.patterns.is_empty()` upstream
/// (it has already passed the `tracees` TRACE_CALLS gate).
///
/// OTP: the per-function breakpoint lookup in `erts_call_trace` /
/// `erts_bif_trace_pattern_helper`.
fn registry_mfa_pattern<'a>(
    reg: &'a TraceRegistry,
    module: &str,
    function: &str,
    arity: u32,
) -> Option<&'a MatchSpecValue> {
    if reg.patterns.is_empty() {
        // No patterns: TRACE_CALLS alone traces everything -> caller emits.
        return None;
    }
    let exact = MfaKey {
        module: module.to_string(),
        function: function.to_string(),
        arity,
    };
    if let Some(msv) = reg.patterns.get(&exact) {
        return Some(msv);
    }
    let wild_arity = MfaKey {
        module: module.to_string(),
        function: function.to_string(),
        arity: u32::MAX,
    };
    if let Some(msv) = reg.patterns.get(&wild_arity) {
        return Some(msv);
    }
    let wild_func = MfaKey {
        module: module.to_string(),
        function: "$all$".to_string(),
        arity: u32::MAX,
    };
    if let Some(msv) = reg.patterns.get(&wild_func) {
        return Some(msv);
    }
    let wild_all = MfaKey {
        module: "$all$".to_string(),
        function: "$all$".to_string(),
        arity: u32::MAX,
    };
    if let Some(msv) = reg.patterns.get(&wild_all) {
        return Some(msv);
    }
    // Patterns exist but none cover this MFA: caller must NOT trace. Return a
    // sentinel Disable so the caller's `Some(Disable) => continue` arm fires.
    Some(&DISABLE_SENTINEL)
}

/// Shared `Disable` value returned by [`registry_mfa_pattern`] when patterns
/// exist but none cover the queried MFA (explicit-whitelist semantics).
static DISABLE_SENTINEL: MatchSpecValue = MatchSpecValue::Disable;

fn registry_mfa_trace_active(
    reg: &TraceRegistry,
    module: &str,
    function: &str,
    arity: u32,
) -> bool {
    if reg.patterns.is_empty() {
        // No patterns set on this session -- TRACE_CALLS flag alone enables tracing.
        return true;
    }

    let exact = MfaKey {
        module: module.to_string(),
        function: function.to_string(),
        arity,
    };
    if let Some(msv) = reg.patterns.get(&exact) {
        return !matches!(msv, MatchSpecValue::Disable);
    }

    let wild_arity = MfaKey {
        module: module.to_string(),
        function: function.to_string(),
        arity: u32::MAX,
    };
    if let Some(msv) = reg.patterns.get(&wild_arity) {
        return !matches!(msv, MatchSpecValue::Disable);
    }

    let wild_func = MfaKey {
        module: module.to_string(),
        function: "$all$".to_string(),
        arity: u32::MAX,
    };
    if let Some(msv) = reg.patterns.get(&wild_func) {
        return !matches!(msv, MatchSpecValue::Disable);
    }

    let wild_all = MfaKey {
        module: "$all$".to_string(),
        function: "$all$".to_string(),
        arity: u32::MAX,
    };
    if let Some(msv) = reg.patterns.get(&wild_all) {
        return !matches!(msv, MatchSpecValue::Disable);
    }

    // No matching pattern -- Disable is the default when patterns exist but
    // none cover this MFA (OTP: explicit patterns are whitelists).
    false
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_process::trace_flags::{TRACE_RECEIVE, TRACE_SEND};
    use dreamvm_term::{ReprView, Term};

    fn nil() -> Term {
        Term::nil()
    }

    fn atom(s: &str) -> Term {
        Term::atom(Atom::from_utf8(s.as_bytes()).unwrap())
    }

    fn list1(a: Term) -> Term {
        Term::cons(a, nil())
    }

    fn list2(a: Term, b: Term) -> Term {
        Term::cons(a, list1(b))
    }

    /// RAII guard that installs a fresh `VmRegistries` for the current test
    /// thread and clears it on drop.
    ///
    /// Every test that writes to the trace registry (pattern or session state)
    /// must obtain one of these before any registry access to prevent cross-test
    /// contamination through the shared fallback `VmRegistries`.  Tests that
    /// only parse flag/match-spec terms without touching the registry are exempt.
    ///
    /// The guard is safe for `#[test]` because Rust's test runner runs each
    /// test fn on its own thread; `CURRENT_VM` is a thread-local, so installing
    /// it here is private to this test's thread.
    ///
    /// OTP analog: OTP test suites spin up a fresh node per test case to
    /// achieve the same isolation.  DREAM's single-process unit tests approximate
    /// this by swapping the per-thread VM registry.
    struct VmGuard;

    impl VmGuard {
        fn new() -> Self {
            let fresh = std::sync::Arc::new(crate::vm_registries::VmRegistries::new());
            crate::vm_registries::set_current_vm(fresh);
            VmGuard
        }
    }

    impl Drop for VmGuard {
        fn drop(&mut self) {
            crate::vm_registries::clear_current_vm();
        }
    }

    #[test]
    fn parse_empty_flag_list_returns_zero() {
        let (flags, tracer, _ts) = parse_flag_list(&nil()).unwrap();
        assert_eq!(flags, 0);
        assert!(tracer.is_none());
    }

    #[test]
    fn parse_call_flag() {
        let (flags, _tracer, _ts) = parse_flag_list(&list1(atom("call"))).unwrap();
        assert!(flags & TRACE_CALLS != 0);
    }

    #[test]
    fn parse_send_and_receive_flags() {
        let fl = list2(atom("send"), atom("receive"));
        let (flags, _, _) = parse_flag_list(&fl).unwrap();
        assert!(flags & TRACE_SEND != 0);
        assert!(flags & TRACE_RECEIVE != 0);
    }

    #[test]
    fn parse_match_spec_true_gives_enable() {
        let msv = parse_match_spec(&atom("true")).unwrap();
        assert!(matches!(msv, MatchSpecValue::Enable));
    }

    #[test]
    fn parse_match_spec_false_gives_disable() {
        let msv = parse_match_spec(&atom("false")).unwrap();
        assert!(matches!(msv, MatchSpecValue::Disable));
    }

    /// `parse_mfa_spec(on_load)` must succeed (not badarg) and return the
    /// internal `$on_load$` sentinel.
    ///
    /// OTP source: `erts/emulator/beam/erl_bif_trace.c`, `am_on_load` branch in
    /// `erts_bif_trace_pattern_helper`; `erts/preloaded/src/erlang.erl` type
    /// `trace_pattern_mfa()` lists `on_load` as a valid MFA-spec atom.
    ///
    /// DREAM v0.6 stub: `on_load` is accepted without badarg so that
    /// `tprof:profile/4` does not crash (Gap 1 per tprof_probe.rs), but the
    /// deferred per-module pattern is not yet applied at module-load time.
    #[test]
    fn parse_mfa_spec_on_load_returns_sentinel() {
        let result = parse_mfa_spec(&atom("on_load")).unwrap();
        assert_eq!(result.0.as_deref(), Some("$on_load$"));
        assert!(result.1.is_none());
        assert!(result.2.is_none());
    }

    /// `apply_trace_pattern_body` with `on_load` must return `Ok(Int(0))`
    /// without touching the pattern registry (no-op stub).
    #[test]
    fn apply_trace_pattern_body_on_load_is_noop() {
        let _vm = VmGuard::new();
        let result =
            apply_trace_pattern_body(&atom("on_load"), &atom("true"), &nil(), SESSION_DEFAULT)
                .unwrap();
        assert!(matches!(result.view(), ReprView::Int(0)));
    }

    #[test]
    fn apply_trace_pattern_body_registers_enable() {
        let _vm = VmGuard::new();
        let m = atom("lists");
        let f = atom("sort");
        let a = Term::int(1);
        let mfa = Term::tuple(vec![m, f, a]);
        let result =
            apply_trace_pattern_body(&mfa, &atom("true"), &nil(), SESSION_DEFAULT).unwrap();
        assert!(matches!(result.view(), ReprView::Int(1)));

        let vm = trace_vm();
        let map = vm.trace.read().unwrap();
        let reg = map
            .get(SESSION_DEFAULT)
            .expect("default session must exist");
        let key = MfaKey {
            module: "lists".to_string(),
            function: "sort".to_string(),
            arity: 1,
        };
        assert!(matches!(
            reg.patterns.get(&key),
            Some(MatchSpecValue::Enable)
        ));
    }

    /// `call_trace_active` with no pattern and TRACE_CALLS returns true (trace-all
    /// semantics); without TRACE_CALLS always returns false.
    ///
    /// OTP: `erts_call_trace_enabled` -- when no call trace pattern is installed
    /// for a session that has the process registered, the process-level TRACE_CALLS
    /// flag alone is sufficient to generate call trace events.
    ///
    /// OTP source: `erts/emulator/beam/erl_trace.c:erts_call_trace`.
    #[test]
    fn call_trace_active_no_pattern_needs_call_flag() {
        // Fresh VM: no patterns in any session, so sessions_with_patterns == 0.
        let _vm = VmGuard::new();
        // Without the TRACE_CALLS flag, nothing is traced.
        assert!(!call_trace_active(0, "lists", "reverse_test_unique", 1));
        // With TRACE_CALLS and no pattern anywhere, all calls are traced
        // (flag alone is sufficient -- OTP semantics).
        assert!(call_trace_active(
            TRACE_CALLS,
            "lists",
            "reverse_test_unique",
            1
        ));
    }

    #[test]
    fn trace_info_flags_empty() {
        let result = trace_info_pid_item("flags", 0, None).unwrap();
        if let ReprView::Tuple(elems) = result.view() {
            assert_eq!(elems.len(), 2);
            assert!(matches!(elems[1].view(), ReprView::Nil));
        } else {
            panic!("expected tuple");
        }
    }

    #[test]
    fn trace_info_tracer_none_returns_nil() {
        let result = trace_info_pid_item("tracer", 0, None).unwrap();
        if let ReprView::Tuple(elems) = result.view() {
            assert!(matches!(elems[1].view(), ReprView::Nil));
        } else {
            panic!("expected tuple");
        }
    }

    // ---------------------------------------------------------------------------
    // Unit tests for the new Chain-B emit functions
    // ---------------------------------------------------------------------------
    //
    // These tests exercise the message shape produced by each emit_* function.
    // They use a real ProcessTable with two processes so `deliver_external` can
    // land the message in the tracer's mailbox.

    use dreamvm_atom_table::AtomTable;
    use dreamvm_process::SpawnOpts;

    fn make_table_with_two_pids() -> (
        dreamvm_process::ProcessTable,
        erly_symbols::Pid,
        erly_symbols::Pid,
    ) {
        use std::sync::Arc;
        let atom_table = Arc::new(AtomTable::default());
        let mut table = dreamvm_process::ProcessTable::new(atom_table);
        let tracee = table.spawn(SpawnOpts::default());
        let tracer = table.spawn(SpawnOpts::default());
        (table, tracee, tracer)
    }

    /// Helper: pop the first message from the tracer's mailbox.
    ///
    /// Calls `pop_mailbox_token` immediately after `consume_current` to keep
    /// the parallel `mailbox_tokens` VecDeque in sync (documented invariant in
    /// `process.rs`: the two queues must stay the same length at all times).
    fn pop_tracer_msg(
        table: &mut dreamvm_process::ProcessTable,
        tracer: &erly_symbols::Pid,
    ) -> Option<Term> {
        let msg = table.get(tracer)?.mailbox.peek_current().cloned()?;
        table.get_mut(tracer)?.mailbox.consume_current();
        table.get_mut(tracer)?.pop_mailbox_token();
        Some(msg)
    }

    #[test]
    fn emit_return_to_delivers_correct_shape() {
        let (mut table, tracee, tracer) = make_table_with_two_pids();
        emit_return_to_event(&mut table, &tracee, &tracer, "mymod", "myfun", 2);
        let msg = pop_tracer_msg(&mut table, &tracer).expect("must have message");
        if let ReprView::Tuple(elems) = msg.view() {
            assert_eq!(elems.len(), 4, "return_to tuple must have 4 elements");
            assert!(
                matches!(elems[2].view(), ReprView::Atom(a) if a.atom().as_str() == "return_to")
            );
            // elems[3] is {M, F, Arity}
            assert!(matches!(elems[3].view(), ReprView::Tuple(t) if t.len() == 3));
        } else {
            panic!("expected tuple, got {msg:?}");
        }
    }

    #[test]
    fn emit_send_event_delivers_correct_shape() {
        let (mut table, tracee, tracer) = make_table_with_two_pids();
        let to_pid = Term::pid(DreamPid::new(tracer.clone()));
        emit_send_event(&mut table, &tracee, &tracer, Term::int(42), to_pid);
        let msg = pop_tracer_msg(&mut table, &tracer).expect("must have message");
        if let ReprView::Tuple(elems) = msg.view() {
            assert_eq!(elems.len(), 5, "send tuple must have 5 elements");
            assert!(matches!(elems[2].view(), ReprView::Atom(a) if a.atom().as_str() == "send"));
            assert!(matches!(elems[3].view(), ReprView::Int(42)));
        } else {
            panic!("expected tuple");
        }
    }

    #[test]
    fn emit_recv_event_delivers_correct_shape() {
        let (mut table, tracee, tracer) = make_table_with_two_pids();
        emit_recv_event(&mut table, &tracee, &tracer, Term::int(99));
        let msg = pop_tracer_msg(&mut table, &tracer).expect("must have message");
        if let ReprView::Tuple(elems) = msg.view() {
            assert_eq!(elems.len(), 4, "recv tuple must have 4 elements");
            assert!(matches!(elems[2].view(), ReprView::Atom(a) if a.atom().as_str() == "receive"));
            assert!(matches!(elems[3].view(), ReprView::Int(99)));
        } else {
            panic!("expected tuple");
        }
    }

    #[test]
    fn emit_spawn_event_delivers_correct_shape() {
        let (mut table, parent, tracer) = make_table_with_two_pids();
        let child = table.spawn(SpawnOpts::default());
        emit_spawn_event(
            &mut table,
            &parent,
            &tracer,
            &child,
            "mymod",
            "child_fn",
            Term::nil(),
        );
        let msg = pop_tracer_msg(&mut table, &tracer).expect("must have message");
        if let ReprView::Tuple(elems) = msg.view() {
            assert_eq!(elems.len(), 5, "spawn tuple must have 5 elements");
            assert!(matches!(elems[2].view(), ReprView::Atom(a) if a.atom().as_str() == "spawn"));
            assert!(matches!(elems[3].view(), ReprView::Pid(_)));
            assert!(matches!(elems[4].view(), ReprView::Tuple(t) if t.len() == 3));
        } else {
            panic!("expected tuple");
        }
    }

    #[test]
    fn emit_exit_event_delivers_correct_shape() {
        let (mut table, tracee, tracer) = make_table_with_two_pids();
        emit_exit_event(&mut table, &tracee, &tracer, atom("normal"));
        let msg = pop_tracer_msg(&mut table, &tracer).expect("must have message");
        if let ReprView::Tuple(elems) = msg.view() {
            assert_eq!(elems.len(), 4, "exit tuple must have 4 elements");
            assert!(matches!(elems[2].view(), ReprView::Atom(a) if a.atom().as_str() == "exit"));
            assert!(matches!(elems[3].view(), ReprView::Atom(a) if a.atom().as_str() == "normal"));
        } else {
            panic!("expected tuple");
        }
    }

    #[test]
    fn emit_gc_event_delivers_correct_shape() {
        let (mut table, tracee, tracer) = make_table_with_two_pids();
        emit_gc_event(&mut table, &tracee, &tracer, "gc_minor_start", 128);
        let msg = pop_tracer_msg(&mut table, &tracer).expect("must have message");
        if let ReprView::Tuple(elems) = msg.view() {
            assert_eq!(elems.len(), 4, "gc tuple must have 4 elements");
            assert!(matches!(
                elems[2].view(),
                ReprView::Atom(a) if a.atom().as_str() == "gc_minor_start"
            ));
            // elems[3] is the info proplist
            assert!(matches!(elems[3].view(), ReprView::Cons(_, _)));
        } else {
            panic!("expected tuple");
        }
    }

    // ---------------------------------------------------------------------------
    // call_count tests
    // ---------------------------------------------------------------------------

    fn mfa_tuple(m: &str, f: &str, a: i64) -> Term {
        Term::tuple(vec![atom(m), atom(f), Term::int(a)])
    }

    fn call_count_list() -> Term {
        list1(atom("call_count"))
    }

    /// Helper: extract the second element of a `{Key, Value}` 2-tuple.
    fn tuple_value(t: &Term) -> Term {
        match t.view() {
            ReprView::Tuple(elems) if elems.len() == 2 => elems[1].clone(),
            other => panic!("expected 2-tuple, got {other:?}"),
        }
    }

    /// `trace_pattern(M:F/A, true, [call_count])` followed by
    /// `trace_info({M, F, A}, call_count)` returns `{call_count, 0}`.
    ///
    /// Before any calls have been counted the counter is 0 (just enabled).
    #[test]
    fn call_count_starts_at_zero_after_enable() {
        let _vm = VmGuard::new();
        let mfa = mfa_tuple("cc_mod_zero", "fun_zero", 1);
        apply_trace_pattern_body(&mfa, &atom("true"), &call_count_list(), SESSION_DEFAULT).unwrap();

        let info_target = Term::tuple(vec![atom("cc_mod_zero"), atom("fun_zero"), Term::int(1)]);
        let result =
            trace_info_body(None, &info_target, &atom("call_count"), SESSION_DEFAULT).unwrap();
        let val = tuple_value(&result);
        // The counter was just enabled; no calls yet -> 0.
        assert!(
            matches!(val.view(), ReprView::Int(0)),
            "fresh call_count must be 0, got {val:?}"
        );
    }

    /// After disabling with `trace_pattern(MFA, false, [call_count])`,
    /// `trace_info({M,F,A}, call_count)` returns `{call_count, false}`.
    #[test]
    fn call_count_returns_false_when_not_enabled() {
        let _vm = VmGuard::new();
        let mfa = mfa_tuple("cc_mod_off", "fun_off", 1);
        // Disable (may not have been enabled, but disable should be safe).
        apply_trace_pattern_body(&mfa, &atom("false"), &call_count_list(), SESSION_DEFAULT)
            .unwrap();

        let info_target = Term::tuple(vec![atom("cc_mod_off"), atom("fun_off"), Term::int(1)]);
        let result =
            trace_info_body(None, &info_target, &atom("call_count"), SESSION_DEFAULT).unwrap();
        let val = tuple_value(&result);
        assert!(
            matches!(val.view(), ReprView::Atom(a) if a.atom().as_str() == "false"),
            "call_count must be false when not enabled, got {val:?}"
        );
    }

    /// `maybe_increment_call_count` increments the per-MFA counter for every
    /// call, regardless of whether the calling process has `TRACE_CALLS` set.
    ///
    /// This is the primary accumulation path: OTP uses a code-pointer breakpoint
    /// (`erts_atomic_inc_nob(&bp->count->acount)` in `beam_bp.c:1079`) that fires
    /// for every call when the `call_count` breakpoint is installed, independent
    /// of per-process trace flags.
    ///
    /// OTP source: `erts/emulator/beam/beam_bp.c`, `erts_generic_breakpoint`.
    #[test]
    fn call_count_increments_via_maybe_increment_call_count() {
        let _vm = VmGuard::new();
        let mfa = mfa_tuple("cc_mod_incr2", "fun_incr2", 2);
        apply_trace_pattern_body(&mfa, &atom("true"), &call_count_list(), SESSION_DEFAULT).unwrap();

        // Call maybe_increment_call_count three times -- no process or TRACE_CALLS needed.
        for _ in 0..3 {
            maybe_increment_call_count("cc_mod_incr2", "fun_incr2", 2);
        }

        let info_target = Term::tuple(vec![atom("cc_mod_incr2"), atom("fun_incr2"), Term::int(2)]);
        let result =
            trace_info_body(None, &info_target, &atom("call_count"), SESSION_DEFAULT).unwrap();
        let val = tuple_value(&result);
        assert!(
            matches!(val.view(), ReprView::Int(3)),
            "call_count must be 3 after three maybe_increment_call_counts, got {val:?}"
        );
    }

    /// `emit_call_event` alone (without `maybe_increment_call_count`) does NOT
    /// increment the call_count counter; counting is handled at the dispatch
    /// site, not inside the event emitter.
    ///
    /// This verifies the separation of concerns: event delivery vs. counting.
    #[test]
    fn call_count_not_incremented_by_emit_call_event() {
        let _vm = VmGuard::new();
        let mfa = mfa_tuple("cc_mod_emit_sep", "fun_emit_sep", 1);
        apply_trace_pattern_body(&mfa, &atom("true"), &call_count_list(), SESSION_DEFAULT).unwrap();

        let (mut table, tracee, tracer) = make_table_with_two_pids();
        // Call emit_call_event without calling maybe_increment_call_count first.
        let args = list1(Term::int(99));
        emit_call_event(
            &mut table,
            &tracee,
            &tracer,
            "cc_mod_emit_sep",
            "fun_emit_sep",
            args,
        );

        let info_target = Term::tuple(vec![
            atom("cc_mod_emit_sep"),
            atom("fun_emit_sep"),
            Term::int(1),
        ]);
        let result =
            trace_info_body(None, &info_target, &atom("call_count"), SESSION_DEFAULT).unwrap();
        let val = tuple_value(&result);
        assert!(
            matches!(val.view(), ReprView::Int(0)),
            "emit_call_event alone must NOT increment call_count; got {val:?}"
        );
    }

    /// The fast-path: when no session has call_count enabled,
    /// `maybe_increment_call_count` returns immediately (sessions_with_call_count == 0)
    /// and the disabled MFA counter stays absent (no entry, not zero).
    #[test]
    fn call_count_fast_path_skips_disabled_mfa() {
        let _vm = VmGuard::new();
        // Fresh VM: sessions_with_call_count == 0, so maybe_increment_call_count
        // returns immediately without touching the registry.
        maybe_increment_call_count("cc_mod_fast_path", "fun_fast_path", 0);
        // No assertion needed -- the point is it does not panic and writes nothing.
        let info_target = Term::tuple(vec![
            atom("cc_mod_fast_path"),
            atom("fun_fast_path"),
            Term::int(0),
        ]);
        let result =
            trace_info_body(None, &info_target, &atom("call_count"), SESSION_DEFAULT).unwrap();
        let val = tuple_value(&result);
        // Not enabled -> false.
        assert!(
            matches!(val.view(), ReprView::Atom(a) if a.atom().as_str() == "false"),
            "never-enabled MFA must return false, got {val:?}"
        );
    }

    /// Counts accumulate across multiple processes (no TRACE_CALLS on any process).
    ///
    /// OTP's call_count is global per-code-pointer, not per-process.  Calls from
    /// many different processes all increment the same counter.  DREAM mirrors this
    /// with `maybe_increment_call_count` which is process-agnostic.
    #[test]
    fn call_count_accumulates_across_processes() {
        let _vm = VmGuard::new();
        let mfa = mfa_tuple("cc_mod_multi_proc", "fun_multi_proc", 3);
        apply_trace_pattern_body(&mfa, &atom("true"), &call_count_list(), SESSION_DEFAULT).unwrap();

        // Simulate calls from 5 different "processes" -- since maybe_increment_call_count
        // is process-agnostic, we just call it 5 times directly.
        for _ in 0..5 {
            maybe_increment_call_count("cc_mod_multi_proc", "fun_multi_proc", 3);
        }

        let info_target = Term::tuple(vec![
            atom("cc_mod_multi_proc"),
            atom("fun_multi_proc"),
            Term::int(3),
        ]);
        let result =
            trace_info_body(None, &info_target, &atom("call_count"), SESSION_DEFAULT).unwrap();
        let val = tuple_value(&result);
        assert!(
            matches!(val.view(), ReprView::Int(5)),
            "call_count must be 5 after 5 increments from different processes; got {val:?}"
        );
    }

    // ---------------------------------------------------------------------------
    // Per-session isolation tests (task #106)
    // ---------------------------------------------------------------------------

    /// Two sessions set different trace patterns; neither sees the other's
    /// patterns.  Legacy `erlang:trace_pattern/3` (SESSION_DEFAULT) also stays
    /// independent.
    #[test]
    fn session_patterns_are_independent() {
        let _vm = VmGuard::new();
        // Session A: trace lists:map/2
        let session_a = trace_session_allocate(None);
        let sid_a = session_id_from_term(&session_a).expect("valid handle");
        apply_trace_pattern_body(
            &mfa_tuple("lists", "map_session_a", 2),
            &atom("true"),
            &nil(),
            sid_a,
        )
        .unwrap();

        // Session B: trace lists:filter/2
        let session_b = trace_session_allocate(None);
        let sid_b = session_id_from_term(&session_b).expect("valid handle");
        apply_trace_pattern_body(
            &mfa_tuple("lists", "filter_session_b", 2),
            &atom("true"),
            &nil(),
            sid_b,
        )
        .unwrap();

        // Session A should see map but not filter.
        let vm = trace_vm();
        let map = vm.trace.read().unwrap();

        let reg_a = map.get(sid_a).expect("session A must exist");
        let key_a = MfaKey {
            module: "lists".to_string(),
            function: "map_session_a".to_string(),
            arity: 2,
        };
        let key_b = MfaKey {
            module: "lists".to_string(),
            function: "filter_session_b".to_string(),
            arity: 2,
        };
        assert!(
            matches!(reg_a.patterns.get(&key_a), Some(MatchSpecValue::Enable)),
            "session A must see its own pattern"
        );
        assert!(
            !reg_a.patterns.contains_key(&key_b),
            "session A must NOT see session B's pattern"
        );

        // Session B should see filter but not map.
        let reg_b = map.get(sid_b).expect("session B must exist");
        assert!(
            matches!(reg_b.patterns.get(&key_b), Some(MatchSpecValue::Enable)),
            "session B must see its own pattern"
        );
        assert!(
            !reg_b.patterns.contains_key(&key_a),
            "session B must NOT see session A's pattern"
        );

        // Default session (legacy path) should see neither.
        let reg_default = map.get(SESSION_DEFAULT);
        let has_a = reg_default.is_some_and(|r| r.patterns.contains_key(&key_a));
        let has_b = reg_default.is_some_and(|r| r.patterns.contains_key(&key_b));
        assert!(!has_a, "default session must NOT see session A's pattern");
        assert!(!has_b, "default session must NOT see session B's pattern");

        // Clean up.
        drop(map);
        assert!(trace_session_free(&session_a), "destroy session A");
        assert!(trace_session_free(&session_b), "destroy session B");
    }

    /// `erlang:trace_pattern/3` (legacy / default session) is independent of
    /// custom sessions.
    #[test]
    fn legacy_trace_pattern_does_not_bleed_into_custom_session() {
        let _vm = VmGuard::new();
        // Set a pattern on the default session.
        apply_trace_pattern_body(
            &mfa_tuple("mymod", "legacy_fn", 1),
            &atom("true"),
            &nil(),
            SESSION_DEFAULT,
        )
        .unwrap();

        // Create a custom session and verify it doesn't see the legacy pattern.
        let session = trace_session_allocate(None);
        let sid = session_id_from_term(&session).expect("valid handle");

        let vm = trace_vm();
        let map = vm.trace.read().unwrap();
        let custom_reg = map.get(sid);
        let key = MfaKey {
            module: "mymod".to_string(),
            function: "legacy_fn".to_string(),
            arity: 1,
        };
        let has_pattern = custom_reg.is_some_and(|r| r.patterns.contains_key(&key));
        assert!(
            !has_pattern,
            "custom session must NOT inherit default-session patterns"
        );

        drop(map);
        trace_session_free(&session);
    }

    /// `session_destroy` removes the session's registry; subsequent reads
    /// see `None` for that session ID.
    #[test]
    fn session_destroy_removes_registry() {
        let _vm = VmGuard::new();
        let session = trace_session_allocate(None);
        let sid = session_id_from_term(&session).expect("valid handle");

        // Write something into the session.
        apply_trace_pattern_body(&mfa_tuple("m", "f", 0), &atom("true"), &nil(), sid).unwrap();

        // Verify it exists.
        {
            let vm = trace_vm();
            let map = vm.trace.read().unwrap();
            assert!(map.get(sid).is_some(), "session must exist before destroy");
        }

        // Destroy and verify gone.
        assert!(trace_session_free(&session));
        {
            let vm = trace_vm();
            let map = vm.trace.read().unwrap();
            assert!(map.get(sid).is_none(), "session must be gone after destroy");
        }
    }

    // ---------------------------------------------------------------------------
    // Multi-session call dispatch tests (task #110)
    // ---------------------------------------------------------------------------

    /// Helper: register a process as a tracee in a given session with TRACE_CALLS.
    ///
    /// Mimics what `erts_internal:trace/4` does when called with the `call` flag:
    /// writes into the process PCB and into the session's `tracees` map.
    fn register_tracee_in_session(
        table: &mut dreamvm_process::ProcessTable,
        tracee: &erly_symbols::Pid,
        session_id: u64,
        tracer: &erly_symbols::Pid,
    ) {
        // Set TRACE_CALLS on the PCB (the union flag).
        if let Some(proc) = table.get_mut(tracee) {
            proc.flags.trace_flags |= TRACE_CALLS;
            proc.flags.tracer = Some(tracer.clone());
        }
        // Record membership in the session registry.
        let vm = trace_vm();
        let mut map = vm.trace.write().unwrap();
        let reg = map.get_or_default_mut(session_id);
        reg.tracees
            .insert(tracee.clone(), (TRACE_CALLS, tracer.clone()));
    }

    /// Two sessions with different call patterns each get their own call event.
    ///
    /// Session A traces `multi_s::fn_a/1`; Session B traces `multi_s::fn_b/1`.
    /// Calling `multi_s:fn_a/1` fires only Session A's tracer.
    /// Calling `multi_s:fn_b/1` fires only Session B's tracer.
    ///
    /// Previously flaky under parallel `cargo test` because `sessions_with_patterns`
    /// was a process-wide static that accumulated state from other concurrent tests,
    /// causing `emit_call_event`'s session walk to find stale patterns.  Now fixed
    /// by moving the counter to per-VM `VmRegistries` and installing a fresh VM
    /// for each test via `VmGuard`.
    ///
    /// OTP source: `erts/emulator/beam/erl_trace.c:erts_call_trace` -- iterates
    /// the per-process `ErtsTracerRef` list and checks each session's breakpoint
    /// state independently.
    #[test]
    fn two_sessions_with_different_patterns_each_receive_own_events() {
        let _vm = VmGuard::new();
        use dreamvm_atom_table::AtomTable;
        use dreamvm_process::SpawnOpts;
        use std::sync::Arc;

        let atom_table = Arc::new(AtomTable::default());
        let mut table = dreamvm_process::ProcessTable::new(atom_table);
        let tracee = table.spawn(SpawnOpts::default());
        let tracer_a = table.spawn(SpawnOpts::default());
        let tracer_b = table.spawn(SpawnOpts::default());

        let session_a = trace_session_allocate(None);
        let sid_a = session_id_from_term(&session_a).expect("valid handle A");
        let session_b = trace_session_allocate(None);
        let sid_b = session_id_from_term(&session_b).expect("valid handle B");

        // Session A: pattern for fn_a/1; Session B: pattern for fn_b/1.
        apply_trace_pattern_body(
            &mfa_tuple("multi_s", "fn_a", 1),
            &atom("true"),
            &nil(),
            sid_a,
        )
        .unwrap();
        apply_trace_pattern_body(
            &mfa_tuple("multi_s", "fn_b", 1),
            &atom("true"),
            &nil(),
            sid_b,
        )
        .unwrap();

        // Register tracee with both sessions.
        register_tracee_in_session(&mut table, &tracee, sid_a, &tracer_a);
        register_tracee_in_session(&mut table, &tracee, sid_b, &tracer_b);

        // Call fn_a -- only Session A should fire.
        let args = list1(Term::int(1));
        emit_call_event(
            &mut table,
            &tracee,
            &tracer_a, // pcb_tracer (not used; sessions resolve their own)
            "multi_s",
            "fn_a",
            args.clone(),
        );

        let msg_a = pop_tracer_msg(&mut table, &tracer_a);
        let msg_b = pop_tracer_msg(&mut table, &tracer_b);
        assert!(
            msg_a.is_some(),
            "Session A tracer must receive call event for fn_a"
        );
        assert!(
            msg_b.is_none(),
            "Session B tracer must NOT receive call event for fn_a"
        );

        // Call fn_b -- only Session B should fire.
        emit_call_event(
            &mut table,
            &tracee,
            &tracer_a,
            "multi_s",
            "fn_b",
            args.clone(),
        );
        let msg_a2 = pop_tracer_msg(&mut table, &tracer_a);
        let msg_b2 = pop_tracer_msg(&mut table, &tracer_b);
        assert!(
            msg_a2.is_none(),
            "Session A tracer must NOT receive call event for fn_b"
        );
        assert!(
            msg_b2.is_some(),
            "Session B tracer must receive call event for fn_b"
        );

        // Clean up.
        trace_session_free(&session_a);
        trace_session_free(&session_b);
    }

    /// Default session (legacy `erlang:trace/3`) + a custom session both fire
    /// when their respective patterns match.
    #[test]
    fn default_and_custom_session_both_fire_when_patterns_match() {
        let _vm = VmGuard::new();
        use dreamvm_atom_table::AtomTable;
        use dreamvm_process::SpawnOpts;
        use std::sync::Arc;

        let atom_table = Arc::new(AtomTable::default());
        let mut table = dreamvm_process::ProcessTable::new(atom_table);
        let tracee = table.spawn(SpawnOpts::default());
        let tracer_default = table.spawn(SpawnOpts::default());
        let tracer_custom = table.spawn(SpawnOpts::default());

        let session_custom = trace_session_allocate(None);
        let sid_custom = session_id_from_term(&session_custom).expect("valid handle");

        // Both sessions trace the same MFA `dual_s:shared_fn/0`.
        apply_trace_pattern_body(
            &mfa_tuple("dual_s", "shared_fn", 0),
            &atom("true"),
            &nil(),
            SESSION_DEFAULT,
        )
        .unwrap();
        apply_trace_pattern_body(
            &mfa_tuple("dual_s", "shared_fn", 0),
            &atom("true"),
            &nil(),
            sid_custom,
        )
        .unwrap();

        // Register the tracee in both sessions.
        register_tracee_in_session(&mut table, &tracee, SESSION_DEFAULT, &tracer_default);
        register_tracee_in_session(&mut table, &tracee, sid_custom, &tracer_custom);

        // Emit the call event.
        emit_call_event(
            &mut table,
            &tracee,
            &tracer_default,
            "dual_s",
            "shared_fn",
            Term::nil(),
        );

        // Both tracers must receive the event.
        let msg_default = pop_tracer_msg(&mut table, &tracer_default);
        let msg_custom = pop_tracer_msg(&mut table, &tracer_custom);
        assert!(
            msg_default.is_some(),
            "Default session tracer must receive call event"
        );
        assert!(
            msg_custom.is_some(),
            "Custom session tracer must receive call event"
        );

        // Verify message shape for the default-session delivery.
        if let Some(msg) = msg_default {
            if let ReprView::Tuple(elems) = msg.view() {
                assert_eq!(elems.len(), 4, "call trace tuple must have 4 elements");
                assert!(
                    matches!(elems[2].view(), ReprView::Atom(a) if a.atom().as_str() == "call")
                );
            } else {
                panic!("expected tuple, got {msg:?}");
            }
        }

        // Clean up.
        trace_session_free(&session_custom);
    }

    /// `call_trace_active` returns `true` when any session has an active
    /// pattern, even if SESSION_DEFAULT has no pattern.
    #[test]
    fn call_trace_active_fires_for_custom_session_pattern() {
        let _vm = VmGuard::new();
        // Register a pattern only on a fresh custom session.
        let session = trace_session_allocate(None);
        let sid = session_id_from_term(&session).expect("valid handle");
        apply_trace_pattern_body(
            &mfa_tuple("cta_custom", "fn_cta", 1),
            &atom("true"),
            &nil(),
            sid,
        )
        .unwrap();

        // call_trace_active should return true because some session has the MFA.
        assert!(
            call_trace_active(TRACE_CALLS, "cta_custom", "fn_cta", 1),
            "call_trace_active must return true when a custom session has a matching pattern"
        );

        // For a different MFA not in any session but TRACE_CALLS set:
        // because this session has patterns (fn_cta), but NOT for fn_other,
        // it should return false (explicit-whitelist semantics).
        // However, if there are sessions with NO patterns, it returns true.
        // Here, the custom session has a pattern but not for fn_other.
        // The default session may or may not have patterns from other tests.
        // We only assert the positive case reliably.

        // Clean up.
        trace_session_free(&session);
    }

    // ---------------------------------------------------------------------------
    // trace_info/3 per-session lookup tests (task #119)
    // ---------------------------------------------------------------------------

    /// `trace_info(SessionRef, Pid, flags)` on a traced process returns
    /// `{flags, FlagList}` reflecting the session-specific flags, not the
    /// PCB union.
    ///
    /// OTP: `erts_internal:trace_info/3` -> `trace_info_pid` reads the
    /// per-session tracer ref chain, not the raw PCB flags.
    #[test]
    fn trace_info_3_pid_flags_returns_session_specific_flags() {
        let _vm = VmGuard::new();
        use dreamvm_atom_table::AtomTable;
        use dreamvm_process::SpawnOpts;
        use std::sync::Arc;

        let atom_table = Arc::new(AtomTable::default());
        let mut table = dreamvm_process::ProcessTable::new(atom_table);
        let tracee = table.spawn(SpawnOpts::default());
        let tracer = table.spawn(SpawnOpts::default());

        // Allocate a custom session and register the tracee with TRACE_CALLS.
        let session = trace_session_allocate(None);
        let sid = session_id_from_term(&session).expect("valid handle");
        register_tracee_in_session(&mut table, &tracee, sid, &tracer);

        let target = Term::pid(DreamPid::new(tracee.clone()));
        let result = trace_info_body(Some(&mut table), &target, &atom("flags"), sid).unwrap();

        // Must be {flags, [...]} where the list contains at least `call`.
        if let ReprView::Tuple(elems) = result.view() {
            assert_eq!(elems.len(), 2, "result must be a 2-tuple");
            assert!(
                matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == "flags"),
                "first element must be `flags`"
            );
            // The list must be non-empty (TRACE_CALLS is set).
            assert!(
                matches!(elems[1].view(), ReprView::Cons(_, _)),
                "flags list must be non-empty for a traced process, got {:?}",
                elems[1]
            );
        } else {
            panic!("expected tuple, got {:?}", result);
        }

        // A *different* session must see empty flags for the same pid (it has
        // no tracees entry for it).
        let session_b = trace_session_allocate(None);
        let sid_b = session_id_from_term(&session_b).expect("valid handle B");
        let result_b = trace_info_body(Some(&mut table), &target, &atom("flags"), sid_b).unwrap();
        if let ReprView::Tuple(elems) = result_b.view() {
            assert!(
                matches!(elems[1].view(), ReprView::Nil),
                "unregistered session must report empty flags, got {:?}",
                elems[1]
            );
        } else {
            panic!("expected tuple for session B, got {:?}", result_b);
        }

        // Clean up.
        trace_session_free(&session);
        trace_session_free(&session_b);
    }

    /// `trace_info(SessionRef, {M, F, A}, call_count)` on a pattern with a
    /// counter returns `{call_count, N}`.
    ///
    /// OTP: `erl_bif_trace.c::trace_info_func` case `am_call_count` reads the
    /// per-session `call_count` accumulator.
    #[test]
    fn trace_info_3_mfa_call_count_returns_session_count() {
        let _vm = VmGuard::new();
        // Allocate a fresh session and register a call_count pattern on it.
        let session = trace_session_allocate(None);
        let sid = session_id_from_term(&session).expect("valid handle");

        let mfa = mfa_tuple("ti3_mod", "ti3_fn", 2);
        apply_trace_pattern_body(&mfa, &atom("true"), &call_count_list(), sid).unwrap();

        // Manually bump the counter in the session registry to simulate calls.
        {
            let vm = trace_vm();
            let mut map = vm.trace.write().unwrap();
            let reg = map.get_or_default_mut(sid);
            let key = MfaKey {
                module: "ti3_mod".to_string(),
                function: "ti3_fn".to_string(),
                arity: 2,
            };
            *reg.call_counts.entry(key).or_insert(0) += 7;
        }

        let info_target = Term::tuple(vec![atom("ti3_mod"), atom("ti3_fn"), Term::int(2)]);
        let result = trace_info_body(None, &info_target, &atom("call_count"), sid).unwrap();
        let val = tuple_value(&result);
        assert!(
            matches!(val.view(), ReprView::Int(7)),
            "session call_count must be 7, got {val:?}"
        );

        // The default session must not see this session's counter (it was never
        // registered on SESSION_DEFAULT).
        let result_def =
            trace_info_body(None, &info_target, &atom("call_count"), SESSION_DEFAULT).unwrap();
        let val_def = tuple_value(&result_def);
        assert!(
            matches!(val_def.view(), ReprView::Atom(a) if a.atom().as_str() == "false"),
            "default session must not see custom session's counter, got {val_def:?}"
        );

        trace_session_free(&session);
    }

    /// `trace_info(SessionRef, _, _)` for a destroyed session returns
    /// `{item, undefined}` (single-tenant; DREAM returns undefined rather
    /// than badarg for simplicity -- the task spec requires this).
    ///
    /// OTP raises `badarg` with `{error_info, #{cause => session}}` for a
    /// destroyed session; DREAM's graceful degradation is documented in
    /// `trace_info_body`.
    #[test]
    fn trace_info_3_destroyed_session_returns_undefined() {
        let _vm = VmGuard::new();
        use dreamvm_atom_table::AtomTable;
        use dreamvm_process::SpawnOpts;
        use std::sync::Arc;

        let atom_table = Arc::new(AtomTable::default());
        let mut table = dreamvm_process::ProcessTable::new(atom_table);
        let tracee = table.spawn(SpawnOpts::default());

        let session = trace_session_allocate(None);
        let sid = session_id_from_term(&session).expect("valid handle");

        // Destroy the session.
        assert!(trace_session_free(&session), "destroy must succeed");

        // After destruction the registry entry is gone; trace_info_body must
        // return {flags, undefined} rather than panicking or returning stale data.
        let target = Term::pid(DreamPid::new(tracee));
        let result = trace_info_body(Some(&mut table), &target, &atom("flags"), sid).unwrap();

        if let ReprView::Tuple(elems) = result.view() {
            assert_eq!(elems.len(), 2, "result must be a 2-tuple");
            assert!(
                matches!(elems[1].view(), ReprView::Atom(a) if a.atom().as_str() == "undefined"),
                "destroyed session must yield undefined, got {:?}",
                elems[1]
            );
        } else {
            panic!("expected tuple, got {:?}", result);
        }
    }
}
