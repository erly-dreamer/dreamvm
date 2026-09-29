//! BEAM tracing BIFs and runtime event delivery.
//!
//! This module implements the legacy `erlang:trace/3`,
//! `erlang:trace_pattern/3`, and `erlang:trace_info/2` surface together with
//! OTP's session-scoped `erts_internal` forms. Process trace flags live on the
//! process PCB; patterns, profiler accumulators, tracers, and tracee membership
//! live in the current VM's [`dreamvm_trace::registry::SessionMap`].
//!
//! Custom-session BIFs accept only live handles. The legacy BIFs select
//! [`SESSION_DEFAULT`] explicitly, so malformed or destroyed custom handles
//! cannot fall through to legacy state. Runtime call, message, process, garbage
//! collection, and scheduler hooks use the event helpers here to route each
//! event through every applicable session.
//!
//! All event builders finish through [`finish_trace_message`]. It preserves
//! OTP's `{trace, ...}` shape by default and produces `{trace_ts, ...}` when a
//! timestamp flag is active.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

#[cfg(feature = "term-heap-kernel-migration")]
use crate::vm_registries::{
    SelectedSystemProfileConfig, SelectedSystemProfileTarget, SelectedSystemProfileTimestamp,
};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_bif_traits::{BifArgs, ExceptionSpec, NativeCall, NativeOutcome, TermRef};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_bif_traits::{
    TraceMatchSpecTarget, TraceMatchSpecValidationError, TraceMatchSpecValidator,
};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_error::Exception;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_error::{
    YieldingBifContinuation, YieldingBifSeed, YieldingBifStart, YieldingBifStep, YieldingListCell,
    YieldingResumeContext, YieldingResumeFailure, YieldingRootId, YieldingRootSeed,
    YieldingTrace4Request, YieldingTrace4Settlement, YieldingTraceDestination,
};
use dreamvm_process::GcInfoSnapshot;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_process::PreparedNifSend;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_process::ProcessBifContext;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_process::{
    ResidentExceptionFromTraceRecipe, ResidentSendTraceOperation, ResidentSendTraceRecipe,
    ResidentSendTraceTarget, SelectedTraceDeliveredTarget,
};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::MagicPayload;
use dreamvm_term::Pid as DreamPid;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::RegionSetTermRef;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::{ErasedResource, OffHeapTerm, ReprView, ResourceRef, Term};
use dreamvm_trace::flags::{self as trace_flags, TRACE_CALLS, TRACE_SEND};
use dreamvm_trace::message::SystemMonitorSnapshot;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_trace::message::{CallTraceDecision, finish_trace_message};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_trace::registry::TraceSessionHandle;
use dreamvm_trace::registry::{
    CallMemoryFrame, CallTimeFrame, EventTracing, MatchSpecValue, MetaPattern, MetaTracer, MfaKey,
    OnLoadPattern, ProfilePatternState, SESSION_DEFAULT, SessionMap, TraceRegistry,
    monotonic_micros,
};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_trace::registry::{
    SelectedCallTraceRoute, SelectedMessageTraceClass, SelectedMessageTraceRoute,
    SelectedProcTraceRoute, SelectedProcTraceSnapshotRejection, SelectedSessionTracer,
    SelectedTraceDestination, SelectedTraceMatchProgramRef, SelectedTraceSessionHandle,
    SelectedTraceSessionIdentity,
};
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Monotonic session ID allocator
// ---------------------------------------------------------------------------

/// Allocate the next trace session ID (>= 1; 0 is `SESSION_DEFAULT`).
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn next_session_id() -> u64 {
    static COUNTER: AtomicU64 = AtomicU64::new(1);
    COUNTER.fetch_add(1, Ordering::Relaxed)
}

// ---------------------------------------------------------------------------
// Fast-path: count of sessions that have at least one trace pattern set
// ---------------------------------------------------------------------------
//
// These counters are per-VM fields on `VmRegistries`. Schedulers for the same
// VM share them, while independent VMs and isolated test contexts do not.
//
// Accessor helpers read through `trace_vm()` with `Ordering::Relaxed` --
// the same ordering used by the old statics; the semantics are unchanged.
//
// OTP analog: OTP's fast-path uses per-session breakpoint bits on the code
// pointer (`ERTS_PAT_META_FLAGS` in `beam_bp.h`); DREAM uses VM-level
// counters because DREAM does not embed breakpoint bits in the code layout.
// OTP source: `erts/emulator/beam/beam_bp.c` -- `erts_generic_breakpoint`.

/// Notify that a session's call-count patterns gained or lost all active
/// coverage.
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

/// Notify that a session's call-time patterns gained or lost all active
/// coverage.
///
/// Writes through to the current VM's `sessions_with_call_time` counter. The
/// `call_time` analogue of [`call_count_session_delta`].
fn call_time_session_delta(delta: i64) {
    let vm = trace_vm();
    if delta > 0 {
        vm.sessions_with_call_time
            .fetch_add(delta as u64, Ordering::Relaxed);
    } else {
        let _ =
            vm.sessions_with_call_time
                .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |v| {
                    Some(v.saturating_sub((-delta) as u64))
                });
    }
}

/// Notify that a session's call-memory patterns gained or lost all active
/// coverage.
///
/// Writes through to the current VM's `sessions_with_call_memory` counter. The
/// `call_memory` analogue of [`call_time_session_delta`].
fn call_memory_session_delta(delta: i64) {
    let vm = trace_vm();
    if delta > 0 {
        vm.sessions_with_call_memory
            .fetch_add(delta as u64, Ordering::Relaxed);
    } else {
        let _ =
            vm.sessions_with_call_memory
                .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |v| {
                    Some(v.saturating_sub((-delta) as u64))
                });
    }
}

/// Notify that a session's `on_load` pattern was installed (or removed).
///
/// Writes through to the current VM's `sessions_with_on_load` counter, which
/// is what keeps `forget_module_breakpoints` free for a VM that traces nothing:
/// an on-load pattern installs no breakpoint anywhere until a module loads, so
/// none of the other four counters can stand in for it.
fn on_load_session_delta(delta: i64) {
    let vm = trace_vm();
    if delta > 0 {
        vm.sessions_with_on_load
            .fetch_add(delta as u64, Ordering::Relaxed);
    } else {
        let _ = vm
            .sessions_with_on_load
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
///
/// `name` is the session name (an atom in OTP) preserved so
/// `trace:session_info/1` can report the session as `{Name, Index}`.
///
/// # Panics
///
/// Panics if the current VM's `trace` `RwLock` is poisoned, i.e. a prior
/// holder of the write lock panicked while holding it.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn trace_session_allocate(tracer: Option<DreamPid>, name: Option<String>) -> Term {
    let id = next_session_id();
    // Pre-insert an empty registry so the session is visible immediately,
    // seeding the session-level tracer and name. Compute the OTP weak-ref
    // `Index` (the session's 0-based rank among live custom sessions) while we
    // hold the write lock, so the `{Name, Index}` weak ref is consistent with
    // `trace:session_info/1`'s reported index.
    let (index, name_atom, weak_name) = {
        let vm = trace_vm();
        let mut map = vm.trace.write().unwrap();
        // Rank = number of already-live custom sessions with a smaller id.
        let rank = map
            .0
            .keys()
            .filter(|&&k| k != SESSION_DEFAULT && k < id)
            .count() as i64;
        let reg = map.0.entry(id).or_default();
        reg.session_tracer = tracer;
        reg.name = name.clone();
        let weak_name = match &name {
            Some(s) => s.clone(),
            // OTP seeds an unnamed session's weak ref with the placeholder
            // atom `session` (mirrors `SessionMap::session_name`).
            None => "session".to_string(),
        };
        let name_atom = atom_named(&weak_name);
        (rank, name_atom, weak_name)
    };

    // OTP `trace:session_create/3` returns the strong session handle
    // `{session_strong_ref(), session_weak_ref()}` -- a 2-tuple of
    // `{reference(), {Name, Index}}` (`kernel/src/trace.erl` `-type session()`).
    // pure-BEAM consumers (`dbg`, `:recon`, `trace:process/4`,
    // `trace:function/4`) pattern-match and pass this tuple opaquely; they never
    // inspect the strong ref's type. DREAM carries the internal session id in a
    // `TraceSessionHandle` resource in the strong-ref slot so the id round-trips
    // through `session_id_from_term` without a side table. The outer tuple and
    // weak half have the shape expected by `trace`, `dbg`, and related tools.
    let handle = Arc::new(TraceSessionHandle {
        id,
        name: weak_name,
        weak_id: index as u64,
    });
    let erased: Arc<dyn ErasedResource> = handle;
    let res = ResourceRef::from_erased(erased, std::any::type_name::<TraceSessionHandle>());
    let strong_ref = Term::resource(res);
    let weak_ref = Term::tuple(vec![name_atom, Term::int(index)]);
    Term::tuple(vec![strong_ref, weak_ref])
}

/// Destroy a session by removing its entry from the current VM's `SessionMap`.
///
/// Extracts the session ID from the `TraceSessionHandle` resource carried
/// inside `session_term`. A malformed handle raises `badarg`; a well-formed
/// strong handle for an already-destroyed session returns `false`.
///
/// Called by `erts_internal:trace_session_destroy/1`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn trace_session_destroy(session_term: &Term) -> Result<bool, Exception> {
    let id = session_id_from_term(session_term).ok_or_else(Exception::badarg_no_interner)?;
    let vm = trace_vm();
    let mut map = vm.trace.write().unwrap();
    let removed = map.destroy(id);
    let was_active = removed.is_some();

    // The four atomics count sessions, not individual MFAs. Pattern updates
    // maintain their 0->1 and 1->0 transitions while a session is live;
    // destroying the whole registry must retire the final 1 as well. Leaving
    // these set does not expose another VM's trace data, but it permanently
    // defeats the VM's no-tracing fast paths after short-lived profiler or
    // trace sessions are destroyed.
    if let Some(registry) = removed {
        if registry
            .patterns
            .values()
            .chain(registry.local_patterns.values())
            .any(|value| !matches!(value, MatchSpecValue::Disable))
        {
            decrement_session_counter(&vm.sessions_with_patterns);
        }
        if profile_patterns_have_active(&registry.call_count_patterns) {
            decrement_session_counter(&vm.sessions_with_call_count);
        }
        if profile_patterns_have_active(&registry.call_time_patterns) {
            decrement_session_counter(&vm.sessions_with_call_time);
        }
        if profile_patterns_have_active(&registry.call_memory_patterns) {
            decrement_session_counter(&vm.sessions_with_call_memory);
        }
    }
    let feature_mask = map.0.values().fold(0, |mask, session| {
        mask | system_monitor_snapshot_mask(&session.system_monitor)
    });
    vm.system_monitor_features
        .store(feature_mask, Ordering::Relaxed);
    // Keep destruction and counter retirement in the same critical section.
    // Pattern updates maintain these counters while holding this lock too; if
    // we released it first, a racing update could increment before this path
    // decremented and leave an active session hidden behind a zero fast path.
    drop(map);
    Ok(was_active)
}

/// Retire one selected session after its final magic-reference owner drops or
/// an explicit destroy succeeds. The registry entry is the only authority for
/// trace patterns, monitor limits, and the derived fast-path counters.
#[cfg(feature = "term-heap-kernel-migration")]
pub fn retire_selected_trace_session_on(vm: &crate::vm_registries::VmRegistries, id: u64) -> bool {
    let mut sessions = vm.trace.write().unwrap();
    let Some(registry) = retire_selected_trace_session_locked(vm, &mut sessions, id) else {
        return false;
    };
    drop(sessions);
    drop(registry);
    true
}

#[cfg(feature = "term-heap-kernel-migration")]
fn retire_selected_trace_session_locked(
    vm: &crate::vm_registries::VmRegistries,
    sessions: &mut SessionMap,
    id: u64,
) -> Option<TraceRegistry> {
    let registry = sessions.destroy(id)?;
    // Retiring a session invalidates every route that may have snapshotted its
    // tracer or pattern before the code-barrier-equivalent publication cut.
    let generation = vm.selected_trace_pattern_generation.load(Ordering::Relaxed);
    vm.selected_trace_pattern_generation.store(
        generation
            .checked_add(1)
            .expect("selected trace-pattern generation exhausted"),
        Ordering::Release,
    );
    if registry
        .patterns
        .values()
        .chain(registry.local_patterns.values())
        .any(|value| !matches!(value, MatchSpecValue::Disable))
    {
        decrement_session_counter(&vm.sessions_with_patterns);
    }
    if profile_patterns_have_active(&registry.call_count_patterns) {
        decrement_session_counter(&vm.sessions_with_call_count);
    }
    if profile_patterns_have_active(&registry.call_time_patterns) {
        decrement_session_counter(&vm.sessions_with_call_time);
    }
    if profile_patterns_have_active(&registry.call_memory_patterns) {
        decrement_session_counter(&vm.sessions_with_call_memory);
    }
    vm.system_monitor_features.store(
        sessions.0.values().fold(0, |mask, session| {
            mask | system_monitor_snapshot_mask(&session.system_monitor)
        }),
        Ordering::Relaxed,
    );
    Some(registry)
}

/// Drain final-handle cleanup after leaving any term destructor or trace lock.
/// Each invocation is bounded so a process cannot monopolize a scheduler slot.
#[cfg(feature = "term-heap-kernel-migration")]
pub fn drain_selected_trace_session_retirements_on(
    vm: &crate::vm_registries::VmRegistries,
    limit: usize,
) -> usize {
    let mut retired = 0;
    while retired < limit {
        let Some(id) = vm.pop_selected_trace_session_retirement() else {
            break;
        };
        retire_selected_trace_session_on(vm, id);
        retired += 1;
    }
    retired
}

#[cfg(all(test, not(feature = "term-heap-kernel-migration")))]
fn trace_session_free(session_term: &Term) -> bool {
    trace_session_destroy(session_term).unwrap_or(false)
}

fn decrement_session_counter(counter: &AtomicU64) {
    let _ = counter.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |value| {
        Some(value.saturating_sub(1))
    });
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone)]
enum SelectedSessionArgument {
    Strong { id: u64, name: Atom, weak_id: u64 },
    Weak { name: Atom, weak_id: u64 },
}

#[cfg(feature = "term-heap-kernel-migration")]
enum SelectedMonitorSessionSpecifier {
    Legacy,
    Custom(SelectedSessionArgument),
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_monitor_session_specifier(
    term: TermRef<'_>,
) -> Result<Option<SelectedMonitorSessionSpecifier>, dreamvm_term::RegionSetTermProjectionRejection>
{
    if let Some(atom) = term.as_atom()? {
        return Ok((atom.as_str() == "legacy").then_some(SelectedMonitorSessionSpecifier::Legacy));
    }
    Ok(term
        .with_joined(selected_session_argument)?
        .map(SelectedMonitorSessionSpecifier::Custom))
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_live_monitor_session(
    sessions: &SessionMap,
    specifier: SelectedMonitorSessionSpecifier,
) -> Option<(u64, Option<Arc<SelectedTraceSessionHandle>>)> {
    match specifier {
        SelectedMonitorSessionSpecifier::Legacy => Some((SESSION_DEFAULT, None)),
        SelectedMonitorSessionSpecifier::Custom(SelectedSessionArgument::Strong {
            id,
            name,
            weak_id,
        }) => {
            let handle = sessions.selected_session_handle(id)?;
            (handle.identity().name() == &name && handle.identity().weak_id() == weak_id)
                .then_some((id, Some(handle)))
        }
        SelectedMonitorSessionSpecifier::Custom(SelectedSessionArgument::Weak {
            name,
            weak_id,
        }) => {
            let id = sessions.selected_weak_session_id(&name, weak_id)?;
            Some((id, Some(sessions.selected_session_handle(id)?)))
        }
    }
}

/// Resolve the exact live custom session named by either OTP handle form.
///
/// The returned strong owner freezes its lifetime until the selected caller
/// has reserved and published the operation, while the registry retains only
/// a weak association after the call releases it.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub fn resolve_selected_trace_session(
    vm: &crate::vm_registries::VmRegistries,
    term: TermRef<'_>,
) -> Result<Option<Arc<SelectedTraceSessionHandle>>, dreamvm_term::RegionSetTermProjectionRejection>
{
    term.with_joined(|joined| resolve_selected_trace_session_region(vm, joined))
}

/// Resolve one selected trace session from an interpreter-owned lexical view.
///
/// The BIF facade and interpreter both enter the same exact handle parser.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub fn resolve_selected_trace_session_region(
    vm: &crate::vm_registries::VmRegistries,
    term: &RegionSetTermRef<'_>,
) -> Result<Option<Arc<SelectedTraceSessionHandle>>, dreamvm_term::RegionSetTermProjectionRejection>
{
    let Some(argument) = selected_session_argument(term)? else {
        return Ok(None);
    };
    let sessions = vm
        .trace
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    Ok(
        selected_live_monitor_session(&sessions, SelectedMonitorSessionSpecifier::Custom(argument))
            .and_then(|(_, handle)| handle),
    )
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_session_weak_parts(
    term: &RegionSetTermRef<'_>,
) -> Result<Option<(Atom, u64)>, dreamvm_term::RegionSetTermProjectionRejection> {
    if term.tuple_arity()? != Some(2) {
        return Ok(None);
    }
    let name = match term.with_tuple_element(0, |child| child.as_atom())? {
        Some(Ok(Some(name))) => name,
        Some(Err(error)) => return Err(error),
        _ => return Ok(None),
    };
    let weak_id = match term.with_tuple_element(1, |child| child.as_small())? {
        Some(Some(value)) if value >= 0 => value as u64,
        _ => return Ok(None),
    };
    Ok(Some((name, weak_id)))
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_session_argument(
    term: &RegionSetTermRef<'_>,
) -> Result<Option<SelectedSessionArgument>, dreamvm_term::RegionSetTermProjectionRejection> {
    if term.tuple_arity()? != Some(2) {
        return Ok(None);
    }
    let weak = match term.with_tuple_element(1, |child| selected_session_weak_parts(&child))? {
        Some(Ok(Some(weak))) => weak,
        Some(Err(error)) => return Err(error),
        _ => {
            return Ok(selected_session_weak_parts(term)?
                .map(|(name, weak_id)| SelectedSessionArgument::Weak { name, weak_id }));
        }
    };
    let strong = match term.with_tuple_element(0, |first| {
        first.with_magic_ref(|identity, payload| {
            payload
                .downcast_ref::<SelectedTraceSessionHandle>()
                .and_then(|handle| {
                    (identity == handle.reference_identity()
                        && handle.identity().name() == &weak.0
                        && handle.identity().weak_id() == weak.1)
                        .then_some(handle.identity().id())
                })
        })
    })? {
        Some(Ok(Some(Some(id)))) => Some(id),
        Some(Err(error)) => return Err(error),
        _ => None,
    };
    Ok(strong.map(|id| SelectedSessionArgument::Strong {
        id,
        name: weak.0,
        weak_id: weak.1,
    }))
}

#[cfg(feature = "term-heap-kernel-migration")]
enum SelectedTraceSessionTracerSeed {
    Undefined,
    Pid(DreamPid),
    Port(dreamvm_term::Port),
    Module(Atom),
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedTraceSessionCreateSeed {
    vm: Arc<crate::vm_registries::VmRegistries>,
    identity: SelectedTraceSessionIdentity,
    reference: dreamvm_term::Ref,
    name: String,
    tracer: SelectedTraceSessionTracerSeed,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifSeed for SelectedTraceSessionCreateSeed {
    fn root_seed_count(&self) -> usize {
        usize::from(matches!(
            &self.tracer,
            SelectedTraceSessionTracerSeed::Module(_)
        ))
    }

    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        (index == 0 && matches!(&self.tracer, SelectedTraceSessionTracerSeed::Module(_)))
            .then_some(YieldingRootSeed::Argument(1))
    }

    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        map_snapshots: &[dreamvm_error::YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        if !map_snapshots.is_empty() || roots.len() != self.root_seed_count() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        let (tracer, tracer_root, module) = match self.tracer {
            SelectedTraceSessionTracerSeed::Undefined => {
                (Some(SelectedSessionTracer::Undefined), None, None)
            }
            SelectedTraceSessionTracerSeed::Pid(pid) => {
                (Some(SelectedSessionTracer::Pid(pid)), None, None)
            }
            SelectedTraceSessionTracerSeed::Port(port) => {
                (Some(SelectedSessionTracer::Port(port)), None, None)
            }
            SelectedTraceSessionTracerSeed::Module(module) => (None, Some(roots[0]), Some(module)),
        };
        Ok(Box::new(SelectedTraceSessionCreate {
            vm: self.vm,
            identity: self.identity,
            reference: self.reference,
            name: Some(self.name),
            tracer,
            tracer_root,
            state_root: None,
            module,
            handle: None,
        }))
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedTraceSessionCreate {
    vm: Arc<crate::vm_registries::VmRegistries>,
    identity: SelectedTraceSessionIdentity,
    reference: dreamvm_term::Ref,
    name: Option<String>,
    tracer: Option<SelectedSessionTracer>,
    tracer_root: Option<YieldingRootId>,
    state_root: Option<YieldingRootId>,
    module: Option<Atom>,
    handle: Option<Arc<SelectedTraceSessionHandle>>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifContinuation for SelectedTraceSessionCreate {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        if let Some(tracer_root) = self.tracer_root {
            if self.state_root.is_none() {
                match context.retain_tuple_element(tracer_root, 1) {
                    Ok(root) => self.state_root = Some(root),
                    Err(YieldingResumeFailure::Allocation) => {
                        return Ok(YieldingBifStep::Yielded { reductions: 1 });
                    }
                    Err(error) => return Err(error),
                }
            }
            let state_root = self.state_root.ok_or(YieldingResumeFailure::InvalidRoot)?;
            let mut state = match context.take_owned_roots(&[state_root]) {
                Ok(state) => state,
                Err(
                    YieldingResumeFailure::Allocation
                    | YieldingResumeFailure::Build
                    | YieldingResumeFailure::RootInventory,
                ) => return Ok(YieldingBifStep::Yielded { reductions: 1 }),
                Err(error) => return Err(error),
            };
            self.state_root = None;
            context.release_root(tracer_root)?;
            self.tracer_root = None;
            let state = state.pop().ok_or(YieldingResumeFailure::BackendInvariant)?;
            let module = self
                .module
                .take()
                .ok_or(YieldingResumeFailure::BackendInvariant)?;
            self.tracer = Some(SelectedSessionTracer::Module { module, state });
        }
        if self.handle.is_none() {
            let reservation = match self.vm.reserve_selected_trace_session_retirement() {
                Ok(reservation) => reservation,
                Err(()) => return Ok(YieldingBifStep::Yielded { reductions: 1 }),
            };
            let tracer = self
                .tracer
                .take()
                .ok_or(YieldingResumeFailure::BackendInvariant)?;
            self.handle = Some(SelectedTraceSessionHandle::new(
                self.identity.clone(),
                self.reference.clone(),
                tracer,
                move |id| reservation.enqueue(id),
            ));
        }
        let handle = self
            .handle
            .as_ref()
            .ok_or(YieldingResumeFailure::BackendInvariant)?;
        let mut sessions = self
            .vm
            .trace
            .write()
            .map_err(|_| YieldingResumeFailure::BackendInvariant)?;
        if sessions.0.try_reserve(1).is_err() {
            return Ok(YieldingBifStep::Yielded { reductions: 1 });
        }
        let reference = self.reference.clone();
        let name = self.identity.name().clone();
        let weak_id =
            i64::try_from(self.identity.weak_id()).map_err(|_| YieldingResumeFailure::Build)?;
        let payload = MagicPayload::new(Arc::clone(handle));
        let plan = dreamvm_term::PreparedTermBuildPlan::build(0, move |builder, roots| {
            debug_assert!(roots.is_empty());
            let strong = builder.magic_reference(reference, payload)?;
            let name = builder.atom(name)?;
            let weak_id = builder.small(weak_id)?;
            let weak = builder.tuple(&[name, weak_id])?;
            let result = builder.tuple(&[strong, weak])?;
            builder.select_result(result)
        });
        let plan = match plan {
            Ok(plan) => plan,
            Err(dreamvm_term::RegionSetTermBuildRejection::Allocation) => {
                return Ok(YieldingBifStep::Yielded { reductions: 1 });
            }
            Err(_) => return Err(YieldingResumeFailure::Build),
        };
        match context.return_prepared_term_plan(plan) {
            Ok(()) => {}
            Err(
                YieldingResumeFailure::Allocation
                | YieldingResumeFailure::Build
                | YieldingResumeFailure::RootInventory,
            ) => return Ok(YieldingBifStep::Yielded { reductions: 1 }),
            Err(error) => return Err(error),
        }
        let mut registry = TraceRegistry::default();
        registry.name = self.name.take();
        registry.selected_session_handle = Some(Arc::downgrade(handle));
        if let SelectedSessionTracer::Pid(pid) = handle.tracer() {
            registry.session_tracer = Some(pid.clone());
        }
        sessions.0.insert(self.identity.id(), registry);
        handle.arm_after_publish();
        drop(sessions);
        self.handle.take();
        Ok(YieldingBifStep::Complete { reductions: 1 })
    }
}

/// Selected strong trace-session producer. The custom session is invisible
/// until the destination owns its OTP-shaped magic-reference return.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "erts_internal",
    name = "trace_session_create",
    arity = 3,
    cost = 1
)]
pub fn bif_erts_internal_trace_session_create_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let name = match args.with_term_ref(0, |value| value.as_atom()) {
        Ok(Ok(Some(name))) => name,
        Ok(Ok(None)) => return selected_monitor_raise(call, ExceptionSpec::Badarg),
        Ok(Err(error)) => return selected_monitor_raise(call, selected_monitor_projection(error)),
        Err(_) => return selected_monitor_raise(call, ExceptionSpec::RustPanic),
    };
    let opts_nil = match args.with_term_ref(2, |value| value.class()) {
        Ok(Ok(class)) => class == dreamvm_term::LexicalTermClass::Nil,
        Ok(Err(error)) => return selected_monitor_raise(call, selected_monitor_projection(error)),
        Err(_) => return selected_monitor_raise(call, ExceptionSpec::RustPanic),
    };
    if !opts_nil {
        return selected_monitor_raise(call, ExceptionSpec::Badarg);
    }
    let vm = trace_vm();
    let tracer = match args.with_term_ref(1, |value| {
        if let Some(atom) = value.as_atom()? {
            return Ok(
                (atom.as_str() == "undefined").then_some(SelectedTraceSessionTracerSeed::Undefined)
            );
        }
        if let Some(pid) = value.with_pid(Clone::clone)? {
            return Ok(Some(SelectedTraceSessionTracerSeed::Pid(pid)));
        }
        if let Some(port) = value.as_port()? {
            return Ok(Some(SelectedTraceSessionTracerSeed::Port(port)));
        }
        if value.tuple_arity()? == Some(2) {
            let module = match value.with_tuple_element(0, |child| child.as_atom())? {
                Some(Ok(module)) => module,
                Some(Err(error)) => return Err(error),
                None => None,
            };
            return Ok(module.map(SelectedTraceSessionTracerSeed::Module));
        }
        Ok(None)
    }) {
        Ok(Ok(Some(tracer))) => tracer,
        Ok(Ok(None)) => return selected_monitor_raise(call, ExceptionSpec::Badarg),
        Ok(Err(error)) => return selected_monitor_raise(call, selected_monitor_projection(error)),
        Err(_) => return selected_monitor_raise(call, ExceptionSpec::RustPanic),
    };
    let internal = match &tracer {
        SelectedTraceSessionTracerSeed::Undefined => true,
        SelectedTraceSessionTracerSeed::Pid(pid) => vm.accepts_selected_trace_pid(pid),
        SelectedTraceSessionTracerSeed::Port(port) => vm.accepts_selected_trace_port(port),
        // The built-in erl_tracer NIF is always registered by OTP. Other
        // modules require a selected tracer-NIF registration lookup.
        SelectedTraceSessionTracerSeed::Module(module) => module.as_str() == "erl_tracer",
    };
    if !internal {
        return selected_monitor_raise(call, ExceptionSpec::Badarg);
    }
    let identity = match SelectedTraceSessionIdentity::mint(name) {
        Ok(identity) => identity,
        Err(_) => return selected_monitor_raise(call, ExceptionSpec::SystemLimit),
    };
    let mut name = String::new();
    if name
        .try_reserve_exact(identity.name().as_str().len())
        .is_err()
    {
        return selected_monitor_raise(call, ExceptionSpec::SystemLimit);
    }
    name.push_str(identity.name().as_str());
    let reference = vm.mint_magic_ref();
    NativeOutcome::YieldingBifStart(YieldingBifStart::new(SelectedTraceSessionCreateSeed {
        vm,
        identity,
        reference,
        name,
        tracer,
    }))
}

/// Selected explicit destroy. The accepted boolean is installed before the
/// registry entry and its derived event hints are retired.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "erts_internal",
    name = "trace_session_destroy",
    arity = 1,
    cost = 1
)]
pub fn bif_erts_internal_trace_session_destroy_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let argument = match args.with_term_ref(0, |term| term.with_joined(selected_session_argument)) {
        Ok(Ok(Some(argument))) => argument,
        Ok(Ok(None)) => return selected_monitor_raise(call, ExceptionSpec::BadOption),
        Ok(Err(error)) => return selected_monitor_raise(call, selected_monitor_projection(error)),
        Err(_) => return selected_monitor_raise(call, ExceptionSpec::RustPanic),
    };
    let vm = trace_vm();
    let mut sessions = vm.trace.write().unwrap();
    let id = match argument {
        SelectedSessionArgument::Strong { id, name, weak_id } => {
            if let Some(handle) = sessions.selected_session_handle(id)
                && (handle.identity().name() != &name || handle.identity().weak_id() != weak_id)
            {
                drop(sessions);
                return selected_monitor_raise(call, ExceptionSpec::BadOption);
            }
            id
        }
        SelectedSessionArgument::Weak { name, weak_id } => {
            let Some(id) = sessions.selected_weak_session_id(&name, weak_id) else {
                drop(sessions);
                return selected_monitor_raise(call, ExceptionSpec::BadOption);
            };
            id
        }
    };
    let active = sessions.selected_session_handle(id).is_some();
    let outcome = match call.return_bool(args, active) {
        Ok(outcome) => outcome,
        Err(dreamvm_bif_traits::NativeCallInstallRejection::Allocation) => {
            drop(sessions);
            return selected_monitor_raise(call, ExceptionSpec::SystemLimit);
        }
        Err(_) => {
            drop(sessions);
            return selected_monitor_raise(call, ExceptionSpec::RustPanic);
        }
    };
    let removed = if active {
        retire_selected_trace_session_locked(&vm, &mut sessions, id)
    } else {
        None
    };
    drop(sessions);
    drop(removed);
    outcome
}

/// Extract the session ID from an Erlang session handle term.
///
/// Accepts the OTP `session()` shapes (`kernel/src/trace.erl` `-type
/// session()`):
///   - The strong handle `{StrongRef, {Name, Index}}` returned by
///     `trace:session_create/3` -- the id lives in the `TraceSessionHandle`
///     resource carried in the strong-ref slot (element 0).
///   - The bare weak ref `{Name, Index}` (`session_weak_ref()`) -- the id is
///     recovered from the live session with that name and index.
///
/// Returns `None` for any other term (including a `nil()` placeholder used by
/// the legacy default-session path stubs).
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn session_id_from_term(term: &Term) -> Option<u64> {
    match term.view() {
        ReprView::Tuple(elems) => match elems.len() {
            // Strong handle `{StrongRef, WeakRef}`: both halves must describe
            // the same session. OTP rejects a bare strong resource or a tuple
            // whose weak identity was replaced.
            2 if matches!(elems[0].view(), ReprView::Resource(_)) => {
                let ReprView::Resource(resource) = elems[0].view() else {
                    return None;
                };
                let handle = resource
                    .as_erased_any()
                    .downcast_ref::<TraceSessionHandle>()?;
                let ReprView::Tuple(weak) = elems[1].view() else {
                    return None;
                };
                if weak.len() != 2 {
                    return None;
                }
                match (weak[0].view(), weak[1].view()) {
                    (ReprView::Atom(name), ReprView::Int(index))
                        if index >= 0
                            && name.atom().as_str() == handle.name
                            && index as u64 == handle.weak_id =>
                    {
                        Some(handle.id)
                    }
                    _ => None,
                }
            }
            // Weak ref `{Name, Index}`: resolve both fields against a live
            // custom session.
            2 => match (elems[0].view(), elems[1].view()) {
                (ReprView::Atom(name), ReprView::Int(index)) if index >= 0 => {
                    session_id_for_weak_ref(name.atom().as_str(), index as u64)
                }
                _ => None,
            },
            _ => None,
        },
        _ => None,
    }
}

/// Resolve a live custom trace session or raise `badarg`.
///
/// Session-scoped BIFs use this after decoding the handle. Keeping the live
/// check at the boundary prevents a destroyed strong handle from recreating
/// its `SessionMap` entry through a later write.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn live_session_id_from_term(term: &Term) -> Result<u64, Exception> {
    let id = session_id_from_term(term).ok_or_else(Exception::badarg_no_interner)?;
    let vm = trace_vm();
    let is_live = vm.trace.read().unwrap().get(id).is_some();
    if is_live {
        Ok(id)
    } else {
        Err(Exception::badarg_no_interner())
    }
}

/// Resolve a weak session reference against the current live session set.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn session_id_for_weak_ref(name: &str, index: u64) -> Option<u64> {
    let vm = trace_vm();
    let map = vm.trace.read().unwrap();
    let mut ids: Vec<u64> = map
        .0
        .keys()
        .copied()
        .filter(|&k| k != SESSION_DEFAULT)
        .collect();
    ids.sort_unstable();
    let id = ids.get(index as usize).copied()?;
    let registry = map.get(id)?;
    let actual_name = registry.name.as_deref().unwrap_or("session");
    (actual_name == name).then_some(id)
}

/// Access the trace registry for the VM installed on this scheduler slot.
///
/// Standalone BIF harnesses that do not construct a scheduler use the
/// compatibility registry documented by `VmRegistries::current_or_fallback`.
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
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn atom_named(s: &str) -> Term {
    Term::atom(Atom::from_utf8(s.as_bytes()).expect("static atom"))
}

#[inline]
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn atom_undefined() -> Term {
    atom_named("undefined")
}

#[inline]
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn term_nil() -> Term {
    Term::nil()
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn local_pid_key(
    pid: &DreamPid,
    table: &dreamvm_process::ResidentOps<'_>,
) -> Result<DreamPid, Exception> {
    pid.local_parts(table.identity_domain())
        .ok_or_else(Exception::badarg_no_interner)?;
    Ok(pid.clone())
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn live_local_pid(
    table: &dreamvm_process::ResidentOps<'_>,
    pid: &DreamPid,
) -> Result<DreamPid, Exception> {
    table
        .resident_pid(pid)
        .ok_or_else(Exception::badarg_no_interner)
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn pid_term(table: &dreamvm_process::ResidentOps<'_>, pid: &DreamPid) -> Term {
    Term::pid(table.resident_pid(pid).unwrap_or_else(|| pid.clone()))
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
/// `cpu_timestamp` is not supported: it is not decoded into a TS bit, so
/// requesting it leaves events in the plain `{trace, ...}` form (the loud
/// `notsup` stance, not a silent NOW-timestamp substitution).
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn parse_flag_list(flag_list: &Term) -> Result<ParsedTraceFlags, Exception> {
    let mut flags: u32 = 0;
    let mut tracer: Option<DreamPid> = None;
    let mut port_tracer: Option<dreamvm_term::Port> = None;
    let mut module_tracer: Option<(Atom, Term)> = None;

    let mut cur = flag_list.clone();
    loop {
        match cur.view() {
            ReprView::Nil => break,
            ReprView::Cons(cell_h, cell_t) => {
                let head = &cell_h;
                let tail = cell_t.clone();
                match head.view() {
                    // `{tracer, Pid}` / `{tracer, Port}` option. OTP accepts
                    // ONLY the `{tracer, _}` 2-tuple in a flag list; any other
                    // 2-tuple raises `badarg` (`erts_trace_flags`,
                    // `erl_bif_trace.c`).
                    ReprView::Tuple(elems) if elems.len() == 2 => {
                        let is_tracer = matches!(
                            elems[0].view(),
                            ReprView::Atom(a) if a.atom().as_str() == "tracer"
                        );
                        if !is_tracer {
                            return Err(Exception::badarg_no_interner());
                        }
                        match elems[1].view() {
                            ReprView::Pid(p) => {
                                tracer = Some(p.clone());
                            }
                            // A port tracer: `dbg:trace_port(ip, ...)`
                            // installs an IP-tracer port as the tracer. OTP
                            // accepts `is_internal_port(tracer)` in the
                            // tracer-validation path (`erl_bif_trace.c`).
                            ReprView::Port(p) => {
                                port_tracer = Some(p.clone());
                            }
                            _ => return Err(Exception::badarg_no_interner()),
                        }
                    }
                    // `{tracer, Module, State}` -- a custom `erl_tracer` MODULE
                    // as the trace target. OTP accepts this 3-tuple in the flag
                    // list (`erts_trace_flags` / `erts_get_tracer_from_state`,
                    // `erl_bif_trace.c`): element 1 is the tracer module (an
                    // atom implementing the `erl_tracer` behaviour), element 2
                    // is the immutable `TracerState` passed to every callback.
                    // Any other 3-tuple raises `badarg`.
                    ReprView::Tuple(elems) if elems.len() == 3 => {
                        let is_tracer = matches!(
                            elems[0].view(),
                            ReprView::Atom(a) if a.atom().as_str() == "tracer"
                        );
                        let module = match elems[1].view() {
                            ReprView::Atom(a) if is_tracer => a.atom(),
                            _ => return Err(Exception::badarg_no_interner()),
                        };
                        module_tracer = Some((module.clone(), elems[2].clone()));
                    }
                    // Atom flag (includes the timestamp-type atoms, which
                    // `flag_from_atom` maps to the TRACE_TS_* bits). An atom
                    // outside OTP's accepted set raises `badarg`, atomically:
                    // OTP's `erts_trace_flags` scans the whole list before
                    // applying anything, so a single bad atom leaves the
                    // tracee's flags untouched (`erl_bif_trace.c`).
                    ReprView::Atom(a) => match trace_flags::flag_from_atom(a.atom().as_str()) {
                        Some(f) => flags |= f,
                        None => return Err(Exception::badarg_no_interner()),
                    },
                    // Anything else in the flag list (integers, non-2-tuples,
                    // ...) is a malformed flag entry: OTP raises `badarg`.
                    _ => return Err(Exception::badarg_no_interner()),
                }
                cur = tail;
            }
            _ => return Err(Exception::badarg_no_interner()),
        }
    }

    Ok(ParsedTraceFlags {
        flags,
        tracer,
        port_tracer,
        module_tracer,
    })
}

/// The parsed result of a `erlang:trace/3` flag list.
///
/// `tracer` and `port_tracer` are mutually-exclusive tracer destinations: a
/// `{tracer, Pid}` populates `tracer`; a `{tracer, Port}` (an IP-tracer port)
/// populates `port_tracer`. At most one of the two is `Some` for a well-formed
/// flag list; when both are absent the caller defaults to the calling process
/// as tracer (OTP's "no tracer -> caller" rule).
///
/// The timestamp-type bits ride inside `flags` (OTP's `erl_trace.h:32-43`
/// layout); the trace-emit path derives the timestamp form via
/// `trace_flags::ts_type(flags)`, so no separate `has_timestamp` field is kept.
#[cfg(not(feature = "term-heap-kernel-migration"))]
struct ParsedTraceFlags {
    flags: u32,
    tracer: Option<DreamPid>,
    port_tracer: Option<dreamvm_term::Port>,
    /// A `{tracer, Module, State}` custom `erl_tracer` module target: the
    /// behaviour module and its immutable `TracerState`. Mutually exclusive
    /// with `tracer` / `port_tracer` in a well-formed flag list.
    module_tracer: Option<(Atom, Term)>,
}

/// One selected trace-pattern publication value.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub enum SelectedTracePatternPublication {
    /// Install an unconditional breakpoint.
    Enable,
    /// Install the exact immutable program compiled from the caller's source.
    Program(SelectedTraceMatchProgramRef),
    /// Install a narrow exclusion tombstone.
    Disable,
}

/// A selected trace publication raced a newer registry generation.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub struct SelectedTracePatternPublicationConflict {
    /// Unpublished value returned intact to the caller.
    pub publication: SelectedTracePatternPublication,
    /// Current provider generation for an explicit retry.
    pub current_generation: u64,
    /// The custom session was destroyed before this publication.
    pub missing_session: bool,
}

/// Observe the current selected trace-pattern generation.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
#[must_use]
pub fn selected_trace_pattern_generation(vm: &crate::vm_registries::VmRegistries) -> u64 {
    vm.selected_trace_pattern_generation.load(Ordering::Acquire)
}

/// Publish one selected call pattern against an explicit VM.
///
/// The caller must have decoded the subject and compiled any source under its
/// lexical scheduler authority. This lower provider retains only the exact
/// immutable program owner and portable MFA identity.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub fn publish_selected_call_pattern(
    vm: &crate::vm_registries::VmRegistries,
    session_id: u64,
    key: MfaKey,
    local: bool,
    publication: SelectedTracePatternPublication,
) -> bool {
    let expected = selected_trace_pattern_generation(vm);
    publish_selected_call_pattern_if_generation(vm, expected, session_id, key, local, publication)
        .is_ok()
}

/// Replace one selected call pattern at an exact VM generation.
///
/// A conflict returns the unpublished value intact. Registry mutation, the
/// derived fast-path transition, and the generation advance share the write
/// lock, so a reader cannot pair a new pattern with old derived authority.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub fn publish_selected_call_pattern_if_generation(
    vm: &crate::vm_registries::VmRegistries,
    expected_generation: u64,
    session_id: u64,
    key: MfaKey,
    local: bool,
    publication: SelectedTracePatternPublication,
) -> Result<u64, SelectedTracePatternPublicationConflict> {
    let mut sessions = vm
        .trace
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let current_generation = vm.selected_trace_pattern_generation.load(Ordering::Relaxed);
    if session_id != SESSION_DEFAULT && sessions.get(session_id).is_none() {
        return Err(SelectedTracePatternPublicationConflict {
            publication,
            current_generation,
            missing_session: true,
        });
    }
    if current_generation != expected_generation {
        return Err(SelectedTracePatternPublicationConflict {
            publication,
            current_generation,
            missing_session: false,
        });
    }
    let registry = sessions.get_or_default_mut(session_id);
    let was_active = registry
        .patterns
        .values()
        .chain(registry.local_patterns.values())
        .any(|value| !matches!(value, MatchSpecValue::Disable));
    let value = match publication {
        SelectedTracePatternPublication::Enable => MatchSpecValue::Enable,
        SelectedTracePatternPublication::Program(program) => MatchSpecValue::MatchSpec(program),
        SelectedTracePatternPublication::Disable => MatchSpecValue::Disable,
    };
    let surface = if local {
        &mut registry.local_patterns
    } else {
        &mut registry.patterns
    };
    surface.insert(key, value);
    let is_active = registry
        .patterns
        .values()
        .chain(registry.local_patterns.values())
        .any(|value| !matches!(value, MatchSpecValue::Disable));
    match (was_active, is_active) {
        (false, true) => {
            vm.sessions_with_patterns.fetch_add(1, Ordering::Relaxed);
        }
        (true, false) => {
            let _ = vm.sessions_with_patterns.fetch_update(
                Ordering::Relaxed,
                Ordering::Relaxed,
                |value| Some(value.saturating_sub(1)),
            );
        }
        _ => {}
    }
    let next_generation = current_generation
        .checked_add(1)
        .expect("selected trace-pattern generation exhausted");
    vm.selected_trace_pattern_generation
        .store(next_generation, Ordering::Release);
    drop(sessions);
    Ok(next_generation)
}

/// Replace one selected message-event pattern at an exact VM generation.
///
/// The unpublished program returns intact on a conflict so a same-IP caller
/// can retry without detaching or compiling its source again.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub fn publish_selected_message_pattern_if_generation(
    vm: &crate::vm_registries::VmRegistries,
    expected_generation: u64,
    session_id: u64,
    class: SelectedMessageTraceClass,
    publication: SelectedTracePatternPublication,
) -> Result<u64, SelectedTracePatternPublicationConflict> {
    let mut sessions = vm
        .trace
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let current_generation = vm.selected_trace_pattern_generation.load(Ordering::Relaxed);
    if session_id != SESSION_DEFAULT && sessions.get(session_id).is_none() {
        return Err(SelectedTracePatternPublicationConflict {
            publication,
            current_generation,
            missing_session: true,
        });
    }
    if current_generation != expected_generation {
        return Err(SelectedTracePatternPublicationConflict {
            publication,
            current_generation,
            missing_session: false,
        });
    }
    let (on, program) = match publication {
        SelectedTracePatternPublication::Enable => (true, None),
        SelectedTracePatternPublication::Program(program) => (true, Some(program)),
        SelectedTracePatternPublication::Disable => (false, None),
    };
    sessions.publish_selected_message_pattern(session_id, class, on, program);
    let next_generation = current_generation
        .checked_add(1)
        .expect("selected trace-pattern generation exhausted");
    vm.selected_trace_pattern_generation
        .store(next_generation, Ordering::Release);
    drop(sessions);
    Ok(next_generation)
}

/// Snapshot selected call routes without retaining the VM registry lock.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub fn snapshot_selected_call_routes(
    vm: &crate::vm_registries::VmRegistries,
    tracee: &DreamPid,
    module: &str,
    function: &str,
    arity: u32,
) -> Vec<SelectedCallTraceRoute> {
    let sessions = vm
        .trace
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let generation = selected_trace_pattern_generation(vm);
    let mut routes = sessions.selected_call_routes(tracee, module, function, arity);
    for route in &mut routes {
        route.generation = generation;
    }
    routes
}

/// Snapshot selected message-event routes without retaining the VM lock.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub fn snapshot_selected_message_routes(
    vm: &crate::vm_registries::VmRegistries,
    tracee: &DreamPid,
    class: SelectedMessageTraceClass,
) -> Result<Vec<SelectedMessageTraceRoute>, std::collections::TryReserveError> {
    let generation = selected_trace_pattern_generation(vm);
    let mut routes = vm
        .trace
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .selected_message_routes(tracee, class)?;
    for route in &mut routes {
        route.generation = generation;
    }
    Ok(routes)
}

/// Snapshot every process-event session in the tracee's registration order.
/// The returned destinations remain owned after the VM trace guard is dropped.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub fn snapshot_selected_proc_routes(
    vm: &crate::vm_registries::VmRegistries,
    tracee: &DreamPid,
) -> Result<Vec<SelectedProcTraceRoute>, SelectedProcTraceSnapshotRejection> {
    vm.trace
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .selected_proc_routes(tracee)
}

/// Convert one unconditional selected send route into a destination recipe.
///
/// A route carrying a compiled message match program is returned intact for
/// the interpreter's bounded semantic evaluator. This helper never treats a
/// program as unconditional and never consults ambient VM state.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub fn prepare_unconditional_selected_send_event(
    route: SelectedMessageTraceRoute,
    message: dreamvm_term::OwnedTerm,
    tracee: &DreamPid,
    target: ResidentSendTraceTarget,
    operation: ResidentSendTraceOperation,
) -> Result<
    (SelectedTraceDestination, ResidentSendTraceRecipe),
    (SelectedMessageTraceRoute, dreamvm_term::OwnedTerm),
> {
    if route.program.is_some() {
        return Err((route, message));
    }
    let timestamp = dreamvm_trace::message::snapshot_timestamp(trace_flags::ts_type(route.flags));
    Ok((
        route.destination,
        ResidentSendTraceRecipe::new(message, tracee.clone(), target, operation, timestamp),
    ))
}

/// Convert one unconditional selected send route whose authored target was
/// detached from the running process as an owned source role.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub fn prepare_unconditional_selected_send_event_with_owned_target(
    route: SelectedMessageTraceRoute,
    message: dreamvm_term::OwnedTerm,
    tracee: &DreamPid,
    target: dreamvm_term::OwnedTerm,
    operation: ResidentSendTraceOperation,
) -> Result<
    (SelectedTraceDestination, ResidentSendTraceRecipe),
    (
        SelectedMessageTraceRoute,
        dreamvm_term::OwnedTerm,
        dreamvm_term::OwnedTerm,
    ),
> {
    if route.program.is_some() {
        return Err((route, message, target));
    }
    let timestamp = dreamvm_trace::message::snapshot_timestamp(trace_flags::ts_type(route.flags));
    Ok((
        route.destination,
        ResidentSendTraceRecipe::with_owned_target(
            message,
            tracee.clone(),
            target,
            operation,
            timestamp,
        ),
    ))
}

/// Call-entry snapshot required to emit one later selected `exception_from`.
///
/// The mark is rootless and move-only. It freezes the exact provider
/// generation, tracer route, MFA, and timestamp before the traced body starts,
/// matching OTP's return-trace continuation semantics without retaining the
/// VM registry or a process-local word.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub struct SelectedExceptionFromTraceMark {
    expected_generation: u64,
    destination: SelectedTraceDestination,
    module: Atom,
    function: Atom,
    arity: u32,
    timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl std::fmt::Debug for SelectedExceptionFromTraceMark {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SelectedExceptionFromTraceMark")
            .field("expected_generation", &self.expected_generation)
            .field("destination", &self.destination)
            .field("module", &self.module)
            .field("function", &self.function)
            .field("arity", &self.arity)
            .field("timestamp", &self.timestamp)
            .finish()
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl SelectedExceptionFromTraceMark {
    /// Freeze one exact call-route mark before the callee body becomes live.
    #[doc(hidden)]
    pub fn new(
        expected_generation: u64,
        destination: SelectedTraceDestination,
        module: Atom,
        function: Atom,
        arity: u32,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    ) -> Self {
        Self {
            expected_generation,
            destination,
            module,
            function,
            arity,
            timestamp,
        }
    }
}

/// Prepared selected exception event plus its exact publication generation.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
#[must_use = "an exception-from event must publish, retry, or retire"]
pub struct SelectedExceptionFromEvent {
    expected_generation: u64,
    destination: SelectedTraceDestination,
    recipe: ResidentExceptionFromTraceRecipe,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl SelectedExceptionFromEvent {
    /// Split the generation guard, tracer route, and destination recipe.
    #[doc(hidden)]
    #[must_use]
    pub fn into_parts(
        self,
    ) -> (
        u64,
        SelectedTraceDestination,
        ResidentExceptionFromTraceRecipe,
    ) {
        (self.expected_generation, self.destination, self.recipe)
    }
}

/// Convert one armed call mark into an exception event against an explicit VM.
///
/// A generation race returns the exact mark and immutable exception owner.
/// The scheduler must compare the returned generation once more immediately
/// before committing the prepared tracer publication.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub fn prepare_selected_exception_from_event(
    vm: &crate::vm_registries::VmRegistries,
    tracee: DreamPid,
    class: dreamvm_error::Class,
    value: dreamvm_term::OwnedTerm,
    mark: SelectedExceptionFromTraceMark,
) -> Result<SelectedExceptionFromEvent, (SelectedExceptionFromTraceMark, dreamvm_term::OwnedTerm)> {
    if selected_trace_pattern_generation(vm) != mark.expected_generation {
        return Err((mark, value));
    }
    let SelectedExceptionFromTraceMark {
        expected_generation,
        destination,
        module,
        function,
        arity,
        timestamp,
    } = mark;
    let recipe = ResidentExceptionFromTraceRecipe::new(
        tracee, module, function, arity, class, value, timestamp,
    );
    Ok(SelectedExceptionFromEvent {
        expected_generation,
        destination,
        recipe,
    })
}

// ---------------------------------------------------------------------------
// Port-tracer association (IP-tracer port path)
// ---------------------------------------------------------------------------

/// Record (or clear) the IP-tracer *port* association for a tracee.
///
/// When `erlang:trace(Pid, true, [{tracer, Port}])` installs an IP-tracer port
/// as `Pid`'s tracer, the port cannot live on the PCB `tracer: Option<Pid>`
/// field, so the `Pid -> Port` association is recorded in the VM's
/// `port_tracers` side map. `how == false` (untrace) removes it.
///
/// Only the single-pid spec form is recorded here -- the realistic
/// `dbg:trace_client(ip, ...)` attach traces a specific process. A
/// `{tracer, Port}` paired with an `all` / `new` / `existing` spec broadcasts a
/// port tracer across many processes; that broadcast association is the
/// scheduler-side live-routing integration noted in the crate scope doc's
/// "Deferred" section, not this BIF-boundary record.
///
/// OTP: the per-tracee `ErtsTracer` carries the port directly; DREAM keeps the
/// port out of the hot PCB field and in this side map (see
/// `VmRegistries::port_tracers`).
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn record_port_tracer(spec: &Term, port: &dreamvm_term::Port, how: bool) {
    let ReprView::Pid(p) = spec.view() else {
        return;
    };
    let tracee = p.clone();
    let vm = trace_vm();
    let mut map = vm.port_tracers.write().unwrap();
    if how {
        map.insert(tracee, port.clone());
    } else {
        map.remove(&tracee);
    }
}

/// Read the IP-tracer port installed as `tracee`'s tracer, if any.
///
/// The trace-emit path consults this after finding that the tracee has trace
/// flags but resolving its process tracer: a `Some` here means the trace term
/// should be routed to the IP-tracer port (framed + socket-written by
/// `dreamvm_port::PortTable::route_trace_to_ip_tracer`) rather than -- or in
/// addition to -- a process mailbox. Returns the numeric port ID for the
/// `PortTable` lookup.
///
/// # Panics
///
/// Panics if the current VM's `port_tracers` `RwLock` is poisoned, i.e. a
/// prior holder of the lock panicked while holding it.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn port_tracer_for(tracee: &DreamPid) -> Option<dreamvm_term::Port> {
    let vm = trace_vm();
    let map = vm.port_tracers.read().unwrap();
    map.get(tracee).cloned()
}

// ---------------------------------------------------------------------------
// Module-tracer association (custom erl_tracer module path)
// ---------------------------------------------------------------------------

/// Record (or clear) the custom `erl_tracer` MODULE association for a tracee.
///
/// `erlang:trace(Pid, true, [{tracer, Module, State}])` installs `Module` (an
/// `erl_tracer`-behaviour module) as `Pid`'s tracer. The PCB `tracer` field is
/// an `Option<Pid>`, so a module tracer cannot live there; the `Pid -> (Module,
/// State)` association is recorded in the VM's `module_tracers` side map (the
/// state detached off-heap so it outlives the installing process's arena, since
/// the callbacks fire on later slots). `how == false` (untrace) removes it.
///
/// Like [`record_port_tracer`], only the single-pid spec form is recorded here:
/// a concrete `Pid` target is the realistic custom-tracer attach. A `{tracer,
/// Module, State}` paired with an `all` / `new` / `existing` spec (broadcasting
/// a module tracer across many processes) is the scheduler-side broadcast
/// integration, not this BIF-boundary record.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn record_module_tracer(spec: &Term, module: Atom, state: &Term, how: bool) {
    let ReprView::Pid(p) = spec.view() else {
        return;
    };
    let tracee = p.clone();
    let vm = trace_vm();
    let mut map = vm.module_tracers.write().unwrap();
    if how {
        map.insert(
            tracee,
            crate::vm_registries::ModuleTracer {
                module,
                state: dreamvm_term::OffHeapTerm::detach(state),
            },
        );
        mark_module_tracer_active();
    } else {
        map.remove(&tracee);
    }
}

/// Read the custom `erl_tracer` module installed as `tracee`'s tracer, if any.
///
/// Returns `(Module, State)` -- the behaviour module and a copy of its
/// off-heap `TracerState` term. The trace-emit path (`route_trace_event`)
/// consults this: a `Some` means the built trace term must be decomposed into
/// the `(Tag, TraceTerm, Opts)` shape and handed to the module's callbacks
/// (via the native-callback-into-BEAM transient applier) rather than delivered
/// to a process mailbox or IP-tracer port.
///
/// # Panics
///
/// Panics if the current VM's `module_tracers` `RwLock` is poisoned, i.e. a
/// prior holder of the lock panicked while holding it.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn module_tracer_for(tracee: &DreamPid) -> Option<(Atom, Term)> {
    let vm = trace_vm();
    let map = vm.module_tracers.read().unwrap();
    map.get(tracee)
        .map(|mt| (mt.module.clone(), mt.state.as_term().clone()))
}

/// Remove the custom `erl_tracer` module tracer from `tracee` and clear its
/// trace flags. Honors the `remove` verdict returned by a module tracer's
/// `enabled/3` callback (OTP: `am_remove` untraces the tracee).
///
/// Called scheduler-side when a `Module:enabled(Tag, State, Tracee)` applier
/// returns `remove`. Clears the side-map association AND the PCB `trace_flags`
/// / `tracer` so no further events fire for this tracee.
///
/// # Panics
///
/// Panics if the current VM's `module_tracers` `RwLock` is poisoned, i.e. a
/// prior holder of the lock panicked while holding it.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn remove_module_tracer(table: &mut dreamvm_process::ResidentOps<'_>, tracee: &DreamPid) {
    {
        let vm = trace_vm();
        vm.module_tracers.write().unwrap().remove(tracee);
    }
    let Some(_) = tracee.local_parts(table.identity_domain()) else {
        return;
    };
    table.clear_process_trace(tracee);
}

// ---------------------------------------------------------------------------
// IP-tracer emit routing: the deliver-site fork (process tracer vs port tracer)
// ---------------------------------------------------------------------------

#[cfg(not(feature = "term-heap-kernel-migration"))]
thread_local! {
    /// Trace terms destined for an IP-tracer *port*, queued by the emit sites
    /// during a dispatch slot and drained by the scheduler at the slot boundary
    /// into the live `PortTable` (`route_trace_to_ip_tracer` + `flush_ip_tracers`).
    ///
    /// The emit sites (this crate, L6) build the trace term and know the tracee,
    /// but the `IpTracerPort` (its framing engine + socket) lives in the
    /// scheduler's `PortTable` (L8). This thread-local is the seam: the emit
    /// path pushes `(port_id, term)` here instead of routed mailbox delivery, and the
    /// scheduler -- which owns both the `VmRegistries` and the `PortTable` --
    /// drains it post-slot. This keeps L6 free of any `dreamvm-port` dependency
    /// while routing the live trace stream to the port driver.
    ///
    /// OTP analogue: the emulator's `send_to_tracer_nif` dispatches on the
    /// `ErtsTracer` kind (pid vs port); the port kind hands the term to the
    /// driver's `outputv`. DREAM splits that across the slot boundary because
    /// the driver state is scheduler-owned.
    static PENDING_IP_TRACE: std::cell::RefCell<Vec<(u64, Term)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// Whether any module tracer has ever been registered in this VM. Once true,
/// stays true for the VM lifetime. The scheduler checks this before paying the
/// per-slot thread-local access in `has_pending_module_traces`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
static MODULE_TRACER_EVER_ACTIVE: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Mark that a module tracer exists. Called from `record_module_tracer`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn mark_module_tracer_active() {
    MODULE_TRACER_EVER_ACTIVE.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// Whether any module tracer has ever been registered. A `false` result means
/// `has_pending_module_traces` is guaranteed false without a thread-local access.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn has_module_tracers() -> bool {
    MODULE_TRACER_EVER_ACTIVE.load(std::sync::atomic::Ordering::Relaxed)
}

#[cfg(all(debug_assertions, not(feature = "term-heap-kernel-migration")))]
thread_local! {
    /// The number of interpreter INTERCEPT calls on this thread whose `call`
    /// trace event has been snapshotted but not yet delivered.
    ///
    /// OTP's breakpoint sits on the callee's export entry, so an intercepted
    /// MFA's `call` event precedes everything its body delivers. DREAM's
    /// ordered intercept chain only knows WHICH arm claimed a call once that
    /// arm has run, so the closing seam is the default emit point -- correct
    /// for every arm whose body delivers nothing, and out of order for one that
    /// does. An arm whose body can deliver commits the event at its claim point
    /// instead (`Dispatcher::commit_intercept_call_event`).
    ///
    /// Which arms those are is a property of ~30 bodies, so it is enforced
    /// rather than remembered: while this counter is non-zero, a trace delivery
    /// would land before a `call` event that OTP orders first, and
    /// [`route_trace_event_with_prepared_nif`] asserts on it. Debug builds
    /// only; the release path keeps no counter and pays nothing.
    static UNDELIVERED_INTERCEPT_CALL_EVENTS: std::cell::Cell<u32> =
        const { std::cell::Cell::new(0) };
}

/// Open an intercept call's ordering window: everything delivered from here to
/// the matching [`intercept_call_event_delivered`] would precede the intercept's
/// own `call` event.
///
/// Paired by the interpreter's dispatch funnel, which opens the window with the
/// pre-chain snapshot and closes it at whichever point delivers the event. Both
/// ends run inside one `dispatch_resolved_mfa` call with no suspension between
/// them, so the thread-local is the right scope: a process cannot migrate
/// between the open and the close.
#[cfg(all(debug_assertions, not(feature = "term-heap-kernel-migration")))]
pub fn intercept_call_event_pending() {
    UNDELIVERED_INTERCEPT_CALL_EVENTS.with(|c| c.set(c.get().saturating_add(1)));
}

/// Close the window opened by [`intercept_call_event_pending`]: the `call` event
/// is about to be delivered, or the chain declined the call and will deliver
/// none.
#[cfg(all(debug_assertions, not(feature = "term-heap-kernel-migration")))]
pub fn intercept_call_event_delivered() {
    UNDELIVERED_INTERCEPT_CALL_EVENTS.with(|c| c.set(c.get().saturating_sub(1)));
}

/// The invariant [`route_trace_event_with_prepared_nif`] asserts: no intercept
/// `call` event is still owed at a delivery.
#[cfg(all(debug_assertions, not(feature = "term-heap-kernel-migration")))]
fn no_intercept_call_event_is_owed() -> bool {
    UNDELIVERED_INTERCEPT_CALL_EVENTS.with(std::cell::Cell::get) == 0
}

/// Route a built trace term to its tracer: a port tracer (queued for the
/// scheduler's post-slot IP-tracer drain) when the tracee has one installed,
/// otherwise the process tracer's mailbox via routed local-pid delivery.
///
/// This is the single deliver-site fork the IP-tracer live-wiring adds: every
/// `emit_*` helper routes through here instead of calling a table delivery door
/// directly. `tracee` selects the port-tracer association; `tracer` is the
/// already-resolved process tracer used for the mailbox path.
///
/// OTP: `send_to_tracer_nif_raw` (`erl_trace.c`) dispatches on the tracer kind:
/// `is_internal_pid` sends a message and `is_internal_port` writes driver output.
/// The built-in process tracer first calls `erl_tracer_nif.c::enabled/3`,
/// which discards an event when its tracer and tracee are the same process.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn route_trace_event_with_prepared_nif(
    table: &mut dreamvm_process::ResidentOps<'_>,
    tracee: &DreamPid,
    tracer: &DreamPid,
    msg: Term,
    prepared_nif_send: Option<&PreparedNifSend>,
) {
    // The `cfg` is what keeps the counter and its reader out of the release
    // build entirely; `debug_assert!` alone would still type-check the call.
    #[cfg(debug_assertions)]
    debug_assert!(
        no_intercept_call_event_is_owed(),
        "a trace event was delivered while an interpreter intercept still owed \
         its own `call` event; the claiming arm must call \
         `commit_intercept_call_event` before its body delivers anything"
    );
    let Some(tracee_identity) = table.resident_pid(tracee) else {
        return;
    };
    // A custom `erl_tracer` MODULE wins over the mailbox / port paths: decompose
    // the built process-tracer tuple into the `(Tag, TraceTerm, Opts)` callback
    // shape and queue it for the scheduler's post-slot module-trace drain, which
    // applies `Module:enabled/3` (+ `trace/5`) via the transient BEAM applier.
    if let Some((module, state)) = module_tracer_for(&tracee_identity) {
        if let Some(intent) = decompose_for_module_tracer(table, tracee, module, state, &msg) {
            PENDING_MODULE_TRACE.with(|q| q.borrow_mut().push(intent));
        }
        return;
    }
    if let Some(port) = port_tracer_for(&tracee_identity) {
        PENDING_IP_TRACE.with(|q| q.borrow_mut().push((port.id(), msg)));
        return;
    }
    // This is the built-in `erl_tracer` process adapter's `enabled/3` rule,
    // not a trace-installation rejection. `erlang:trace(self(), true, Flags)`
    // still counts and records the tracee, but process-mailbox delivery cannot
    // target that same exact resident identity. Custom module and port tracers
    // have already retained their independent routing above.
    if tracer == &tracee_identity {
        return;
    }
    if prepared_nif_send.is_some_and(|prepared| {
        tracer.local_parts(table.identity_domain()).is_some()
            && table.stage_prepared_nif_send_trace(prepared, tracer, &msg)
    }) {
        // The prepared sibling target is also its tracer. Its reservation owns
        // this trace admission and the payload commit posts one wake for both.
    } else {
        // A tracer may live on a sibling scheduler (including when the traced
        // send's receiver is also its tracer). Route through the stable inbox
        // directory so the trace event is delivered and woken wherever that
        // process currently resides.
        if tracer.local_parts(table.identity_domain()).is_some() {
            table.deliver_routed(tracer, msg);
        }
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn route_trace_event(
    table: &mut dreamvm_process::ResidentOps<'_>,
    tracee: &DreamPid,
    tracer: &DreamPid,
    msg: Term,
) {
    route_trace_event_with_prepared_nif(table, tracee, tracer, msg, None);
}

// ---------------------------------------------------------------------------
// Module-tracer emit routing: decompose the process-tuple, queue for the drain
// ---------------------------------------------------------------------------

#[cfg(not(feature = "term-heap-kernel-migration"))]
thread_local! {
    /// Trace intents destined for a custom `erl_tracer` MODULE, queued by the
    /// emit sites during a dispatch slot and drained by the scheduler at the
    /// slot boundary (`drain_pending_module_traces`).
    ///
    /// The emit sites (L6) build the trace term and know the tracee + tracer
    /// module + state, but running the module's `enabled/3` + `trace/5` callbacks
    /// means applying loaded bytecode on a scheduled process -- which only the
    /// scheduler (L8) can spawn (the native-callback-into-BEAM transient applier,
    /// `docs/design/native/native-callback-into-beam.md`). This thread-local is the
    /// seam, mirroring the default IP-tracer queue: the emit path pushes a decomposed
    /// [`ModuleTraceIntent`] here, and the scheduler drains it post-slot and
    /// spawns the appliers. Same-slot drain keeps the VM terms valid (no
    /// off-heaping needed at the push site; the scheduler off-heaps the
    /// cross-slot follow-on payload itself).
    static PENDING_MODULE_TRACE: std::cell::RefCell<Vec<ModuleTraceIntent>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// A decomposed trace event destined for a custom `erl_tracer` module.
///
/// Carries everything the scheduler needs to apply `Module:enabled(Tag, State,
/// Tracee)` and, if that returns `trace`, `Module:trace(Tag, State, Tracee,
/// TraceTerm, Opts)`. The terms are VM terms valid for the emitting slot only
/// (the drain runs same-slot); the scheduler off-heaps / ETF-encodes the
/// follow-on payload before the enabled applier resolves on a later slot.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub struct ModuleTraceIntent {
    /// The tracer module implementing the `erl_tracer` behaviour.
    pub module: Atom,
    /// The immutable `TracerState` (`argv[1]` of every callback).
    pub state: Term,
    /// The traced process (`argv[2]` -- the callback `Tracee`).
    pub tracee: DreamPid,
    /// The trace tag atom (`argv[0]` -- e.g. `send`, `'receive'`, `call`).
    pub tag: Term,
    /// The `TraceTerm` (`argv[3]` of `trace/5`): the 4th element of the OTP
    /// process-tracer tuple.
    pub term: Term,
    /// The `Opts` map (`argv[4]` of `trace/5`): `#{}`, or `#{extra => _}` /
    /// `#{match_spec_result => _}` / `#{timestamp => _}` as the event carries.
    pub opts: Term,
}

/// Decompose a built process-tracer tuple `{trace|trace_ts, Tracee, Tag, Term
/// [, Extra] [, TS]}` into the `erl_tracer` module callback shape.
///
/// OTP `send_to_tracer_nif_raw` (`erl_trace.c:3181`) passes the module tracer
/// `(Tag, State, Tracee, Msg, Opts)` where `Msg` is the 4th tuple element and
/// the optional 5th element rides in `Opts` -- as `match_spec_result` for a
/// `call` event (the PAM result) or `extra` for every other tag (send `To`,
/// spawn/spawned `MFA`, return_from `RetVal`, exception_from `{Class,Value}`).
/// A `trace_ts` head means a timestamp flag is set; OTP does NOT pass the
/// timestamp value to the tracer -- it passes `Opts#{timestamp => Type}` (the
/// requested type atom) and lets the tracer read the clock itself
/// (`erl_trace.c:3220-3231`). Returns `None` for a malformed tuple (defensive;
/// every emit helper builds a well-formed one).
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn decompose_for_module_tracer(
    table: &dreamvm_process::ResidentOps<'_>,
    tracee: &DreamPid,
    module: Atom,
    state: Term,
    msg: &Term,
) -> Option<ModuleTraceIntent> {
    let ReprView::Tuple(elems) = msg.view() else {
        return None;
    };
    if elems.len() < 4 {
        return None;
    }
    let is_ts = matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == "trace_ts");
    let tag = elems[2].clone();
    let is_call = matches!(elems[2].view(), ReprView::Atom(a) if a.atom().as_str() == "call");

    // Body = the elements after Tag, minus the trailing timestamp on `trace_ts`.
    let body_end = if is_ts { elems.len() - 1 } else { elems.len() };
    let body = &elems[3..body_end];
    let term = body.first()?.clone();
    let extra = body.get(1).cloned();

    let mut opts_pairs: Vec<(Term, Term)> = Vec::new();
    if let Some(extra) = extra {
        // `call`'s 5th element is the match-spec (PAM) result, not `extra`.
        let key = if is_call {
            "match_spec_result"
        } else {
            "extra"
        };
        opts_pairs.push((atom_named(key), extra));
    }
    if is_ts {
        opts_pairs.push((atom_named("timestamp"), ts_type_atom(table, tracee)));
    }
    let opts = Term::map_from_pairs(opts_pairs);

    Some(ModuleTraceIntent {
        module,
        state,
        tracee: tracee.clone(),
        tag,
        term,
        opts,
    })
}

/// The `timestamp` option value for a module tracer: the requested timestamp
/// TYPE atom (`timestamp` / `strict_monotonic` / `monotonic`), NOT a clock
/// reading. OTP `send_to_tracer_nif_raw` maps the tracee's ts-type flag to the
/// atom the tracer receives (`erl_trace.c:3220-3231`).
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn ts_type_atom(table: &dreamvm_process::ResidentOps<'_>, tracee: &DreamPid) -> Term {
    match tracee_ts_type(table, tracee) {
        x if x == trace_flags::TRACE_TS_STRICT_MONOTONIC => atom_named("strict_monotonic"),
        x if x == trace_flags::TRACE_TS_MONOTONIC => atom_named("monotonic"),
        // `TRACE_TS_NOW` (the `timestamp` flag) and the no-ts fallback.
        _ => atom_named("timestamp"),
    }
}

/// Drain the module-trace intents queued this slot (FIFO), for the scheduler's
/// post-slot module-tracer applier spawn. Mirrors the default IP-tracer drain.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn drain_pending_module_traces() -> Vec<ModuleTraceIntent> {
    PENDING_MODULE_TRACE.with(|q| std::mem::take(&mut *q.borrow_mut()))
}

/// `true` when this scheduler thread has module-trace intents queued.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn has_pending_module_traces() -> bool {
    PENDING_MODULE_TRACE.with(|q| !q.borrow().is_empty())
}

/// Drain the trace terms queued for IP-tracer ports this slot.
///
/// Called by the scheduler at the slot boundary; each `(port_id, term)` is fed
/// to `dreamvm_port::PortTable::route_trace_to_ip_tracer`, after which the
/// scheduler calls `flush_ip_tracers` to write the framed bytes to the sockets.
/// Returns the queued pairs in emit order (FIFO), draining the thread-local.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn drain_pending_ip_traces() -> Vec<(u64, Term)> {
    PENDING_IP_TRACE.with(|q| std::mem::take(&mut *q.borrow_mut()))
}

/// `true` when this scheduler thread has IP-tracer terms queued.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn has_pending_ip_traces() -> bool {
    PENDING_IP_TRACE.with(|q| !q.borrow().is_empty())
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
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn apply_trace_to_pid(
    table: &mut dreamvm_process::ResidentOps<'_>,
    pid: &DreamPid,
    flags: u32,
    tracer: Option<DreamPid>,
    caller: &DreamPid,
    how: bool,
) -> Option<(u32, DreamPid)> {
    let resolved_tracer = tracer.unwrap_or_else(|| caller.clone());
    table.update_process_trace(pid, flags, resolved_tracer, how)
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
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn apply_trace_spec(
    table: &mut dreamvm_process::ResidentOps<'_>,
    spec: &Term,
    flags: u32,
    tracer: Option<DreamPid>,
    caller: &DreamPid,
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
        Some(t) => Some(live_local_pid(table, &t)?),
        None if session_id != SESSION_DEFAULT => {
            let vm = trace_vm();
            let map = vm.trace.read().unwrap();
            map.session_tracer(session_id)
                .map(|pid| live_local_pid(table, &pid))
                .transpose()?
        }
        None => None,
    };

    match spec_name.as_str() {
        "all" | "processes" | "existing" | "existing_processes" => {
            let pids = table.resident_pids();
            // Collect (pid, effective_flags, resolved_tracer) for the registry write.
            let mut updates: Vec<(DreamPid, u32, DreamPid)> = Vec::with_capacity(pids.len());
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
            let reg = trace_registry_mut(&mut map, session_id)?;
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
            let reg = trace_registry_mut(&mut map, session_id)?;
            update_new_process_flags(reg, flags, tracer, caller, how);
            Ok(0)
        }

        _ => {
            // Concrete pid or port (ports not yet wired).
            if let ReprView::Pid(p) = spec.view() {
                let target = local_pid_key(p, table)?;
                if let Some((eff_flags, eff_tracer)) =
                    apply_trace_to_pid(table, &target, flags, tracer.clone(), caller, how)
                {
                    let vm = trace_vm();
                    let mut map = vm.trace.write().unwrap();
                    let reg = trace_registry_mut(&mut map, session_id)?;
                    update_session_tracee(reg, p, flags, eff_flags, &eff_tracer, how);
                    Ok(1)
                } else if table.is_alive_observed(&target) {
                    // Live, but homed on a sibling scheduler, so its `Process`
                    // record is absent from this scheduler's table and the
                    // local write above found nothing. Answering 0 here would
                    // claim the process does not exist; OTP counts it and
                    // applies the flags. Route the PCB write to the owner the
                    // way `suspend_process` and `group_leader` already do, and
                    // count the match.
                    //
                    // The count stays synchronous while the flag write lands on
                    // the owner. That matches OTP, which delivers a trace
                    // change to another process as a signal and returns the
                    // matched count without waiting for it to be applied.
                    //
                    // The session registry is VM-global, so record the tracee
                    // here rather than on the owner. `update_session_tracee`
                    // ignores the PCB-effective flags (its `_eff_pcb_flags`
                    // parameter), so the caller-side record is complete.
                    let resolved_tracer = tracer.clone().unwrap_or_else(|| caller.clone());
                    if table.route_sibling_trace_update(
                        target.clone(),
                        flags,
                        resolved_tracer.clone(),
                        how,
                    ) {
                        let vm = trace_vm();
                        let mut map = vm.trace.write().unwrap();
                        let reg = trace_registry_mut(&mut map, session_id)?;
                        update_session_tracee(reg, p, flags, 0, &resolved_tracer, how);
                        Ok(1)
                    } else {
                        // No cross-scheduler transport (N=1, or the process
                        // exited between the liveness check and the route).
                        Ok(0)
                    }
                } else {
                    Ok(0)
                }
            } else {
                Ok(0)
            }
        }
    }
}

/// Borrow a registry for a write without resurrecting a destroyed custom
/// session. The legacy session remains lazily initialized for the `/3` BIFs.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn trace_registry_mut(
    map: &mut SessionMap,
    session_id: u64,
) -> Result<&mut TraceRegistry, Exception> {
    if session_id == SESSION_DEFAULT {
        Ok(map.get_or_default_mut(session_id))
    } else {
        map.0
            .get_mut(&session_id)
            .ok_or_else(Exception::badarg_no_interner)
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
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn update_session_tracee(
    reg: &mut TraceRegistry,
    pid: &DreamPid,
    flags: u32,
    _eff_pcb_flags: u32,
    resolved_tracer: &DreamPid,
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

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn update_new_process_flags(
    reg: &mut TraceRegistry,
    flags: u32,
    tracer: Option<DreamPid>,
    caller: &DreamPid,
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
#[cfg(not(feature = "term-heap-kernel-migration"))]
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
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    let how_bool = match how.view() {
        ReprView::Atom(a) if a.atom().as_str() == "true" => true,
        ReprView::Atom(a) if a.atom().as_str() == "false" => false,
        _ => return Err(Exception::badarg_no_interner()),
    };

    let parsed = parse_flag_list(&flag_list)?;
    local_pid_key(caller, table)?;

    if let Some(port) = &parsed.port_tracer {
        record_port_tracer(&pid_port_spec, port, how_bool);
    }
    if let Some((module, state)) = &parsed.module_tracer {
        record_module_tracer(&pid_port_spec, module.clone(), state, how_bool);
    }
    let count = apply_trace_spec(
        table,
        &pid_port_spec,
        parsed.flags,
        parsed.tracer,
        caller,
        how_bool,
        SESSION_DEFAULT,
    )?;
    Ok(Term::int(count as i64))
}

#[cfg(feature = "term-heap-kernel-migration")]
enum SelectedTrace4RootItem {
    Flag(u32),
    CpuTimestamp,
    Tracer(dreamvm_trace::registry::SelectedTraceDestination),
    Module(Atom),
    BadOption,
}

/// Lend one tuple child from the canonical yielding root slab and release its
/// temporary slot on every result, including a rejected projection.
#[cfg(feature = "term-heap-kernel-migration")]
fn with_selected_trace4_tuple_child<R>(
    context: &mut dreamvm_error::YieldingResumeContext<'_>,
    tuple: dreamvm_error::YieldingRootId,
    index: usize,
    use_child: impl FnOnce(
        &mut dreamvm_error::YieldingResumeContext<'_>,
        dreamvm_error::YieldingRootId,
    ) -> Result<R, dreamvm_error::YieldingResumeFailure>,
) -> Result<R, dreamvm_error::YieldingResumeFailure> {
    let child = context.retain_tuple_element(tuple, index)?;
    let result = use_child(context, child);
    context.release_root(child)?;
    result
}

/// Classify one rooted item using OTP's `erts_trace_flags` tuple forms. One
/// call touches only a fixed number of roots, so the list holder can yield
/// between elements and keep a module State root until detached ownership is
/// ready.
#[cfg(feature = "term-heap-kernel-migration")]
fn classify_selected_trace4_root_item(
    context: &mut dreamvm_error::YieldingResumeContext<'_>,
    head: dreamvm_error::YieldingRootId,
    session_has_tracer: bool,
) -> Result<SelectedTrace4RootItem, dreamvm_error::YieldingResumeFailure> {
    if let Some(atom) = context.atom_identity(head)? {
        return Ok(if atom.as_str() == "cpu_timestamp" {
            SelectedTrace4RootItem::CpuTimestamp
        } else {
            dreamvm_trace::flags::flag_from_atom(atom.as_str()).map_or(
                SelectedTrace4RootItem::BadOption,
                SelectedTrace4RootItem::Flag,
            )
        });
    }
    if session_has_tracer {
        return Ok(SelectedTrace4RootItem::BadOption);
    }
    let Some(arity) = context.tuple_arity(head)? else {
        return Ok(SelectedTrace4RootItem::BadOption);
    };
    if !matches!(arity, 2 | 3)
        || !with_selected_trace4_tuple_child(context, head, 0, |context, tag| {
            Ok(context
                .atom_identity(tag)?
                .is_some_and(|atom| atom.as_str() == "tracer"))
        })?
    {
        return Ok(SelectedTrace4RootItem::BadOption);
    }
    if arity == 3 {
        return Ok(with_selected_trace4_tuple_child(
            context,
            head,
            1,
            |context, module| {
                Ok(context.atom_identity(module)?.map_or(
                    SelectedTrace4RootItem::BadOption,
                    SelectedTrace4RootItem::Module,
                ))
            },
        )?);
    }
    with_selected_trace4_tuple_child(context, head, 1, |context, target| {
        Ok(match context.etf_identity(target)? {
            Some(dreamvm_error::YieldingEtfIdentity::Pid(pid)) => SelectedTrace4RootItem::Tracer(
                dreamvm_trace::registry::SelectedTraceDestination::Process(pid),
            ),
            Some(dreamvm_error::YieldingEtfIdentity::Port(port)) => SelectedTrace4RootItem::Tracer(
                dreamvm_trace::registry::SelectedTraceDestination::Port(port),
            ),
            _ => SelectedTrace4RootItem::BadOption,
        })
    })
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedTrace4ParsedFlags {
    flags: u32,
    cpu_timestamp: bool,
    explicit_tracer: Option<dreamvm_trace::registry::SelectedTraceDestination>,
}

#[cfg(feature = "term-heap-kernel-migration")]
enum SelectedTrace4ParseStep {
    Pending { elements: u32 },
    BadOption,
    Ready(SelectedTrace4ParsedFlags),
}

/// Same-IP process-owned parser for the private trace/4 flag list. The list
/// cursor and any unfinished module State stay in yielding root slots across
/// GC and scheduler slices. Only canonical identity and detached `OwnedTerm`
/// state can leave this holder after a complete proper list is observed.
#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedTrace4FlagParser {
    list_root: dreamvm_error::YieldingRootId,
    pending_head: Option<dreamvm_error::YieldingRootId>,
    pending_module_state: Option<(Atom, dreamvm_error::YieldingRootId)>,
    session_has_tracer: bool,
    flags: u32,
    cpu_timestamp: bool,
    explicit_tracer: Option<dreamvm_trace::registry::SelectedTraceDestination>,
    terminal: bool,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl SelectedTrace4FlagParser {
    fn new(list_root: dreamvm_error::YieldingRootId, session_has_tracer: bool) -> Self {
        Self {
            list_root,
            pending_head: None,
            pending_module_state: None,
            session_has_tracer,
            flags: 0,
            cpu_timestamp: false,
            explicit_tracer: None,
            terminal: false,
        }
    }

    fn retryable(error: dreamvm_error::YieldingResumeFailure) -> bool {
        matches!(
            error,
            dreamvm_error::YieldingResumeFailure::Allocation
                | dreamvm_error::YieldingResumeFailure::Build
                | dreamvm_error::YieldingResumeFailure::RootInventory
        )
    }

    fn advance(
        &mut self,
        context: &mut dreamvm_error::YieldingResumeContext<'_>,
        work_budget: u32,
    ) -> Result<SelectedTrace4ParseStep, dreamvm_error::YieldingResumeFailure> {
        use dreamvm_error::{YieldingListCell, YieldingResumeFailure};
        if self.terminal {
            return Err(YieldingResumeFailure::AlreadyTerminal);
        }
        let mut elements = 0_u32;
        let work_budget = work_budget.clamp(1, 64);
        while elements < work_budget {
            if let Some((module, state_root)) = self.pending_module_state.as_ref() {
                let mut detached = match context.take_owned_roots(&[*state_root]) {
                    Ok(detached) => detached,
                    Err(error) if Self::retryable(error) => {
                        return Ok(SelectedTrace4ParseStep::Pending { elements });
                    }
                    Err(error) => return Err(error),
                };
                let state = detached
                    .pop()
                    .ok_or(YieldingResumeFailure::BackendInvariant)?;
                let destination = dreamvm_trace::registry::SelectedTraceDestination::Module {
                    module: module.clone(),
                    state,
                };
                self.pending_module_state = None;
                self.explicit_tracer = Some(destination);
                let head = self
                    .pending_head
                    .take()
                    .ok_or(YieldingResumeFailure::InvalidRoot)?;
                context.release_root(head)?;
                elements += 1;
                continue;
            }
            if self.pending_head.is_none() {
                match context.pop_list_root(self.list_root) {
                    Ok(YieldingListCell::Cons { head }) => self.pending_head = Some(head),
                    Ok(YieldingListCell::Nil) => {
                        context.release_root(self.list_root)?;
                        self.terminal = true;
                        return Ok(SelectedTrace4ParseStep::Ready(SelectedTrace4ParsedFlags {
                            flags: self.flags,
                            cpu_timestamp: self.cpu_timestamp,
                            explicit_tracer: self.explicit_tracer.take(),
                        }));
                    }
                    Ok(YieldingListCell::Improper) => {
                        self.terminal = true;
                        return Ok(SelectedTrace4ParseStep::BadOption);
                    }
                    Err(error) if Self::retryable(error) => {
                        return Ok(SelectedTrace4ParseStep::Pending { elements });
                    }
                    Err(error) => return Err(error),
                }
            }
            let head = self
                .pending_head
                .ok_or(YieldingResumeFailure::InvalidRoot)?;
            let item =
                match classify_selected_trace4_root_item(context, head, self.session_has_tracer) {
                    Ok(item) => item,
                    Err(error) if Self::retryable(error) => {
                        return Ok(SelectedTrace4ParseStep::Pending { elements });
                    }
                    Err(error) => return Err(error),
                };
            match item {
                SelectedTrace4RootItem::Flag(flag) => self.flags |= flag,
                SelectedTrace4RootItem::CpuTimestamp => self.cpu_timestamp = true,
                SelectedTrace4RootItem::Tracer(destination) => {
                    self.explicit_tracer = Some(destination);
                }
                SelectedTrace4RootItem::Module(module) => {
                    // The selected tracer callback authority currently has
                    // only OTP's built-in erl_tracer NIF. An unregistered
                    // module is rejected by `erts_term_to_tracer`, before
                    // How and target validation.
                    if module.as_str() != "erl_tracer" {
                        self.terminal = true;
                        return Ok(SelectedTrace4ParseStep::BadOption);
                    }
                    match context.retain_tuple_element(head, 2) {
                        Ok(state_root) => self.pending_module_state = Some((module, state_root)),
                        Err(error) if Self::retryable(error) => {
                            return Ok(SelectedTrace4ParseStep::Pending { elements });
                        }
                        Err(error) => return Err(error),
                    }
                    continue;
                }
                SelectedTrace4RootItem::BadOption => {
                    self.terminal = true;
                    return Ok(SelectedTrace4ParseStep::BadOption);
                }
            }
            context.release_root(head)?;
            self.pending_head = None;
            elements += 1;
        }
        Ok(SelectedTrace4ParseStep::Pending { elements })
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedTrace4Seed {
    handle: Arc<SelectedTraceSessionHandle>,
    caller: DreamPid,
    target: Option<DreamPid>,
    enable: Option<bool>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifSeed for SelectedTrace4Seed {
    fn root_seed_count(&self) -> usize {
        1
    }

    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        (index == 0).then_some(YieldingRootSeed::Argument(3))
    }

    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        map_snapshots: &[dreamvm_error::YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        let [flags_root] = roots else {
            return Err(YieldingResumeFailure::InvalidRoot);
        };
        if !map_snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        let session_has_tracer = !matches!(self.handle.tracer(), SelectedSessionTracer::Undefined);
        Ok(Box::new(SelectedTrace4Continuation {
            handle: self.handle,
            caller: self.caller,
            target: self.target,
            enable: self.enable,
            parser: Some(SelectedTrace4FlagParser::new(
                *flags_root,
                session_has_tracer,
            )),
            request: None,
            error: None,
        }))
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy)]
enum SelectedTrace4Error {
    Badarg,
    Badopt,
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedTrace4Continuation {
    /// Pins the exact magic-reference owner through every yielding slice and
    /// publication retry, including a final-handle drop by another process.
    handle: Arc<SelectedTraceSessionHandle>,
    caller: DreamPid,
    target: Option<DreamPid>,
    enable: Option<bool>,
    parser: Option<SelectedTrace4FlagParser>,
    request: Option<YieldingTrace4Request>,
    error: Option<SelectedTrace4Error>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifContinuation for SelectedTrace4Continuation {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let mut reductions = 0_u32;
        if let Some(error) = self.error {
            return selected_trace4_raise(context, error, 1);
        }
        if let Some(parser) = self.parser.as_mut() {
            match parser.advance(context, 64)? {
                SelectedTrace4ParseStep::Pending { elements } => {
                    return Ok(YieldingBifStep::Yielded {
                        reductions: elements.max(1),
                    });
                }
                SelectedTrace4ParseStep::BadOption => {
                    self.parser = None;
                    self.error = Some(SelectedTrace4Error::Badopt);
                    return selected_trace4_raise(context, SelectedTrace4Error::Badopt, 1);
                }
                SelectedTrace4ParseStep::Ready(parsed) => {
                    reductions = 1;
                    self.parser = None;
                    let Some(enable) = self.enable else {
                        self.error = Some(SelectedTrace4Error::Badarg);
                        return selected_trace4_raise(
                            context,
                            SelectedTrace4Error::Badarg,
                            reductions,
                        );
                    };
                    let Some(target) = self.target.clone() else {
                        self.error = Some(SelectedTrace4Error::Badarg);
                        return selected_trace4_raise(
                            context,
                            SelectedTrace4Error::Badarg,
                            reductions,
                        );
                    };
                    // `cpu_timestamp` is legal only for VM-wide `all`, never
                    // for one exact process (`erl_bif_trace.c::trace`).
                    if parsed.cpu_timestamp {
                        self.error = Some(SelectedTrace4Error::Badarg);
                        return selected_trace4_raise(
                            context,
                            SelectedTrace4Error::Badarg,
                            reductions,
                        );
                    }
                    let destination = if enable {
                        match parsed.explicit_tracer {
                            Some(SelectedTraceDestination::Process(pid)) => {
                                Some(YieldingTraceDestination::Process(pid))
                            }
                            Some(SelectedTraceDestination::Port(port)) => {
                                Some(YieldingTraceDestination::Port(port))
                            }
                            Some(SelectedTraceDestination::Module { module, state }) => {
                                Some(YieldingTraceDestination::Module { module, state })
                            }
                            None if matches!(
                                self.handle.tracer(),
                                SelectedSessionTracer::Undefined
                            ) =>
                            {
                                Some(YieldingTraceDestination::Process(self.caller.clone()))
                            }
                            None => None,
                        }
                    } else {
                        None
                    };
                    self.request = Some(YieldingTrace4Request {
                        session_id: self.handle.identity().id(),
                        target,
                        enable,
                        flags: parsed.flags,
                        destination,
                    });
                }
            }
        }
        let request = self
            .request
            .as_ref()
            .ok_or(YieldingResumeFailure::BackendInvariant)?;
        // The retained session handle pins the exact magic owner. The
        // scheduler checks its live registry row under the trace write guard
        // immediately before installing the result and publishing membership.
        match context.settle_trace4(request) {
            Ok(YieldingTrace4Settlement::Returned | YieldingTrace4Settlement::Raised) => {
                Ok(YieldingBifStep::Complete {
                    reductions: reductions.max(1),
                })
            }
            Err(error) if SelectedTrace4FlagParser::retryable(error) => {
                Ok(YieldingBifStep::Yielded {
                    reductions: reductions.max(1),
                })
            }
            Err(error) => Err(error),
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_trace4_raise(
    context: &mut YieldingResumeContext<'_>,
    error: SelectedTrace4Error,
    reductions: u32,
) -> Result<YieldingBifStep, YieldingResumeFailure> {
    let result = match error {
        SelectedTrace4Error::Badarg => context.raise_badarg(),
        SelectedTrace4Error::Badopt => context.raise_badopt(),
    };
    match result {
        Ok(()) => Ok(YieldingBifStep::Complete { reductions }),
        Err(error) if SelectedTrace4FlagParser::retryable(error) => {
            Ok(YieldingBifStep::Yielded { reductions })
        }
        Err(error) => Err(error),
    }
}

/// Selected private trace session producer. The flag list is parsed under a
/// rooted, bounded continuation before scheduler-owned trace publication.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "erts_internal",
    name = "trace",
    arity = 4,
    cost = 4,
    wants_process = true
)]
pub fn bif_erts_internal_trace_4_selected<'call>(
    caller: &dreamvm_term::Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    _process: &mut ProcessBifContext<'_>,
) -> NativeOutcome<'call> {
    let argument = match args.with_term_ref(0, |term| term.with_joined(selected_session_argument)) {
        Ok(Ok(Some(argument))) => argument,
        Ok(Ok(None)) => return selected_monitor_raise(call, ExceptionSpec::Session),
        Ok(Err(error)) => return selected_monitor_raise(call, selected_monitor_projection(error)),
        Err(_) => return selected_monitor_raise(call, ExceptionSpec::RustPanic),
    };
    let vm = trace_vm();
    let handle = {
        let sessions = vm
            .trace
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match argument {
            SelectedSessionArgument::Strong { id, name, weak_id } => {
                sessions.selected_session_handle(id).filter(|handle| {
                    handle.identity().name() == &name && handle.identity().weak_id() == weak_id
                })
            }
            SelectedSessionArgument::Weak { name, weak_id } => sessions
                .selected_weak_session_id(&name, weak_id)
                .and_then(|id| sessions.selected_session_handle(id)),
        }
    };
    let Some(handle) = handle else {
        return selected_monitor_raise(call, ExceptionSpec::Session);
    };
    // These scalar classifications are retained until after the complete
    // flag-list parse, preserving OTP's badopt-before-How/target order.
    let target = match args.with_term_ref(1, |term| term.with_pid(Clone::clone)) {
        Ok(Ok(target)) => target,
        Ok(Err(error)) => return selected_monitor_raise(call, selected_monitor_projection(error)),
        Err(_) => return selected_monitor_raise(call, ExceptionSpec::RustPanic),
    };
    let enable = match args.with_term_ref(2, |term| term.as_atom()) {
        Ok(Ok(Some(atom))) if atom.as_str() == "true" => Some(true),
        Ok(Ok(Some(atom))) if atom.as_str() == "false" => Some(false),
        Ok(Ok(_)) => None,
        Ok(Err(error)) => return selected_monitor_raise(call, selected_monitor_projection(error)),
        Err(_) => return selected_monitor_raise(call, ExceptionSpec::RustPanic),
    };
    NativeOutcome::YieldingBifStart(YieldingBifStart::new(SelectedTrace4Seed {
        handle,
        caller: caller.clone(),
        target,
        enable,
    }))
}

// ---------------------------------------------------------------------------
// Match-spec parsing
// ---------------------------------------------------------------------------

/// The distinct subjects accepted by `trace_pattern/3`.
///
/// Keeping events and `on_load` typed prevents legal MFA tuples whose module
/// atom happens to be `$event$` or `$on_load$` from colliding with an internal
/// string sentinel.
#[derive(Debug, Clone, Eq, PartialEq)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
enum TracePatternSubject {
    /// A function pattern. `None` in any slot is the `'_'` wildcard.
    Mfa {
        module: Option<String>,
        function: Option<String>,
        arity: Option<i64>,
    },
    /// The session's send-event pattern.
    Send,
    /// The session's receive-event pattern.
    Receive,
    /// The deferred module-load pattern.
    OnLoad,
}

/// Select the trace compiler dialect from the raw subject, before validating
/// its MFA shape.
///
/// OTP passes the raw `MFA` term to `erts_match_set_compile_trace`. That
/// function special-cases only the atoms `send` and `receive`; malformed
/// tuples and every other term compile with the Call flags before
/// `trace_pattern` validates the subject itself.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn trace_match_spec_target(subject: &Term) -> TraceMatchSpecTarget {
    match subject.view() {
        ReprView::Atom(atom) if atom.atom().as_str() == "send" => TraceMatchSpecTarget::Send,
        ReprView::Atom(atom) if atom.atom().as_str() == "receive" => TraceMatchSpecTarget::Receive,
        _ => TraceMatchSpecTarget::Call,
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn parse_trace_pattern_subject(subject: &Term) -> Result<TracePatternSubject, Exception> {
    const OTP_SMALL_MIN: i64 = -(1_i64 << 59);
    const OTP_SMALL_MAX: i64 = (1_i64 << 59) - 1;

    match subject.view() {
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
                // OTP accepts every small integer here. Values outside the
                // executable arity range simply match no loaded function.
                ReprView::Int(n) if (OTP_SMALL_MIN..=OTP_SMALL_MAX).contains(&n) => Some(n),
                _ => return Err(Exception::badarg_no_interner()),
            };
            // `erl_bif_trace.c::trace_pattern` counts a specified prefix,
            // then requires every remaining tuple slot to be `_`. A wildcard
            // can therefore appear only as part of a suffix: `{M,F,'_'}` and
            // `{M,'_','_'}` are legal, while `{'_',F,A}` and `{M,'_',A}` are
            // `badarg`.
            if (m.is_none() && (f.is_some() || a.is_some())) || (f.is_none() && a.is_some()) {
                return Err(Exception::badarg_no_interner());
            }
            Ok(TracePatternSubject::Mfa {
                module: m,
                function: f,
                arity: a,
            })
        }
        ReprView::Atom(a) if a.atom().as_str() == "send" => Ok(TracePatternSubject::Send),
        ReprView::Atom(a) if a.atom().as_str() == "receive" => Ok(TracePatternSubject::Receive),
        ReprView::Atom(a) if a.atom().as_str() == "on_load" => {
            // `on_load` is a valid subject atom per OTP's `trace_pattern/3`
            // (documented in `erts/preloaded/src/erlang.erl` and handled in
            // `erts/emulator/beam/erl_bif_trace.c::erts_bif_trace_pattern_helper`,
            // `am_on_load` branch).  In OTP it records a per-session deferred
            // match-spec that gets applied to every function in a module at load
            // time; `erts_is_on_load_trace_enabled` is then checked during code
            // loading.
            //
            // DREAM v0.6 does not yet wire the on-load hook into the code-server
            // load path, so this remains a typed no-op: we accept the call
            // without badarg so that `tprof:profile/4` does not crash (Gap 1),
            // but no functions are actually traced at load time. The
            // limitation is documented in the tprof_probe.rs module-level gap
            // commentary.
            Ok(TracePatternSubject::OnLoad)
        }
        _ => Err(Exception::badarg_no_interner()),
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn parse_match_spec(ms: &Term) -> Result<MatchSpecValue, Exception> {
    match ms.view() {
        ReprView::Atom(a) if a.atom().as_str() == "true" => Ok(MatchSpecValue::Enable),
        ReprView::Atom(a) if a.atom().as_str() == "false" => Ok(MatchSpecValue::Disable),
        ReprView::Atom(a) if a.atom().as_str() == "restart" => Ok(MatchSpecValue::Enable),
        ReprView::Atom(a) if a.atom().as_str() == "pause" => Ok(MatchSpecValue::Disable),
        // The EMPTY match-spec list `[]` is the "shortway of specifying
        // `[{'_', [], []}]`" -- OTP treats it identically to `true`: enable the
        // call-trace breakpoint with NO match program, so every call to the MFA
        // emits a `{trace, Pid, call, MFA}` unconditionally. `dbg:tpl(M, F, [])`
        // and `dbg:tp(M, F, [])` both arrive here with an empty list. Routing
        // `[]` through `MatchSpec(nil)` (a zero-clause program that matches
        // nothing) silently suppressed every traced call driven through the live
        // `dbg` server -- the user handler / formatter received nothing.
        //
        // OTP source: `erts/emulator/beam/erl_bif_trace.c::erts_bif_trace_pattern_helper`
        // -- `if (is_nil(Pattern) || Pattern == am_true) { /* Shortway of
        // specifying [{'_', [], []}] */ on = 1; }`.
        ReprView::Nil => Ok(MatchSpecValue::Enable),
        // A NON-empty list is a real match-spec; compile + run it per-call.
        ReprView::Cons(_, _) => Ok(MatchSpecValue::MatchSpec(
            dreamvm_term::OffHeapTerm::detach(ms),
        )),
        _ => Err(Exception::badarg_no_interner()),
    }
}

/// The breakpoint-flag verdict from `trace_pattern/3`'s third argument.
///
/// OTP source: `erts/emulator/beam/erl_bif_trace.c::trace_pattern`.
#[derive(Debug, Clone, Default)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
struct PatternFlags {
    /// `call_count` present (cprof).
    call_count: bool,
    /// `call_time` present (eprof).
    call_time: bool,
    /// `call_memory` present (tprof `call_memory` type, OTP 27+).
    call_memory: bool,
    /// `local` present: install a per-call (local) call-trace breakpoint that
    /// also arms `return_to`, vs the default `global` (exported-entry-only)
    /// pattern. Reported by `trace_info(MFA, traced)` as `local` vs `global`.
    local: bool,
    /// Tracer selected by `meta` or a `{meta, Tracer}` option. Its presence is
    /// the sole authority that the distinct meta breakpoint is selected.
    meta_tracer: Option<MetaTracer>,
    /// At least one breakpoint option (`local`, `meta`, or a profile flag).
    breakpoint: bool,
    /// The explicit `global` scope option is mutually exclusive with every
    /// breakpoint option, regardless of list order.
    global: bool,
}

/// Parse the option list for `trace_pattern/3,4` with OTP's strict boundary.
///
/// Unknown entries, malformed tracer tuples, improper tails, and conflicting
/// `global`/breakpoint scopes are `badarg`; no entry is accepted merely because
/// DREAM does not consume it yet. A `{meta, ...}` tuple is only legal when the
/// session has no tracer, matching `erl_bif_trace.c::trace_pattern`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn parse_pattern_flag_list(
    flag_list: &Term,
    session_has_tracer: bool,
) -> Result<PatternFlags, Exception> {
    let mut out = PatternFlags::default();
    let mut cur = flag_list;
    loop {
        match cur.view() {
            ReprView::Nil => break,
            ReprView::Cons(cell_h, cell_t) => {
                let (head, tail) = (cell_h, cell_t);
                match head.view() {
                    ReprView::Atom(a) => match a.atom().as_str() {
                        "global" => {
                            if out.breakpoint {
                                return Err(Exception::badarg_no_interner());
                            }
                            out.global = true;
                        }
                        "local" => {
                            if out.global {
                                return Err(Exception::badarg_no_interner());
                            }
                            out.breakpoint = true;
                            out.local = true;
                        }
                        "meta" => {
                            if out.global {
                                return Err(Exception::badarg_no_interner());
                            }
                            out.breakpoint = true;
                            if out.meta_tracer.is_none() {
                                out.meta_tracer = Some(MetaTracer::Default);
                            }
                        }
                        "call_count" => {
                            if out.global {
                                return Err(Exception::badarg_no_interner());
                            }
                            out.breakpoint = true;
                            out.call_count = true;
                        }
                        "call_time" => {
                            if out.global {
                                return Err(Exception::badarg_no_interner());
                            }
                            out.breakpoint = true;
                            out.call_time = true;
                        }
                        "call_memory" => {
                            if out.global {
                                return Err(Exception::badarg_no_interner());
                            }
                            out.breakpoint = true;
                            out.call_memory = true;
                        }
                        _ => return Err(Exception::badarg_no_interner()),
                    },
                    ReprView::Tuple(elems) if !session_has_tracer => {
                        let meta_tracer = match elems {
                            [tag, target] if matches!(tag.view(), ReprView::Atom(a) if a.atom().as_str() == "meta") => {
                                match target.view() {
                                    ReprView::Pid(pid) => Some(MetaTracer::Process(pid.clone())),
                                    ReprView::Port(port) => Some(MetaTracer::Port(port.clone())),
                                    _ => None,
                                }
                            }
                            [tag, module, state] if matches!(tag.view(), ReprView::Atom(a) if a.atom().as_str() == "meta") => {
                                match module.view() {
                                    ReprView::Atom(module) => Some(MetaTracer::Module {
                                        module: module.atom().clone(),
                                        state: dreamvm_term::OffHeapTerm::detach(state),
                                    }),
                                    _ => None,
                                }
                            }
                            _ => None,
                        };
                        let Some(meta_tracer) = meta_tracer else {
                            return Err(Exception::badarg_no_interner());
                        };
                        if out.global {
                            return Err(Exception::badarg_no_interner());
                        }
                        out.breakpoint = true;
                        // OTP's option loop replaces an earlier tracer tuple,
                        // while a later bare `meta` keeps the explicit choice.
                        out.meta_tracer = Some(meta_tracer);
                    }
                    _ => return Err(Exception::badarg_no_interner()),
                }
                cur = tail;
            }
            _ => return Err(Exception::badarg_no_interner()),
        }
    }
    Ok(out)
}

/// Build the EEP-54 error OTP reports when real match-spec source is paired
/// only with a call-profile breakpoint.
///
/// OTP sets `fvalue = am_call_count` for all three profile classes after the
/// compiler succeeds, then raises `BADARG | EXF_HAS_EXT_INFO`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn trace_pattern_profile_source_badarg() -> Exception {
    let atom =
        |name: &str| Term::atom(Atom::from_utf8(name.as_bytes()).expect("valid static atom"));
    Exception::badarg_no_interner().with_top_frame_error_info(Term::map_from_pairs(vec![
        (atom("cause"), atom("call_count")),
        (atom("module"), atom("erl_erts_errors")),
    ]))
}

/// The breakpoint operation a `trace_pattern/3` call performs on a
/// call-profile class (`call_count` / `call_time` / `call_memory`).
///
/// OTP source: `erts/emulator/beam/beam_bp.c::set_function_break` +
/// `erts_clear_count_break`, reached through
/// `erl_bif_trace.c::erts_bif_trace_pattern_helper`. The second argument of
/// `erlang:trace_pattern/3` selects the operation: `true` / a match spec is
/// `ERTS_BREAK_SET`, `restart` is `ERTS_BREAK_RESTART`, `pause` is
/// `ERTS_BREAK_PAUSE`, and `false` routes to the clear path.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ProfileBreakpointOp {
    /// `true` / match spec: arm the breakpoint and ZERO its accumulator.
    Set,
    /// `restart`: zero and re-activate; on a function that already carries
    /// another breakpoint class it materializes this one active instead.
    Restart,
    /// `pause`: stop accumulating; the accumulator stays readable. On a
    /// function that already carries another breakpoint class it materializes
    /// this one ACTIVE (the OTP quirk), never paused.
    Pause,
    /// `false`: remove the breakpoint and drop its accumulator.
    Clear,
}

/// Whether the pattern key `pattern` selects every function the key `other`
/// selects, treating `$all$` / [`u32::MAX`] as the wildcard sentinels the
/// pattern-key encoding uses.
///
/// `{'_','_','_'}` covers everything, `{M,'_','_'}` covers every key in `M`,
/// `{M,F,'_'}` covers every arity of `M:F`, and a fully concrete key covers
/// only itself. This is the same relation [`covering_call_count_keys`] walks
/// from the concrete side; expressing it as a predicate lets a pattern
/// operation reach the narrower patterns and the concrete accumulators it
/// subsumes, which is what OTP's per-function breakpoints do for free.
fn pattern_key_covers(pattern: &MfaKey, other: &MfaKey) -> bool {
    (pattern.module == "$all$" || pattern.module == other.module)
        && (pattern.function == "$all$" || pattern.function == other.function)
        && (pattern.arity == u32::MAX || pattern.arity == other.arity)
}

/// Replace the part of one independently stored ordinary pattern surface
/// selected by `key`.
///
/// A wildcard operation subsumes narrower stored keys. A narrow `Disable`
/// stays as a tombstone so it can shadow a broader active wildcard on the
/// same surface without affecting the other ordinary surface.
fn replace_pattern_coverage(
    patterns: &mut std::collections::HashMap<MfaKey, MatchSpecValue>,
    key: &MfaKey,
    value: MatchSpecValue,
) {
    patterns.retain(|other, _| !pattern_key_covers(key, other));
    patterns.insert(key.clone(), value);
}

/// Resolve the most specific call-profile pattern covering `key`.
///
/// A `Disabled` entry is authoritative for its coverage and shadows broader
/// active or paused wildcards.
fn profile_pattern_state(
    patterns: &std::collections::HashMap<MfaKey, ProfilePatternState>,
    key: &MfaKey,
) -> Option<ProfilePatternState> {
    covering_call_count_keys(key)
        .into_iter()
        .find_map(|candidate| patterns.get(&candidate).copied())
}

fn profile_pattern_is_active(
    patterns: &std::collections::HashMap<MfaKey, ProfilePatternState>,
    key: &MfaKey,
) -> bool {
    matches!(
        profile_pattern_state(patterns, key),
        Some(ProfilePatternState::Active)
    )
}

fn profile_pattern_is_installed(
    patterns: &std::collections::HashMap<MfaKey, ProfilePatternState>,
    key: &MfaKey,
) -> bool {
    matches!(
        profile_pattern_state(patterns, key),
        Some(ProfilePatternState::Active | ProfilePatternState::Paused)
    )
}

fn profile_patterns_have_active(
    patterns: &std::collections::HashMap<MfaKey, ProfilePatternState>,
) -> bool {
    patterns
        .values()
        .any(|state| matches!(state, ProfilePatternState::Active))
}

/// The module-scope pattern key `{M,'_','_'}`.
fn module_scope_key(module: &str) -> MfaKey {
    MfaKey {
        module: module.to_string(),
        function: "$all$".to_string(),
        arity: u32::MAX,
    }
}

/// Forget every breakpoint class covering `module`, because `module`'s current
/// code was just (re)loaded.
///
/// OTP installs breakpoints on the functions that are loaded when
/// `trace_pattern/3` runs. `erts_set_trace_pattern`
/// (`erts/emulator/beam/erl_bif_trace.c`) reads `erts_active_code_ix()` and
/// hands it to `erts_bp_match_functions`, and the resulting breakpoint word
/// lives in each matched function's `ErtsCodeInfo`. Code loaded afterwards
/// carries no breakpoint from an already-installed pattern -- not even from the
/// `{'_','_','_'}` wildcard that `cprof:start/0`, `eprof`, `fprof` and `tprof`
/// all install. Reloading a module has the same effect from the other
/// direction: the breakpoints stayed on the code generation that was current at
/// pattern time, so the new generation starts clean.
///
/// Covering future loads is a separate, explicitly requested subject in OTP:
/// `trace_pattern(on_load, How, Flags)` takes the `MFA == am_on_load` branch,
/// which stores `on_load_trace_pattern_flags` on the session for the loader to
/// consult. DREAM accepts that subject and does nothing with it yet, so it is
/// not a way in either.
///
/// DREAM stores the pattern rather than materialising a breakpoint per loaded
/// function, so without this seam a stored wildcard would keep growing over
/// every module loaded later. Pruning at the load seam expresses the same fact
/// from the other side: after this call the module's functions carry no
/// breakpoint until a NEW pattern operation covers them. A broader wildcard that
/// is still installed is shadowed by a module-scope tombstone, which is exactly
/// how an explicit narrow `false` already shadows one.
///
/// # Panics
///
/// Panics if the current VM's `trace` `RwLock` is poisoned, i.e. a prior holder
/// of the write lock panicked while holding it.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn forget_module_breakpoints(module: &str) {
    let vm = trace_vm();
    let any_installed = vm.sessions_with_patterns.load(Ordering::Relaxed) != 0
        || vm.sessions_with_call_count.load(Ordering::Relaxed) != 0
        || vm.sessions_with_call_time.load(Ordering::Relaxed) != 0
        || vm.sessions_with_call_memory.load(Ordering::Relaxed) != 0
        || vm.sessions_with_on_load.load(Ordering::Relaxed) != 0;
    if !any_installed {
        return;
    }

    let mut map = vm.trace.write().unwrap();
    let mut transitions: Vec<(ArmedClasses, ArmedClasses)> = Vec::new();
    for reg in map.0.values_mut() {
        let before = ArmedClasses::sample(reg);

        forget_module_in_ordinary_surface(&mut reg.patterns, module);
        forget_module_in_ordinary_surface(&mut reg.local_patterns, module);
        // Meta patterns carry a tracer identity rather than a value with a
        // "no breakpoint" variant, so a module-scope tombstone cannot be
        // expressed on this surface. Dropping the module's own keys is the
        // whole of the pruning it can express; meta-event execution is not
        // implemented, so nothing observes the residual wildcard coverage.
        reg.meta_patterns.retain(|key, _| key.module != module);
        forget_module_in_profile_surface(&mut reg.call_count_patterns, module);
        forget_module_in_profile_surface(&mut reg.call_time_patterns, module);
        forget_module_in_profile_surface(&mut reg.call_memory_patterns, module);

        // The accumulators are per-function state behind the breakpoint that
        // just went away. OTP frees them with the breakpoint
        // (`beam_bp.c::consolidate_bp_data`), so a re-armed pattern starts from
        // zero rather than resuming the pre-load total.
        reg.call_counts.retain(|key, _| key.module != module);
        reg.call_times.retain(|key, _| key.module != module);
        reg.call_memories.retain(|key, _| key.module != module);

        // OTP's `set_on_load_trace_pattern` runs after the staging commit, so
        // the replay follows the prune within the same generation change: the
        // prune says this generation starts clean, and an on-load pattern is
        // the one thing entitled to arm it again.
        replay_on_load_pattern(reg, module);

        transitions.push((before, ArmedClasses::sample(reg)));
    }
    drop(map);

    for (before, after) in transitions {
        publish_armed_deltas(before, after);
    }
}

/// Retire selected call breakpoints when a module's code generation changes.
/// The selected pattern table is the only source of call routes, so a module
/// tombstone also prevents an earlier wildcard from tracing the new code.
#[cfg(feature = "term-heap-kernel-migration")]
pub fn forget_module_breakpoints(module: &str) {
    let vm = trace_vm();
    if vm.sessions_with_patterns.load(Ordering::Relaxed) == 0 {
        return;
    }
    let mut sessions = vm
        .trace
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    for registry in sessions.0.values_mut() {
        let before = ordinary_patterns_active(registry);
        forget_module_in_ordinary_surface(&mut registry.patterns, module);
        forget_module_in_ordinary_surface(&mut registry.local_patterns, module);
        if before && !ordinary_patterns_active(registry) {
            let _ = vm.sessions_with_patterns.fetch_update(
                Ordering::Relaxed,
                Ordering::Relaxed,
                |count| Some(count.saturating_sub(1)),
            );
        }
    }
    let generation = vm.selected_trace_pattern_generation.load(Ordering::Relaxed);
    vm.selected_trace_pattern_generation.store(
        generation
            .checked_add(1)
            .expect("selected trace-pattern generation exhausted"),
        Ordering::Release,
    );
}

/// Whether `reg` still holds an ordinary (global or local) call pattern that
/// installs a breakpoint. Mirrors the predicate `trace_session_destroy` uses to
/// retire the `sessions_with_patterns` fast-path counter.
fn ordinary_patterns_active(reg: &TraceRegistry) -> bool {
    reg.patterns
        .values()
        .chain(reg.local_patterns.values())
        .any(|value| !matches!(value, MatchSpecValue::Disable))
}

/// Drop `module`'s keys from one ordinary pattern surface, leaving a
/// module-scope `Disable` tombstone when a broader installed wildcard would
/// otherwise still cover it.
fn forget_module_in_ordinary_surface(
    patterns: &mut std::collections::HashMap<MfaKey, MatchSpecValue>,
    module: &str,
) {
    let shadowed = patterns
        .iter()
        .any(|(key, value)| key.module == "$all$" && !matches!(value, MatchSpecValue::Disable));
    patterns.retain(|key, _| key.module != module);
    if shadowed {
        patterns.insert(module_scope_key(module), MatchSpecValue::Disable);
    }
}

/// The call-profile analogue of [`forget_module_in_ordinary_surface`].
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn forget_module_in_profile_surface(
    patterns: &mut std::collections::HashMap<MfaKey, ProfilePatternState>,
    module: &str,
) {
    let shadowed = patterns.iter().any(|(key, state)| {
        key.module == "$all$" && !matches!(state, ProfilePatternState::Disabled)
    });
    patterns.retain(|key, _| key.module != module);
    if shadowed {
        patterns.insert(module_scope_key(module), ProfilePatternState::Disabled);
    }
}

/// Number of wildcard components in a pattern key: 3 for `{'_','_','_'}`, 0
/// for a concrete `{M,F,A}`. Because pattern keys are strictly prefix-shaped,
/// a key with more wildcards is never covered by one with fewer.
fn pattern_key_breadth(key: &MfaKey) -> u8 {
    u8::from(key.module == "$all$")
        + u8::from(key.function == "$all$")
        + u8::from(key.arity == u32::MAX)
}

/// Whether the function(s) named by `key` carry any breakpoint class in this
/// session's registry: a non-`Disable` local pattern, a retained meta pattern,
/// or an installed (active or paused) call-profile class.
///
/// OTP keeps ONE `GenericBp` per function and trace session, shared by the
/// `ERTS_BPF_LOCAL_TRACE`, `ERTS_BPF_META_TRACE`, `ERTS_BPF_COUNT`,
/// `ERTS_BPF_TIME_TRACE`, and `ERTS_BPF_MEM_TRACE` classes; a breakpoint whose
/// flags drop to zero is unlinked and freed by
/// `beam_bp.c::consolidate_bp_data`. Global (export) tracing lives on the
/// export entry's code info and is deliberately not part of this predicate.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn shared_breakpoint_exists(reg: &TraceRegistry, key: &MfaKey) -> bool {
    let local = surface_covering_pattern(&reg.local_patterns, key)
        .is_some_and(|(_, value)| !matches!(value, MatchSpecValue::Disable));
    let meta = covering_call_count_keys(key)
        .iter()
        .any(|candidate| reg.meta_patterns.contains_key(candidate));
    local
        || meta
        || profile_pattern_is_installed(&reg.call_count_patterns, key)
        || profile_pattern_is_installed(&reg.call_time_patterns, key)
        || profile_pattern_is_installed(&reg.call_memory_patterns, key)
}

/// The pattern-granular view of OTP's per-function shared breakpoint under
/// `key`: every stored key `key` covers on any breakpoint surface (plus `key`
/// itself), coarsest first, each paired with [`shared_breakpoint_exists`].
///
/// OTP applies `pause` / `restart` per matched function. DREAM stores prefix
/// patterns whose coverage sets nest as a tree, so a function's breakpoint
/// state is piecewise constant over the cells these keys delimit; deciding
/// each key once reproduces the per-function result exactly.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn shared_breakpoint_view(reg: &TraceRegistry, key: &MfaKey) -> Vec<(MfaKey, bool)> {
    let mut keys: Vec<&MfaKey> = reg
        .local_patterns
        .keys()
        .chain(reg.meta_patterns.keys())
        .chain(reg.call_count_patterns.keys())
        .chain(reg.call_time_patterns.keys())
        .chain(reg.call_memory_patterns.keys())
        .chain(std::iter::once(key))
        .filter(|other| pattern_key_covers(key, other))
        .collect();
    keys.sort_by(|a, b| {
        pattern_key_breadth(b)
            .cmp(&pattern_key_breadth(a))
            .then_with(|| (&a.module, &a.function, a.arity).cmp(&(&b.module, &b.function, b.arity)))
    });
    keys.dedup();
    keys.into_iter()
        .map(|refinement| {
            (
                refinement.clone(),
                shared_breakpoint_exists(reg, refinement),
            )
        })
        .collect()
}

/// Apply one breakpoint operation to a call-profile class's registry state.
///
/// OTP installs a breakpoint on each function the pattern matches, so a
/// pattern operation is really a bulk operation over the matched *functions*.
/// DREAM stores the pattern itself (so a wildcard need not enumerate every
/// loaded function at install time) and resolves coverage at count time.
/// Narrow state entries act as exclusions or overrides under broader patterns:
///
/// - `Set` arms `key` and zeroes every accumulator it covers. OTP zeroes on
///   *every* set, not only on `restart`: `set_function_break`'s
///   `common & ERTS_BPF_COUNT` arm runs `erts_atomic_set_nob(&bp->count->acount, 0)`
///   for any `count_op` other than `ERTS_BREAK_PAUSE`, and a freshly allocated
///   breakpoint starts at zero. Without this a second `cprof:start/0` in the
///   same VM reported the first run's calls plus the second run's.
/// - `Restart` re-arms and zeroes the class where it is installed.
/// - `Pause` changes the selected active coverage to `Paused`; the
///   accumulators stay readable, which is what `cprof:pause/0`,
///   `eprof:stop_profiling/0` and `tprof`'s pause-then-read sequence rely on.
/// - `Clear` installs a `Disabled` tombstone and drops selected accumulators
///   (`erts_clear_count_break` frees the whole breakpoint). The tombstone is
///   required when a narrow MFA is cleared under a broader active wildcard.
///
/// `Pause` and `Restart` share OTP's `GenericBp` rule, supplied as `shared`
/// (see [`shared_breakpoint_view`]): where this class is absent they install
/// nothing on a function with no breakpoint at all
/// (`set_function_break`'s "Do not insert a new breakpoint" early return),
/// but on a function that already carries another class they fall through to
/// "Initialize the new breakpoint data" and OR in the ACTIVE flag that
/// `erts_set_count_break` / `erts_set_time_break` / `erts_set_memory_break`
/// always pass. A `pause` on an absent class therefore materializes an ACTIVE
/// zeroed accumulator, never a paused one (verified on OTP 29.0.5).
///
/// Returns nothing; the caller compares the map's active-state presence before
/// and after to maintain the VM-level fast-path session counters.
fn apply_profile_breakpoint_op<V>(
    key: &MfaKey,
    op: ProfileBreakpointOp,
    shared: &[(MfaKey, bool)],
    patterns: &mut std::collections::HashMap<MfaKey, ProfilePatternState>,
    accumulators: &mut std::collections::HashMap<MfaKey, V>,
) {
    match op {
        ProfileBreakpointOp::Set => {
            patterns.retain(|other, _| !pattern_key_covers(key, other));
            patterns.insert(key.clone(), ProfilePatternState::Active);
            accumulators.retain(|k, _| !pattern_key_covers(key, k));
        }
        ProfileBreakpointOp::Restart | ProfileBreakpointOp::Pause => {
            let installed_becomes = if op == ProfileBreakpointOp::Pause {
                ProfilePatternState::Paused
            } else {
                ProfilePatternState::Active
            };
            // Decide every cell against the state before this operation, then
            // write coarsest first so a finer cell can shadow a coarser one.
            let decided: Vec<(&MfaKey, Option<ProfilePatternState>)> = shared
                .iter()
                .map(|(refinement, breakpoint_exists)| {
                    let state = match profile_pattern_state(patterns, refinement) {
                        Some(ProfilePatternState::Active | ProfilePatternState::Paused) => {
                            Some(installed_becomes)
                        }
                        Some(ProfilePatternState::Disabled) | None if *breakpoint_exists => {
                            Some(ProfilePatternState::Active)
                        }
                        Some(ProfilePatternState::Disabled) | None => None,
                    };
                    (refinement, state)
                })
                .collect();
            for (refinement, state) in decided {
                match state {
                    Some(state) => {
                        patterns.insert(refinement.clone(), state);
                    }
                    None if profile_pattern_is_installed(patterns, refinement) => {
                        patterns.insert(refinement.clone(), ProfilePatternState::Disabled);
                    }
                    None => {}
                }
            }
            if op == ProfileBreakpointOp::Restart {
                accumulators.retain(|k, _| !pattern_key_covers(key, k));
            }
        }
        ProfileBreakpointOp::Clear => {
            patterns.retain(|other, _| !pattern_key_covers(key, other));
            if matches!(
                profile_pattern_state(patterns, key),
                Some(ProfilePatternState::Active | ProfilePatternState::Paused)
            ) {
                patterns.insert(key.clone(), ProfilePatternState::Disabled);
            }
            accumulators.retain(|k, _| !pattern_key_covers(key, k));
        }
    }
}

/// Thin wrapper preserving the legacy 4-arg signature used by the unit tests
/// (which have no `ProcessTable` and therefore no export lookup). The match
/// count falls back to 1 in that case; the real BIF entry points call
/// [`apply_trace_pattern_body_with_exports`] with the live lookup so cprof /
/// dbg / direct `erlang:trace_pattern/3` get OTP's true match count.
#[cfg(all(test, not(feature = "term-heap-kernel-migration")))]
fn apply_trace_pattern_body(
    mfa: &Term,
    match_spec: &Term,
    flag_list: &Term,
    session_id: u64,
) -> Result<Term, Exception> {
    fn accept_test_match_spec(
        _: &Term,
        _: TraceMatchSpecTarget,
    ) -> Result<(), TraceMatchSpecValidationError> {
        Ok(())
    }

    apply_trace_pattern_body_with_exports(
        mfa,
        match_spec,
        flag_list,
        session_id,
        None,
        None,
        Some(accept_test_match_spec),
    )
}

/// `session_id` identifies which per-session registry to update.
/// Legacy `/3` callers pass `SESSION_DEFAULT`; session-scoped `/4` callers
/// pass the ID extracted from the `TraceSessionHandle` resource. `caller`
/// resolves the bare `meta` tracer for public BIFs. `exports` is the
/// loaded-module function table the match-count enumeration walks (`None` only
/// for the `#[cfg(test)]` wrapper above). `validator` is the sole trace-dialect
/// compiler capability installed by runtime assembly.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn apply_trace_pattern_body_with_exports(
    subject_term: &Term,
    match_spec: &Term,
    flag_list: &Term,
    session_id: u64,
    caller: Option<&DreamPid>,
    exports: Option<&std::sync::Arc<dyn dreamvm_bif_traits::ExportLookup>>,
    validator: Option<TraceMatchSpecValidator>,
) -> Result<Term, Exception> {
    let session_tracer = {
        let vm = trace_vm();
        let map = vm.trace.read().unwrap();
        if session_id == SESSION_DEFAULT {
            map.get(session_id)
                .and_then(|reg| reg.session_tracer.clone())
        } else {
            map.get(session_id)
                .ok_or_else(Exception::badarg_no_interner)?
                .session_tracer
                .clone()
        }
    };
    let mut pflags = parse_pattern_flag_list(flag_list, session_tracer.is_some())?;
    if matches!(&pflags.meta_tracer, Some(MetaTracer::Default))
        && let Some(tracer) = session_tracer.or_else(|| caller.cloned())
    {
        pflags.meta_tracer = Some(MetaTracer::Process(tracer));
    }
    let msv = parse_match_spec(match_spec)?;

    // `pause` and `restart` are profile operations only when a profile class
    // is selected. On a local, meta, or global trace surface OTP installs an
    // unconditional pattern for both atoms. Keep the raw operation available
    // for the profile state machine while publishing `Enable` to that second
    // surface. OTP carries the same distinction as an integer: `false` is
    // `on = 0`, `true` / `[]` / a compiled program is `ERTS_BREAK_SET` (1), and
    // `restart` / `pause` are the two larger `ERTS_BREAK_*` values
    // (`beam_bp.h:106`), which the `on_load` merge below reads as
    // "requested, but adds no profile class".
    let is_pause = matches!(match_spec.view(), ReprView::Atom(a) if a.atom().as_str() == "pause");
    let is_restart =
        matches!(match_spec.view(), ReprView::Atom(a) if a.atom().as_str() == "restart");
    let is_false = matches!(match_spec.view(), ReprView::Atom(a) if a.atom().as_str() == "false");

    // OTP validates flags first, then compiles a real match specification with
    // a dialect selected from the raw target, and only then validates and
    // dispatches the MFA, event, or on-load subject. Keep the compiler in
    // `dreamvm-ets` and invoke it through the typed capability supplied by the
    // layer-7 runtime. Bare constructed process tables cannot validate source
    // and therefore reject it instead of publishing an unchecked program.
    if let MatchSpecValue::MatchSpec(source) = &msv {
        let target = trace_match_spec_target(subject_term);
        let validate = validator.ok_or_else(Exception::badarg_no_interner)?;
        validate(source.as_term(), target).map_err(|error| match error {
            TraceMatchSpecValidationError::Invalid => Exception::badarg_no_interner(),
            TraceMatchSpecValidationError::SystemLimit => Exception::system_limit_no_interner(),
        })?;
    }

    // OTP rejects a compiled program paired only with a profiling breakpoint.
    // This check deliberately follows compilation, so Invalid/SystemLimit wins,
    // and precedes subject parsing, so a valid program reports `call_count`
    // even when the raw MFA is malformed. `true` and `[]` are short forms, not
    // compiled programs, and remain legal with profile-only flags.
    let profile_requested = pflags.call_count || pflags.call_time || pflags.call_memory;
    let meta_requested = pflags.meta_tracer.is_some();
    let profile_only = profile_requested && !pflags.local && !meta_requested;
    if matches!(msv, MatchSpecValue::MatchSpec(_)) && profile_only {
        return Err(trace_pattern_profile_source_badarg());
    }

    let subject = parse_trace_pattern_subject(subject_term)?;

    // `send` and `'receive'` name the session's message-event pattern, not a
    // function. A session holds exactly one slot per event class, so setting
    // or clearing it always matches exactly one entity and the answer is
    // always 1. Nothing here enumerates processes or functions.
    //
    // OTP source: `erl_bif_trace.c::trace_pattern` routes the `is_atom(MFA)`
    // case to `stage_trace_event_pattern`, which selects the session's
    // `send_tracing` / `receive_tracing` slot, calls `set_event_trace` or
    // `clear_event_trace` on it, and returns a literal `1`; the only other
    // result is `-1`, which the caller reports as `badarg`.
    //
    // `trace_sessions:init_group/2` in the OTP test suites asserts
    // `1 = trace:send(S, false, [])` before every trace group, so answering
    // anything else loses the whole group.
    //
    // Rejections come from the same arm's guard
    // (`if (is_global || flags.breakpoint || on > ERTS_BREAK_SET) goto error`):
    // the `global` scope option, every breakpoint option (`local`, `meta`,
    // `call_count`, `call_time`, `call_memory`, a `{meta, Tracer}` tuple), and
    // the `restart` / `pause` match-spec atoms, whose break operations sort
    // above `ERTS_BREAK_SET` (`beam_bp.h:104`).
    let event_is_receive = match &subject {
        TracePatternSubject::Send => Some(false),
        TracePatternSubject::Receive => Some(true),
        TracePatternSubject::Mfa { .. } | TracePatternSubject::OnLoad => None,
    };
    if let Some(is_receive) = event_is_receive {
        if pflags.global || pflags.breakpoint {
            return Err(Exception::badarg_no_interner());
        }
        if matches!(match_spec.view(), ReprView::Atom(a)
            if matches!(a.atom().as_str(), "restart" | "pause"))
        {
            return Err(Exception::badarg_no_interner());
        }
        let slot = match msv {
            MatchSpecValue::Disable => EventTracing {
                on: false,
                match_spec: None,
            },
            MatchSpecValue::Enable => EventTracing {
                on: true,
                match_spec: None,
            },
            MatchSpecValue::MatchSpec(ms) => EventTracing {
                on: true,
                match_spec: Some(ms),
            },
        };
        let vm = trace_vm();
        let mut map = vm.trace.write().unwrap();
        let reg = trace_registry_mut(&mut map, session_id)?;
        if is_receive {
            reg.recv_tracing = slot;
        } else {
            reg.send_tracing = slot;
        }
        return Ok(Term::int(1));
    }

    // `on_load` names no function, so it matches none and always answers 0
    // (`erl_bif_trace.c`'s `MFA == am_on_load` branch sets `matches = 0`
    // before returning). What it does instead is record the request on the
    // session, for the module-registration seam to replay.
    if matches!(&subject, TracePatternSubject::OnLoad) {
        let vm = trace_vm();
        let mut map = vm.trace.write().unwrap();
        let reg = trace_registry_mut(&mut map, session_id)?;
        let was_on = reg.on_load.is_on;
        change_on_load_pattern(
            &mut reg.on_load,
            &msv,
            &pflags,
            OnLoadRequest {
                off: is_false,
                adds_profile_classes: !is_false && !is_pause && !is_restart,
            },
        );
        let now_on = reg.on_load.is_on;
        drop(map);
        match (was_on, now_on) {
            (false, true) => on_load_session_delta(1),
            (true, false) => on_load_session_delta(-1),
            _ => {}
        }
        return Ok(Term::int(0));
    }

    let TracePatternSubject::Mfa {
        module: m_opt,
        function: f_opt,
        arity: a_opt,
    } = subject
    else {
        unreachable!("event and on-load subjects return above")
    };

    // The subject grammar admits every BEAM small integer, but only a
    // representable concrete arity can name a loaded function. `u32::MAX` is
    // DREAM's internal wildcard sentinel and must never be constructed from a
    // literal arity. OTP enumerates no functions and leaves every surface
    // untouched for these out-of-range values.
    let a_opt = match a_opt {
        Some(a) => match u32::try_from(a) {
            Ok(a) if a != u32::MAX => Some(a),
            _ => return Ok(Term::int(0)),
        },
        None => None,
    };

    // `trace_pattern/3` returns the count of functions the pattern matched. OTP
    // enumerates the target module's code-info function table (the exported
    // subset for the default `global` scope; ALL functions for `[local]` and
    // for the `[call_count]`/`[call_time]`/`[call_memory]` breakpoint flags --
    // confirmed against OTP 29.0.5: `trace_pattern({ordsets,'_','_'}, true, [])`
    // -> 23 exported, `[local]` and `[call_count]` -> 25 all) and applies the
    // breakpoint to each match. DREAM stores the wildcard once (the per-call
    // dispatch matches it correctly at every covered call site) and derives the
    // return value here from the loaded-module function table.
    //
    // Scope (`include_locals`): `[local]` or any breakpoint flag counts all
    // functions; the default `global` scope counts only exports.
    let include_locals = pflags.breakpoint;
    let match_count = compute_trace_pattern_count(
        exports,
        m_opt.as_deref(),
        f_opt.as_deref(),
        a_opt,
        include_locals,
    );
    if match_count == 0 {
        return Ok(Term::int(0));
    }

    let vm = trace_vm();
    let mut map = vm.trace.write().unwrap();
    let reg = trace_registry_mut(&mut map, session_id)?;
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

    let before = ArmedClasses::sample(reg);
    apply_pattern_to_registry(reg, &key, &msv, &pflags, is_pause, is_restart, is_false);
    let after = ArmedClasses::sample(reg);
    drop(map);
    publish_armed_deltas(before, after);

    Ok(Term::int(match_count as i64))
}

/// What one `trace_pattern(on_load, How, FlagList)` call asks of the stored
/// pattern, reduced from the raw `How` atom.
///
/// OTP encodes both bits in one integer `on`: `false` is 0, `true` / `[]` / a
/// compiled program is `ERTS_BREAK_SET` (1), and `restart` / `pause` are the
/// larger `ERTS_BREAK_*` values (`beam_bp.h:106`). The merge tests `on` for
/// truth to decide add-vs-remove, and separately tests `on == 1` to decide
/// whether the profile classes come along, so `pause` on an on-load pattern
/// keeps the classes it already had and adds none.
#[derive(Clone, Copy, Debug)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
struct OnLoadRequest {
    /// `How` was `false`: remove the named classes.
    off: bool,
    /// `How` was `true`, `[]`, or a match spec, so `call_count`, `call_time`
    /// and `call_memory` in the flag list take effect. `pause` and `restart`
    /// clear this while remaining "on".
    adds_profile_classes: bool,
}

/// Merge one `trace_pattern(on_load, ...)` request into the session's stored
/// on-load pattern.
///
/// A mirror of `change_on_load_trace_pattern` (`erl_bif_trace.c`), including
/// its four-way transition table, because the observable read-back through
/// `trace_info(on_load, _)` exposes every branch of it. The two match-spec
/// slots are stored separately and updated on different conditions, exactly as
/// OTP keeps `on_load_match_spec` (written when the request names `local` or
/// the global scope) apart from `on_load_meta_match_spec` (written when it
/// names `meta`, cleared when a global request replaces the whole pattern).
///
/// Measured against OTP 29.0.5; the transitions the differential pins include
/// `[local]` with a match spec followed by `[call_count]` leaving
/// `{traced, local}` and the spec intact while adding the counter, `pause`
/// leaving `{call_count, true}` where `false` clears it, and a later global
/// request replacing every breakpoint class at once.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn change_on_load_pattern(
    on_load: &mut OnLoadPattern,
    msv: &MatchSpecValue,
    pflags: &PatternFlags,
    request: OnLoadRequest,
) {
    // OTP stores the COMPILED program, which is NULL for `true`, `false`,
    // `pause` and `restart` alike, so all four clear whichever slot they touch.
    let source = match msv {
        MatchSpecValue::MatchSpec(source) => Some(source.clone()),
        MatchSpecValue::Enable | MatchSpecValue::Disable => None,
    };
    let wants_meta = pflags.meta_tracer.is_some();

    if pflags.local || !pflags.breakpoint {
        on_load.match_spec = source.clone();
    }
    if wants_meta {
        on_load.meta_match_spec = source;
        on_load.meta_tracer = pflags.meta_tracer.clone();
    } else if !pflags.breakpoint {
        on_load.meta_match_spec = None;
        on_load.meta_tracer = None;
    }

    match (on_load.breakpoint, pflags.breakpoint) {
        // Breakpoint trace -> breakpoint trace: merge class by class.
        (true, true) => {
            if request.off {
                on_load.local &= !pflags.local;
                on_load.meta &= !wants_meta;
                on_load.call_count &= !pflags.call_count;
                on_load.call_time &= !pflags.call_time;
                on_load.call_memory &= !pflags.call_memory;
                on_load.breakpoint = on_load.local
                    || on_load.meta
                    || on_load.call_count
                    || on_load.call_time
                    || on_load.call_memory;
                if !on_load.breakpoint {
                    on_load.is_on = false;
                }
            } else {
                on_load.local |= pflags.local;
                on_load.meta |= wants_meta;
                if request.adds_profile_classes {
                    on_load.call_count |= pflags.call_count;
                    on_load.call_time |= pflags.call_time;
                    on_load.call_memory |= pflags.call_memory;
                }
            }
        }
        // Global call trace -> global call trace: only the on/off bit moves.
        (false, false) => on_load.is_on = !request.off,
        // Breakpoint trace -> global call trace: a struct copy of the incoming
        // (all-false) breakpoint flags. A `false` global request against a
        // breakpoint pattern is a no-op on OTP, so it is one here.
        (true, false) => {
            if !request.off {
                on_load.breakpoint = false;
                on_load.local = false;
                on_load.meta = false;
                on_load.call_count = false;
                on_load.call_time = false;
                on_load.call_memory = false;
                on_load.is_on = true;
            }
        }
        // Global call trace -> breakpoint trace: replace outright.
        (false, true) => {
            if !request.off {
                on_load.local = pflags.local;
                on_load.meta = wants_meta;
                on_load.call_count = request.adds_profile_classes && pflags.call_count;
                on_load.call_time = request.adds_profile_classes && pflags.call_time;
                on_load.call_memory = request.adds_profile_classes && pflags.call_memory;
                on_load.breakpoint = on_load.local
                    || on_load.meta
                    || on_load.call_count
                    || on_load.call_time
                    || on_load.call_memory;
                on_load.is_on = on_load.breakpoint;
            }
        }
    }
}

/// Replay a session's stored on-load pattern over `module`, whose code has just
/// become current.
///
/// This is OTP's `set_on_load_trace_pattern` (`beam_bif_load.c:944`): for every
/// session carrying an on-load pattern it calls `erts_set_trace_pattern` with
/// `specified = 1` -- a module-scope `{M,'_','_'}` spec -- `on = 1`, and the
/// session's stored flags, match spec and meta tracer. It runs from
/// `staging_epilogue` AFTER `erts_commit_staging_code_ix`, which is why the
/// caller here runs it after the prune: the prune expresses "this generation
/// starts with no breakpoints", and the replay is the one thing that is allowed
/// to put some back.
///
/// The ordinary and meta surfaces share one match-spec value here, where OTP
/// carries two. The session keeps both, and `trace_info(on_load,
/// meta_match_spec)` reads the meta one back; what is collapsed is only the
/// value handed to the per-module meta record, which nothing evaluates while
/// meta events are retained rather than executed. When meta execution lands,
/// this call gains the second source.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn replay_on_load_pattern(reg: &mut TraceRegistry, module: &str) {
    if !reg.on_load.is_on {
        return;
    }
    let on_load = reg.on_load.clone();
    let pflags = PatternFlags {
        call_count: on_load.call_count,
        call_time: on_load.call_time,
        call_memory: on_load.call_memory,
        local: on_load.local,
        meta_tracer: if on_load.meta {
            on_load.meta_tracer.clone()
        } else {
            None
        },
        breakpoint: on_load.breakpoint,
        global: !on_load.breakpoint,
    };
    let msv = match on_load.match_spec {
        Some(source) => MatchSpecValue::MatchSpec(source),
        None => MatchSpecValue::Enable,
    };
    apply_pattern_to_registry(
        reg,
        &module_scope_key(module),
        &msv,
        &pflags,
        false,
        false,
        false,
    );
}

/// Which breakpoint classes a session still has armed.
///
/// The four VM-level fast-path counters
/// (`sessions_with_patterns`, `sessions_with_call_count`,
/// `sessions_with_call_time`, `sessions_with_call_memory`) count SESSIONS, not
/// patterns, so they move only on a session's 0->1 and 1->0 transitions. Every
/// registry mutation therefore has to be bracketed by a sample rather than
/// counted as it goes: a single `forget_module_breakpoints` call can drop a
/// session's last pattern and then have the on-load replay install a new one,
/// which is a net no-change that a per-step count would report as a spurious
/// decrement followed by a spurious increment.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
struct ArmedClasses {
    ordinary: bool,
    call_count: bool,
    call_time: bool,
    call_memory: bool,
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl ArmedClasses {
    fn sample(reg: &TraceRegistry) -> Self {
        Self {
            ordinary: ordinary_patterns_active(reg),
            call_count: profile_patterns_have_active(&reg.call_count_patterns),
            call_time: profile_patterns_have_active(&reg.call_time_patterns),
            call_memory: profile_patterns_have_active(&reg.call_memory_patterns),
        }
    }
}

/// `1` for an off->on transition, `-1` for on->off, `0` for no change.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn armed_delta(before: bool, after: bool) -> i64 {
    i64::from(after) - i64::from(before)
}

/// Publish the four session-counter transitions for one bracketed mutation.
///
/// Call with the write lock released: these touch VM-level atomics, not the
/// registry map.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn publish_armed_deltas(before: ArmedClasses, after: ArmedClasses) {
    for (delta, publish) in [
        (
            armed_delta(before.ordinary, after.ordinary),
            session_pattern_count_delta as fn(i64),
        ),
        (
            armed_delta(before.call_count, after.call_count),
            call_count_session_delta as fn(i64),
        ),
        (
            armed_delta(before.call_time, after.call_time),
            call_time_session_delta as fn(i64),
        ),
        (
            armed_delta(before.call_memory, after.call_memory),
            call_memory_session_delta as fn(i64),
        ),
    ] {
        if delta != 0 {
            publish(delta);
        }
    }
}

/// Publish one resolved pattern operation into a session's registry.
///
/// Shared by the two callers that resolve a pattern to a concrete key: the
/// `trace_pattern/3,4` MFA subject, which resolves `key` from the caller's
/// MFA spec, and the `on_load` replay at the module-registration seam, which
/// resolves it to `{M,'_','_'}` for the module whose code just became current.
/// OTP reaches the same publication from both directions -- `set_on_load_trace_pattern`
/// (`beam_bif_load.c`) calls `erts_set_trace_pattern` with `specified = 1` and
/// the session's stored on-load flags -- so the surfaces, the clear-conflicting-
/// class rules, and the fast-path session counters must not diverge between them.
///
/// `is_pause`, `is_restart` and `is_false` carry the raw match-spec atom that
/// `msv` alone cannot express: `pause` and `false` both classify as
/// [`MatchSpecValue::Disable`] but mean different things to a profile class.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn apply_pattern_to_registry(
    reg: &mut TraceRegistry,
    key: &MfaKey,
    msv: &MatchSpecValue,
    pflags: &PatternFlags,
    is_pause: bool,
    is_restart: bool,
    is_false: bool,
) {
    let call_count_flag = pflags.call_count;
    let call_time_flag = pflags.call_time;
    let call_memory_flag = pflags.call_memory;

    let trace_surface_msv = if is_pause || is_restart {
        MatchSpecValue::Enable
    } else {
        msv.clone()
    };

    // Global and local ordinary patterns are independent OTP breakpoint
    // classes. A global `false` clears only the global surface. Activating any
    // breakpoint class clears the global surface, while activating a global
    // pattern clears every local, meta, and profile class. A `false` carrying
    // breakpoint flags clears only the explicitly selected classes.
    //
    // OTP source: `erl_bif_trace.c::erts_bif_trace_pattern_helper` and
    // `beam_bp.c::set_function_break` keep `ERTS_BPF_GLOBAL_TRACE` and
    // `ERTS_BPF_LOCAL_TRACE` as separate bits and clear the conflicting bits
    // before setting a non-false operation.
    let global_pattern_requested = !pflags.breakpoint;
    let local_pattern_requested = pflags.local;
    let activating_breakpoint = pflags.breakpoint && !is_false;
    let clear_all_classes = global_pattern_requested && !is_false;
    if activating_breakpoint {
        replace_pattern_coverage(&mut reg.patterns, key, MatchSpecValue::Disable);
    }
    if global_pattern_requested {
        replace_pattern_coverage(&mut reg.patterns, key, trace_surface_msv.clone());
    }
    if local_pattern_requested {
        replace_pattern_coverage(&mut reg.local_patterns, key, trace_surface_msv.clone());
    }
    if clear_all_classes {
        replace_pattern_coverage(&mut reg.local_patterns, key, MatchSpecValue::Disable);
    }

    // Meta tracing is a separate OTP breakpoint class
    // (`ERTS_BPF_META_TRACE`). Retain the validated pattern and typed tracer in
    // its own table so it cannot activate ordinary call emission or ordinary
    // `trace_info(MFA, traced | match_spec)` read-back. Meta execution and its
    // dedicated read-back remain explicitly deferred.
    if let Some(meta_tracer) = pflags.meta_tracer.clone() {
        if is_false {
            reg.meta_patterns
                .retain(|other, _| !pattern_key_covers(key, other));
        } else {
            reg.meta_patterns.insert(
                key.clone(),
                MetaPattern {
                    match_spec: trace_surface_msv.clone(),
                    tracer: meta_tracer,
                },
            );
        }
    }

    // call_count / call_time / call_memory tracking: arm, restart, pause, or
    // clear. All three classes share `apply_profile_breakpoint_op`, which
    // carries the OTP semantics and the citations:
    //   trace_pattern(MFA, MatchSpec, [Class]) -- arm the breakpoint, ZERO it.
    //   trace_pattern(MFA, restart,   [Class]) -- zero + re-activate, never create.
    //   trace_pattern(MFA, pause,     [Class]) -- stop accumulating; stay readable.
    //   trace_pattern(MFA, false,     [Class]) -- remove the breakpoint + accumulator.
    //
    // `pause` and `false` both classify as `MatchSpecValue::Disable`, but they
    // differ for profile classes, so derive the operation from the raw atom.
    //
    // `pause` and `restart` consult the shared per-function breakpoint (OTP's
    // `GenericBp`), which the local and meta publications above have already
    // updated: `erts_set_trace_pattern` visits local, meta, count, time, and
    // memory in that order within one call, so `pause [local, call_count]` on
    // a fresh function first installs the local breakpoint and then
    // materializes an active counter. A pause or restart never changes which
    // functions carry a breakpoint, so one view serves all three classes.
    //
    // Each class also maintains its VM-level fast-path session counter
    // (`SESSIONS_WITH_CALL_COUNT` and friends), tracking the 0->1 and 1->0
    // transitions of the session's armed set.
    let breakpoint_op = match &msv {
        MatchSpecValue::Disable if is_pause => ProfileBreakpointOp::Pause,
        MatchSpecValue::Disable => ProfileBreakpointOp::Clear,
        MatchSpecValue::Enable if is_restart => ProfileBreakpointOp::Restart,
        MatchSpecValue::Enable | MatchSpecValue::MatchSpec(_) => ProfileBreakpointOp::Set,
    };
    // Installing any global trace pattern clears every local, meta, and
    // profile breakpoint first (`erts_clear_all_breaks`). Clearing a global
    // pattern with `false` does not touch those breakpoint surfaces.
    if clear_all_classes {
        reg.meta_patterns
            .retain(|other, _| !pattern_key_covers(key, other));
    }

    let shared = if matches!(
        breakpoint_op,
        ProfileBreakpointOp::Pause | ProfileBreakpointOp::Restart
    ) {
        shared_breakpoint_view(reg, key)
    } else {
        Vec::new()
    };

    if call_count_flag || clear_all_classes {
        apply_profile_breakpoint_op(
            key,
            if call_count_flag {
                breakpoint_op
            } else {
                ProfileBreakpointOp::Clear
            },
            &shared,
            &mut reg.call_count_patterns,
            &mut reg.call_counts,
        );
    }

    // call_time tracking: the `:eprof` substrate. eprof installs `[call_time]`
    // on the `{'_','_','_'}` wildcard, runs the workload, then `pause`s and
    // reads each MFA back with `trace_info(Mfa, call_time)`
    // (`tools/src/eprof.erl:482,628`). OTP zeroes the per-function accumulator
    // on every set (`set_function_break`'s `ERTS_BPF_TIME_TRACE` arm calls
    // `bp_hash_reset(&bp->time)`), so a second `eprof:profile/*` in the same VM
    // starts from zero rather than inheriting the first run's samples.
    if call_time_flag || clear_all_classes {
        apply_profile_breakpoint_op(
            key,
            if call_time_flag {
                breakpoint_op
            } else {
                ProfileBreakpointOp::Clear
            },
            &shared,
            &mut reg.call_time_patterns,
            &mut reg.call_times,
        );
    }

    // call_memory tracking: the OTP 27+ `tprof` `call_memory` type.
    // `tprof:profile(M, F, A, #{type => call_memory})` installs `[call_memory]`
    // on the `{'_','_','_'}` wildcard, runs the workload, then `pause`s and
    // reads each MFA back with `trace_info(Mfa, call_memory)`
    // (`tools/src/tprof.erl`). OTP zeroes on every set here too
    // (`set_function_break`'s `ERTS_BPF_MEM_TRACE` arm calls
    // `bp_hash_reset(&bp->memory)`).
    //
    // DREAM accounts both columns: the per-pid hit COUNT and the per-MFA heap
    // WORDS allocated (charged by the per-pid memory cursor in
    // `maybe_increment_call_memory` / `call_memory_return`, the call_time
    // allocated-words analogue). The function set + counts match C BEAM and the
    // Words are non-zero for allocating MFAs, so `tprof`'s `combine_trace` keeps
    // every function (it dropped them all when DREAM returned `{call_memory,
    // false}`, and the `Words > 0` filter dropped them when Words was 0).
    if call_memory_flag || clear_all_classes {
        apply_profile_breakpoint_op(
            key,
            if call_memory_flag {
                breakpoint_op
            } else {
                ProfileBreakpointOp::Clear
            },
            &shared,
            &mut reg.call_memory_patterns,
            &mut reg.call_memories,
        );
    }
}

/// Count the functions a `trace_pattern/3` MFA-spec matches, the integer the
/// BIF returns. Cold path: runs once at pattern-INSTALL time, never per call.
///
/// - Fully concrete `{M,F,A}`: 1 when the function is loaded (in the right
///   scope), else 0.
/// - `{M,F,'_'}`: every arity of `F` in `M`.
/// - `{M,'_','_'}`: every function in `M`.
/// - `{'_','_','_'}`: every function across all loaded modules (bounded note
///   below).
///
/// `include_locals` selects the scope: `false` (default `global`) counts only
/// exports; `true` (`[local]` / breakpoint flags) counts all functions.
///
/// When the export lookup is unavailable (the legacy no-process callers below),
/// falls back to 1 -- the prior behaviour -- so those paths do not regress to 0.
fn compute_trace_pattern_count(
    exports: Option<&std::sync::Arc<dyn dreamvm_bif_traits::ExportLookup>>,
    module: Option<&str>,
    function: Option<&str>,
    arity: Option<u32>,
    include_locals: bool,
) -> usize {
    let Some(exports) = exports else {
        // No process-table seam (legacy `erts_internal:trace_pattern/3,4` body
        // callers): keep the pre-enumeration return of 1 rather than report a
        // misleading 0. The public `erlang:*` + cprof/dbg paths thread the
        // lookup and get the true count.
        return 1;
    };

    // `{'_','_','_'}` (module = None) is the global wildcard every OTP profiler
    // installs -- `cprof:start/0`, `eprof`'s `?default_pattern`, `fprof`'s
    // `[local]` pattern and `tprof`'s `enable_pattern('_','_','_')`. OTP returns
    // the total function count across every loaded module, and Mix's
    // `profile.*` tasks print it verbatim as "Profile done over N matching
    // functions", so reporting 0 here is directly user-visible.
    //
    // The registry's tables are flat `(Module, Function, Arity)` sets, so the
    // global count is the table's length rather than a per-module enumeration.
    let module_atom = match module {
        Some(m) => match erly_symbols::Atom::from_utf8(m.as_bytes()) {
            Ok(a) => Some(a),
            Err(_) => return 0,
        },
        None => None,
    };
    let f_atom = match function {
        Some(f) => match erly_symbols::Atom::from_utf8(f.as_bytes()) {
            Ok(a) => Some(a),
            Err(_) => return 0,
        },
        None => None,
    };

    // One unified count over the scope-appropriate function table:
    //   `{M,F,A}`     -> arity-filtered, 0 or 1.
    //   `{M,F,'_'}`   -> every arity of F.
    //   `{M,'_','_'}` -> every function in M.
    //   `{'_','_','_'}` -> every function in every loaded module.
    exports.count_matching_functions(module_atom.as_ref(), f_atom.as_ref(), arity, include_locals)
}

/// Run the installed post-publication code barrier after a successful
/// `trace_pattern` publication.
///
/// OTP's `trace_pattern` patches breakpoints into code behind a scheduled code
/// barrier (`erl_bif_trace.c` schedules `smp_bp_finisher` through
/// `erts_schedule_code_barrier`), so a new pattern is honored by every
/// subsequent call, including calls made by code that was already running.
/// DREAM's registry publication above is immediate for interpreted code, but
/// native code regions re-check trace authorities only at region entry and at
/// guarded external-call sites. Bumping the VM's code-generation epoch here
/// fails those guards, deopting stale regions to the interpreter, which reads
/// the registry. Without this, a `trace_pattern` call made from inside a
/// compiled region (cprof-style setup followed by calls in the same caller)
/// left the remainder of that region uncounted and untraced.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn run_trace_code_barrier(
    table: &dreamvm_process::ResidentOps<'_>,
    result: &Result<Term, Exception>,
) {
    if result.is_ok()
        && let Some(barrier) = table.trace_code_barrier()
    {
        barrier();
    }
}

// ---------------------------------------------------------------------------
// erts_internal:trace_pattern/3 -- session-less legacy
// ---------------------------------------------------------------------------

/// `erts_internal:trace_pattern(MFA, MatchSpec, FlagList) -> integer()`.
///
/// Session-less legacy form.  Operates on `SESSION_DEFAULT`.
///
/// OTP source: `erl_bif_trace.c::erts_internal_trace_pattern_3`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(
    module = "erts_internal",
    name = "trace_pattern",
    arity = 3,
    cost = 4,
    wants_process = true
)]
pub fn bif_erts_internal_trace_pattern_3(
    caller: &DreamPid,
    mfa: Term,
    match_spec: Term,
    flag_list: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    let validator = table.trace_match_spec_validator();
    let result = apply_trace_pattern_body_with_exports(
        &mfa,
        &match_spec,
        &flag_list,
        SESSION_DEFAULT,
        Some(caller),
        table.export_lookup(),
        validator,
    );
    run_trace_code_barrier(table, &result);
    result
}

// ---------------------------------------------------------------------------
// erlang:trace/3 -- public API forwarder
// ---------------------------------------------------------------------------
//
// OTP's preloaded `erlang:trace/3` body forwards to `erts_internal:trace/3`.
// The inverse runtime retains this native public entry for direct callers.

/// `erlang:trace(PidPortSpec, How, FlagList) -> integer()`.
///
/// The public `:dbg:p` / `recon_trace` process-trace surface. `{tracer, Pid}`
/// in `FlagList` routes events to a dedicated tracer process (the
/// `recon_trace` model). OTP source: `erlang.erl:6679` ->
/// `erts_internal:trace(PidPortSpec, How, FlagList)`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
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
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    let how_bool = match how.view() {
        ReprView::Atom(a) if a.atom().as_str() == "true" => true,
        ReprView::Atom(a) if a.atom().as_str() == "false" => false,
        _ => return Err(Exception::badarg_no_interner()),
    };
    let parsed = parse_flag_list(&flag_list)?;
    if let Some(port) = &parsed.port_tracer {
        record_port_tracer(&pid_port_spec, port, how_bool);
    }
    if let Some((module, state)) = &parsed.module_tracer {
        record_module_tracer(&pid_port_spec, module.clone(), state, how_bool);
    }
    let count = apply_trace_spec(
        table,
        &pid_port_spec,
        parsed.flags,
        parsed.tracer,
        caller,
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
/// Session-scoped (OTP 27+). Routes to the live per-session registry identified
/// by `session`. Invalid and destroyed handles raise `badarg`; the legacy
/// default session is available only through `erts_internal:trace_pattern/3`.
///
/// OTP source: `kernel/src/trace.erl:950`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(
    module = "erts_internal",
    name = "trace_pattern",
    arity = 4,
    cost = 4,
    wants_process = true
)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn bif_erts_internal_trace_pattern_4_impl(
    caller: &DreamPid,
    session: Term,
    mfa: Term,
    match_spec: Term,
    flag_list: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    let session_id = live_session_id_from_term(&session)?;
    let validator = table.trace_match_spec_validator();
    let result = apply_trace_pattern_body_with_exports(
        &mfa,
        &match_spec,
        &flag_list,
        session_id,
        Some(caller),
        table.export_lookup(),
        validator,
    );
    run_trace_code_barrier(table, &result);
    result
}

// ---------------------------------------------------------------------------
// trace_info read-back
// ---------------------------------------------------------------------------

/// Common body for all `trace_info` forms.
///
/// `session_id` identifies which per-session registry to query.
/// Legacy `/2` callers pass `SESSION_DEFAULT`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn trace_info_body(
    table: Option<&mut dreamvm_process::ResidentOps<'_>>,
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
            let pid = p.clone();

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
                && let Some((flags, tracer)) = t.raw_process_trace_pair(&pid)
            {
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
            let exists = mfa_function_exists(table.as_deref(), &key);
            trace_info_mfa_item_with_key(&item_name, &key, session_id, exists)
        }

        ReprView::Atom(a) if matches!(a.atom().as_str(), "new" | "new_processes") => {
            let vm = trace_vm();
            let map = vm.trace.read().unwrap();
            let (flags, tracer) = map.new_process_trace(session_id);
            trace_info_pid_item(&item_name, flags, tracer)
        }

        ReprView::Atom(a) if matches!(a.atom().as_str(), "send" | "receive") => {
            // OTP: only `match_spec` is a valid item for send/receive event
            // patterns (`erl_bif_trace.c::trace_info_event`; any other key is
            // badarg). The answer reads the session's single event slot:
            // `false` when the slot is off, the stored match-spec list when it
            // carries one, and the atom `true` for an on slot with no
            // match-spec -- which is also every session's starting state, so a
            // session that never called `trace:send/3` answers `true`, not
            // `false`.
            //
            // Measured against OTP 29.0.5 on a fresh session:
            //   trace:info(S, send, match_spec)     -> {match_spec,true}
            //   after trace:send(S, false, [])      -> {match_spec,false}
            //   after trace:send(S, [{['_','_'],[],[]}], [])
            //                                       -> {match_spec,[{['_','_'],[],[]}]}
            if item_name != "match_spec" {
                return Err(Exception::badarg_no_interner());
            }
            let is_receive = a.atom().as_str() == "receive";
            let event = {
                let vm = trace_vm();
                let map = vm.trace.read().unwrap();
                map.get(session_id)
                    .map(|reg| {
                        if is_receive {
                            reg.recv_tracing.clone()
                        } else {
                            reg.send_tracing.clone()
                        }
                    })
                    .unwrap_or_default()
            };
            let ms_val = match (event.on, event.match_spec) {
                (false, _) => atom_named("false"),
                (true, Some(ms)) => ms.into_term(),
                (true, None) => atom_named("true"),
            };
            Ok(Term::tuple(vec![atom_named("match_spec"), ms_val]))
        }

        ReprView::Atom(a) if a.atom().as_str() == "on_load" => {
            let on_load = {
                let vm = trace_vm();
                let map = vm.trace.read().unwrap();
                map.get(session_id)
                    .map(|reg| reg.on_load.clone())
                    .unwrap_or_default()
            };
            trace_info_on_load_item(item, &item_name, &on_load)
        }

        ReprView::Atom(_) => Ok(Term::tuple(vec![item.clone(), atom_undefined()])),

        _ => Err(Exception::badarg_no_interner()),
    }
}

/// `erts_internal:trace_info(any, PidPortFuncEvent, session)` -- the
/// `trace:session_info/1` enumeration probe (OTP 27+).
///
/// Returns `{session, List}` where `List` is the set of sessions matching the
/// target, each as `{Name, Index}`:
///   - `any`         -> every custom session, then `{legacy, default}` (the
///     default session always exists).
///   - a `Pid`       -> every custom session that traces that pid.
///   - an `{M,F,A}`  -> every custom session with an active call pattern on it.
///   - anything else (or an untraced target) -> `[]`.
///
/// The legacy default session is reported as `{legacy, default}` only for the
/// `any` (enumerate-all) form, matching OTP -- a pid/MFA probe lists only the
/// custom sessions that actually trace it.
///
/// OTP source: `erts/emulator/beam/erl_bif_trace.c::erts_internal_trace_info_3`
/// (`am_session` item) -> `build_trace_sessions_term`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn trace_info_session_list(target: &Term) -> Term {
    let vm = trace_vm();
    let map = vm.trace.read().unwrap();

    let pairs: Vec<(String, u64)> = match target.view() {
        ReprView::Atom(a) if a.atom().as_str() == "any" => {
            let mut list = map.all_custom_sessions();
            // The default session always exists; OTP appends it as the
            // distinguished `{legacy, default}` entry on the enumerate-all path.
            list.push(("legacy".to_string(), u64::MAX));
            list
        }
        ReprView::Pid(p) => map.custom_sessions_tracing(p),
        ReprView::Tuple(elems) if elems.len() == 3 => match parse_trace_pattern_subject(target) {
            Ok(TracePatternSubject::Mfa {
                module: Some(m),
                function: Some(f),
                arity: Some(a),
            }) if u32::try_from(a).is_ok_and(|a| a != u32::MAX) => {
                let key = MfaKey {
                    module: m,
                    function: f,
                    arity: a as u32,
                };
                map.custom_sessions_with_pattern(&key)
            }
            _ => Vec::new(),
        },
        _ => Vec::new(),
    };

    // Build the proper list, preserving ascending-session order (fold over the
    // reversed vec so the first pair ends up at the head).
    let list = pairs
        .into_iter()
        .rev()
        .map(|(name, index)| {
            // The default session's sentinel index (`u64::MAX`) maps to the
            // `{legacy, default}` shape; every custom session is `{Name, Index}`.
            if index == u64::MAX {
                Term::tuple(vec![atom_named("legacy"), atom_named("default")])
            } else {
                Term::tuple(vec![atom_named(&name), Term::int(index as i64)])
            }
        })
        .fold(Term::nil(), |tail, e| Term::cons(e, tail));

    Term::tuple(vec![atom_named("session"), list])
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn trace_info_pid_item(
    item: &str,
    flags: u32,
    tracer: Option<DreamPid>,
) -> Result<Term, Exception> {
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
            Some(pid) => Term::pid(pid),
            None => term_nil(),
        },
        _ => atom_undefined(),
    };
    Ok(Term::tuple(vec![atom_named(item), value]))
}

/// Whether `key` names a function that EXISTS on this VM, DREAM's answer to
/// OTP's `erts_find_local_func(mfa)` probe in
/// `erts/emulator/beam/erl_bif_trace.c::function_is_traced`.
///
/// A function exists when some loaded module defines it (exported OR local --
/// `trace_info({M,F,A}, _)` answers `false`, not `undefined`, for a private
/// function of a loaded module) or when a native BIF provides it. The second
/// half matters because DREAM serves whole modules natively without ever
/// loading their `.beam`: `io:format/2` is a `#[bif]`, so it is a function that
/// exists even though no loaded module defines it, and OTP -- which does load
/// `io.beam` -- answers `false` for it.
///
/// Without a process-table seam (the internal `erts_internal:trace_info/3`
/// body callers and unit tests) there is nothing to ask, so the answer is
/// "exists": reporting `undefined` for every target would be worse than the
/// pre-existing `false`. The public `erlang:trace_info/2` path always threads
/// the lookup.
///
/// A non-concrete key (a `'_'` component, which reaches here only through the
/// internal callers) is never resolvable to one function, so it too is treated
/// as existing and falls through to the pattern read-back below.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn mfa_function_exists(table: Option<&dreamvm_process::ResidentOps<'_>>, key: &MfaKey) -> bool {
    if key.module == "$unknown$" || key.function == "$unknown$" || key.arity == u32::MAX {
        return true;
    }
    let Ok(module) = Atom::from_utf8(key.module.as_bytes()) else {
        return false;
    };
    let Ok(function) = Atom::from_utf8(key.function.as_bytes()) else {
        return false;
    };
    if crate::process::is_builtin_atoms(&module, &function, key.arity) {
        return true;
    }
    let Some(exports) = table.and_then(|t| t.export_lookup()) else {
        return true;
    };
    exports.count_matching_functions(Some(&module), Some(&function), Some(key.arity), true) > 0
}

/// Every `trace_info/2` item defined for an `{M,F,A}` target.
///
/// OTP validates the item BEFORE it looks the function up
/// (`erts_internal_trace_info_3` rejects an unknown key with `badarg`, then
/// `trace_info_func` decides between `undefined` and a value), so an unknown
/// item raises `badarg` for a nonexistent function exactly as it does for a
/// loaded one.
const MFA_TRACE_INFO_ITEMS: [&str; 8] = [
    "traced",
    "match_spec",
    "meta",
    "meta_match_spec",
    "call_count",
    "call_time",
    "call_memory",
    "all",
];

/// Answer one `trace_info({M,F,A}, Item)` query.
///
/// `function_exists` is the caller's answer to OTP's
/// `erts_find_local_func(mfa)` probe (`erl_bif_trace.c::function_is_traced`):
/// when no loaded module defines the function and no native BIF provides it,
/// every item answers `undefined`, which is what separates "there is no such
/// function" from "this function carries no breakpoint" (`false`) and from
/// "it is armed and has not been called" (`0`).
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn trace_info_mfa_item_with_key(
    item: &str,
    key: &MfaKey,
    session_id: u64,
    function_exists: bool,
) -> Result<Term, Exception> {
    if !MFA_TRACE_INFO_ITEMS.contains(&item) {
        return Err(Exception::badarg_no_interner());
    }
    if !function_exists {
        return Ok(Term::tuple(vec![atom_named(item), atom_undefined()]));
    }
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
            // A concrete MFA is "counted" if its exact key OR any covering
            // wildcard key (`M:_/_`, `M:F/_` would never reach here as a read
            // target, but `{'_','_','_'}` and `M:'_'/'_'` patterns must) is
            // installed. cprof installs the `{'_','_','_'}` wildcard and then
            // reads back per-MFA with `trace_info({M,F,A}, call_count)`, so the
            // read must consult the most-specific covering state, not just the
            // exact key. The accumulator always lives on the concrete key (see
            // `maybe_increment_call_count`). A paused breakpoint remains
            // readable, while a disabled exact entry shadows a broader active
            // wildcard.
            let vm = trace_vm();
            let map = vm.trace.read().unwrap();
            match map.get(session_id) {
                Some(reg) if profile_pattern_is_installed(&reg.call_count_patterns, key) => {
                    let count = reg.call_counts.get(key).copied().unwrap_or(0);
                    Term::int(count as i64)
                }
                _ => atom_named("false"),
            }
        }
        "call_time" => {
            // Return the per-pid call-time accumulators for the given MFA.
            //
            // OTP semantics (`trace_info({M,F,A}, call_time)`, verified against
            // escript on OTP 29.0.5):
            //   - `{call_time, [{Pid, Count, Sec, USec}, ...]}` when timing is
            //     enabled for this MFA and at least one call was recorded.
            //   - `{call_time, []}` when timing is enabled but no calls have
            //     been recorded yet (e.g. just after `restart`, or a matched
            //     function never entered during the profiling window).
            //   - `{call_time, false}` when timing is NOT enabled for this MFA.
            //
            // `eprof.erl::collect_bpdf` (`tools/src/eprof.erl:667-681`) branches
            // on exactly the `[]` / `Data` / `false` trichotomy.
            //
            // A concrete MFA is timed when its most-specific covering state is
            // active or paused. eprof installs the `{'_','_','_'}` wildcard and
            // pauses it before collecting, so paused state remains readable.
            // A narrow disabled state shadows that wildcard. The accumulator
            // always lives on the concrete key (see `call_time_enter`).
            //
            // OTP source: `erl_bif_trace.c::trace_info_func` case `am_call_time`
            // -> `erts_build_timem_info` (`beam_bp.c`) builds the per-pid list.
            let vm = trace_vm();
            let map = vm.trace.read().unwrap();
            match map.get(session_id) {
                Some(reg) if profile_pattern_is_installed(&reg.call_time_patterns, key) => {
                    match reg.call_times.get(key) {
                        Some(per_pid) if !per_pid.is_empty() => {
                            let elems: Vec<Term> = per_pid
                                .iter()
                                .map(|(pid, acc)| {
                                    let sec = acc.time_us / 1_000_000;
                                    let usec = acc.time_us % 1_000_000;
                                    Term::tuple(vec![
                                        Term::pid(pid.clone()),
                                        Term::int(acc.count as i64),
                                        Term::int(sec as i64),
                                        Term::int(usec as i64),
                                    ])
                                })
                                .collect();
                            // Build the proper list from the per-pid tuples.
                            elems
                                .into_iter()
                                .rev()
                                .fold(Term::nil(), |tail, e| Term::cons(e, tail))
                        }
                        // Enabled (or paused) but no recorded calls -> [].
                        _ => Term::nil(),
                    }
                }
                _ => atom_named("false"),
            }
        }
        "call_memory" => {
            // Return the per-pid call-memory accumulators for the given MFA.
            //
            // OTP semantics (`trace_info({M,F,A}, call_memory)`):
            //   - `{call_memory, [{Pid, Count, Words}, ...]}` when memory
            //     tracking is enabled for this MFA and at least one call was
            //     recorded.
            //   - `{call_memory, []}` when enabled but no calls recorded yet.
            //   - `{call_memory, false}` when memory tracking is NOT enabled.
            //
            // `tprof`'s `combine_trace({call_memory, Mem})` folds the list; a
            // `false` is mapped to `fail` and DROPS the function (the silent-
            // divergence symptom this read-back closes), and a `Words = 0` entry
            // is dropped by tprof's `Words > 0` filter. Both the `Count` column
            // (OTP-exact) and the `Words` column (heap words allocated inside
            // the MFA, charged by the per-pid memory cursor) are reported. The
            // coverage check spans the active + paused key sets (tprof pauses
            // before collecting), mirroring call_time.
            //
            // OTP source: `erl_bif_trace.c::trace_info_func` case
            // `am_call_memory` -> `erts_build_mem_info` (`beam_bp.c`).
            let vm = trace_vm();
            let map = vm.trace.read().unwrap();
            match map.get(session_id) {
                Some(reg) if profile_pattern_is_installed(&reg.call_memory_patterns, key) => {
                    match reg.call_memories.get(key) {
                        Some(per_pid) if !per_pid.is_empty() => {
                            let elems: Vec<Term> = per_pid
                                .iter()
                                .map(|(pid, acc)| {
                                    Term::tuple(vec![
                                        Term::pid(pid.clone()),
                                        Term::int(acc.count as i64),
                                        Term::int(acc.words as i64),
                                    ])
                                })
                                .collect();
                            elems
                                .into_iter()
                                .rev()
                                .fold(Term::nil(), |tail, e| Term::cons(e, tail))
                        }
                        // Enabled (or paused) but no recorded calls -> [].
                        _ => Term::nil(),
                    }
                }
                _ => atom_named("false"),
            }
        }
        "traced" => trace_info_mfa_traced(key, session_id),
        "match_spec" => trace_info_mfa_match_spec(key, session_id),
        // DREAM retains meta breakpoints separately from ordinary call
        // patterns, but does not execute or expose that retained state yet.
        // OTP returns the meta tracer and its source here; keep the current
        // read-back gap explicit without polluting `traced` / `match_spec`.
        "meta" | "meta_match_spec" => atom_named("false"),
        // `all` aggregates the per-item read-backs in OTP's exact order, or the
        // bare atom `false` when the function is wholly untraced.
        "all" => return trace_info_mfa_all(key, session_id),
        // Unreachable: the item was validated against MFA_TRACE_INFO_ITEMS above.
        _ => return Err(Exception::badarg_no_interner()),
    };
    Ok(Term::tuple(vec![atom_named(item), value]))
}

/// Resolve the call-trace pattern covering `key` in `session_id`, if any.
///
/// Returns `(MatchSpecValue, is_local)` for the covering pattern, or `None`
/// when no active (non-`Disable`) pattern covers the MFA. Uses the same
/// wildcard precedence as the call-site dispatch ([`registry_mfa_pattern`]).
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn resolve_mfa_pattern(key: &MfaKey, session_id: u64) -> Option<(MatchSpecValue, bool)> {
    let vm = trace_vm();
    let map = vm.trace.read().unwrap();
    let reg = map.get(session_id)?;
    let (covering_key, is_local) = covering_pattern_key(reg, key)?;
    let surface = if is_local {
        &reg.local_patterns
    } else {
        &reg.patterns
    };
    Some((surface.get(&covering_key)?.clone(), is_local))
}

/// Find the stored pattern key that covers `key`, mirroring the precedence in
/// [`registry_mfa_pattern`] (exact, then `M:F/_`, then `M:_/_`, then
/// `_:_/_`). Local patterns take precedence over global patterns. A
/// `Disable` tombstone shadows broader entries on its own surface, then lookup
/// falls through to the other surface. Returns `(key, is_local)` only for an
/// active pattern.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn covering_pattern_key(reg: &TraceRegistry, key: &MfaKey) -> Option<(MfaKey, bool)> {
    if let Some((covering_key, value)) = surface_covering_pattern(&reg.local_patterns, key)
        && !matches!(value, MatchSpecValue::Disable)
    {
        return Some((covering_key, true));
    }
    if let Some((covering_key, value)) = surface_covering_pattern(&reg.patterns, key)
        && !matches!(value, MatchSpecValue::Disable)
    {
        return Some((covering_key, false));
    }
    None
}

/// Resolve one independently stored ordinary pattern surface.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn surface_covering_pattern<'a>(
    patterns: &'a std::collections::HashMap<MfaKey, MatchSpecValue>,
    key: &MfaKey,
) -> Option<(MfaKey, &'a MatchSpecValue)> {
    let candidates = [
        key.clone(),
        MfaKey {
            module: key.module.clone(),
            function: key.function.clone(),
            arity: u32::MAX,
        },
        MfaKey {
            module: key.module.clone(),
            function: "$all$".to_string(),
            arity: u32::MAX,
        },
        MfaKey {
            module: "$all$".to_string(),
            function: "$all$".to_string(),
            arity: u32::MAX,
        },
    ];
    candidates
        .into_iter()
        .find_map(|candidate| patterns.get(&candidate).map(|value| (candidate, value)))
}

/// `trace_info(MFA, traced)` value: `local` / `global` / `false`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn trace_info_mfa_traced(key: &MfaKey, session_id: u64) -> Term {
    match resolve_mfa_pattern(key, session_id) {
        Some((_, true)) => atom_named("local"),
        Some((_, false)) => atom_named("global"),
        None => atom_named("false"),
    }
}

/// `trace_info(MFA, match_spec)` value: the stored match-spec list, `[]` when
/// the function is traced with no spec (plain `true`), or `false` when
/// untraced. Matches OTP's `am_match_spec` read-back.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn trace_info_mfa_match_spec(key: &MfaKey, session_id: u64) -> Term {
    match resolve_mfa_pattern(key, session_id) {
        // `trace_pattern(MFA, true, _)` -> Enable -> read back `[]` (OTP returns
        // the empty match-spec list, not the atom `true`).
        Some((MatchSpecValue::Enable, _)) => term_nil(),
        Some((MatchSpecValue::MatchSpec(ms), _)) => ms.into_term(),
        // Disable is filtered out by resolve_mfa_pattern (returns None).
        Some((MatchSpecValue::Disable, _)) | None => atom_named("false"),
    }
}

/// `trace_info(MFA, all)` value: OTP returns either the bare atom `false` (the
/// function is wholly untraced -- no call pattern, no breakpoint) or the
/// ordered item list `[{traced,_},{match_spec,_},{meta,_},{meta_match_spec,_},
/// {call_memory,_},{call_time,_},{call_count,_}]`.
///
/// OTP source: `erl_bif_trace.c::trace_info_func` `am_all` branch builds the
/// list in this exact order via repeated CONS.
/// `trace_info(on_load, Item)` -- read back a session's deferred pattern.
///
/// `on_load` is a pseudo-function, so the answers describe the stored request
/// rather than any breakpoint. Two shapes of OTP's are load-bearing here and
/// both are pinned by the differential:
///
///   - With NO on-load pattern installed, EVERY item answers `{Item, false}`,
///     including `all` and an item name that is otherwise `badarg`.
///     `trace_info_on_load` (`erl_bif_trace.c:2319`) returns before its
///     `switch`, so the item is never validated on that path.
///   - `all` reports FIVE items, not seven: `traced`, `match_spec`, `meta`,
///     `meta_match_spec` and `call_count`. `call_time` and `call_memory` are
///     readable individually and absent from `all`, which the same function's
///     `am_all` arm builds by hand.
///
/// Measured against OTP 29.0.5 rather than inferred; the differential asserts
/// the oracle's own answers before comparing.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn trace_info_on_load_item(
    item: &Term,
    item_name: &str,
    on_load: &OnLoadPattern,
) -> Result<Term, Exception> {
    let answer = |value: Term| Ok(Term::tuple(vec![item.clone(), value]));
    if !on_load.is_on {
        return answer(atom_named("false"));
    }

    // A stored source is reported as its own list; an unconditional request
    // reports `[]`, the empty match spec OTP's `true` short form stands for.
    let source_or_empty = |source: &Option<OffHeapTerm>| match source {
        Some(source) => source.as_term().clone(),
        None => Term::nil(),
    };
    let traced = if !on_load.breakpoint {
        atom_named("global")
    } else if on_load.local {
        atom_named("local")
    } else {
        atom_named("false")
    };
    let match_spec = if !on_load.breakpoint || on_load.local {
        source_or_empty(&on_load.match_spec)
    } else {
        atom_named("false")
    };
    // OTP asserts the tracer is set whenever the meta flag is
    // (`trace_info_on_load`'s `am_meta` arm), so a missing one is a DREAM
    // bookkeeping bug rather than an OTP-reachable state; report `false`
    // rather than inventing an identity.
    let meta = match (on_load.meta, &on_load.meta_tracer) {
        (true, Some(MetaTracer::Process(pid))) => Term::pid(pid.clone()),
        (true, Some(MetaTracer::Port(port))) => Term::port(port.clone()),
        (true, Some(MetaTracer::Module { module, state })) => {
            Term::tuple(vec![Term::atom(module.clone()), state.as_term().clone()])
        }
        _ => atom_named("false"),
    };
    let meta_match_spec = if on_load.meta {
        source_or_empty(&on_load.meta_match_spec)
    } else {
        atom_named("false")
    };
    let flag = |on: bool| atom_named(if on { "true" } else { "false" });

    match item_name {
        "traced" => answer(traced),
        "match_spec" => answer(match_spec),
        "meta" => answer(meta),
        "meta_match_spec" => answer(meta_match_spec),
        "call_count" => answer(flag(on_load.call_count)),
        "call_time" => answer(flag(on_load.call_time)),
        "call_memory" => answer(flag(on_load.call_memory)),
        "all" => answer(
            [
                Term::tuple(vec![atom_named("traced"), traced]),
                Term::tuple(vec![atom_named("match_spec"), match_spec]),
                Term::tuple(vec![atom_named("meta"), meta]),
                Term::tuple(vec![atom_named("meta_match_spec"), meta_match_spec]),
                Term::tuple(vec![atom_named("call_count"), flag(on_load.call_count)]),
            ]
            .into_iter()
            .rev()
            .fold(Term::nil(), |tail, head| Term::cons(head, tail)),
        ),
        _ => Err(Exception::badarg_no_interner()),
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn trace_info_mfa_all(key: &MfaKey, session_id: u64) -> Result<Term, Exception> {
    // Compute each sub-item via the existing per-item resolvers.
    let traced = trace_info_mfa_traced(key, session_id);
    let match_spec = trace_info_mfa_match_spec(key, session_id);
    let call_count = trace_info_mfa_item_with_key("call_count", key, session_id, true)?;
    let call_time = trace_info_mfa_item_with_key("call_time", key, session_id, true)?;
    let call_memory = trace_info_mfa_item_with_key("call_memory", key, session_id, true)?;

    // `false` for every column means the function is wholly untraced: OTP
    // collapses that to the bare atom `false`.
    let untraced = is_false_atom(&traced)
        && is_pair_false(&call_count)
        && is_pair_false(&call_time)
        && is_pair_false(&call_memory);
    if untraced {
        return Ok(Term::tuple(vec![atom_named("all"), atom_named("false")]));
    }

    let pair = |k: &str, v: Term| Term::tuple(vec![atom_named(k), v]);
    let items = vec![
        pair("traced", traced),
        pair("match_spec", match_spec),
        pair("meta", atom_named("false")),
        pair("meta_match_spec", atom_named("false")),
        // call_count/call_time/call_memory resolvers already return the
        // `{item, Value}` pair tuple, so reuse them directly.
        call_memory,
        call_time,
        call_count,
    ];
    let list = items
        .into_iter()
        .rev()
        .fold(term_nil(), |tail, e| Term::cons(e, tail));
    Ok(Term::tuple(vec![atom_named("all"), list]))
}

/// True when `t` is the atom `false`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn is_false_atom(t: &Term) -> bool {
    matches!(t.view(), ReprView::Atom(a) if a.atom().as_str() == "false")
}

/// True when `t` is a `{item, false}` 2-tuple (the untraced read-back shape for
/// `call_count` / `call_time` / `call_memory`).
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn is_pair_false(t: &Term) -> bool {
    if let ReprView::Tuple(elems) = t.view()
        && elems.len() == 2
    {
        return is_false_atom(&elems[1]);
    }
    false
}

/// `erts_internal:trace_info(Target, Item) -> {Item, Value}`.
///
/// Two-argument form (legacy, session-less).
#[cfg(not(feature = "term-heap-kernel-migration"))]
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
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    trace_info_body(Some(table), &target, &item, SESSION_DEFAULT)
}

/// `erlang:trace_info(Target, Item) -> {Item, Value}`.
///
/// Direct BIF surface under the `erlang:` module.
///
/// OTP source: `erlang.erl::trace_info/2` (NIF stub forwarding to
/// `erl_bif_trace.c::trace_info_2`).
#[cfg(not(feature = "term-heap-kernel-migration"))]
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
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    trace_info_body(Some(table), &target, &item, SESSION_DEFAULT)
}

// ---------------------------------------------------------------------------
// erlang:trace_delivered/1
// ---------------------------------------------------------------------------

/// `erlang:trace_delivered(Tracee) -> Ref`.
///
/// The scheduler barrier waits for current call/send trace producers before
/// delivering the marker. Pinned OTP sends the marker only after its scheduler
/// delivery barrier has completed.
///
/// OTP source: `erlang.erl::trace_delivered/1` (NIF in OTP 27+).
/// Selected `erlang:trace_delivered(Tracee) -> Ref`.
///
/// `Tracee` is exactly `all` or a current or former PID from this VM. The body
/// returns one fresh canonical reference and stages a rootless post-call
/// effect. Only after that return commits does the scheduler fan a barrier
/// token to every physical scheduler. The eventual SYSTEM marker preserves the
/// caller's sequential-trace token and uses the same reference returned here.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "trace_delivered",
    arity = 1,
    cost = 2,
    wants_process = true
)]
pub fn bif_trace_delivered_selected<'call>(
    _caller: &dreamvm_term::Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut dreamvm_process::ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let target = match args.with_term_ref(0, |value| {
        if let Some(atom) = value.as_atom()? {
            return Ok((atom.as_str() == "all").then_some(SelectedTraceDeliveredTarget::All));
        }
        Ok(value
            .with_pid(Clone::clone)?
            .map(SelectedTraceDeliveredTarget::Process))
    }) {
        Ok(Ok(Some(target))) => target,
        Ok(Ok(None)) => {
            return call
                .raise(ExceptionSpec::Badarg)
                .expect("an invalid trace target leaves the exception terminal available");
        }
        Ok(Err(dreamvm_term::RegionSetTermProjectionRejection::Allocation))
        | Err(dreamvm_bif_traits::BifArgAccessRejection::Projection(
            dreamvm_term::RegionSetTermProjectionRejection::Allocation,
        )) => {
            return call
                .raise(ExceptionSpec::SystemLimit)
                .expect("a rejected trace target leaves the exception terminal available");
        }
        Ok(Err(_)) | Err(_) => {
            return call.raise(ExceptionSpec::RustPanic).expect(
                "an invalid trace target projection leaves the exception terminal available",
            );
        }
    };
    if let SelectedTraceDeliveredTarget::Process(pid) = &target
        && !process.is_local_pid(pid)
    {
        return call
            .raise(ExceptionSpec::Badarg)
            .expect("a foreign trace target leaves the exception terminal available");
    }
    let reference = process.mint_trace_delivered_reference();
    let effect_reference = reference.clone();
    let outcome = match call.return_built(args, &[], move |builder| {
        let reference = builder.reference(reference)?;
        builder.select(reference)
    }) {
        Ok(outcome) => outcome,
        Err(
            dreamvm_bif_traits::NativeCallInstallRejection::Allocation
            | dreamvm_bif_traits::NativeCallInstallRejection::Build(
                dreamvm_term::RegionSetTermBuildRejection::Allocation,
            ),
        ) => {
            return call
                .raise(ExceptionSpec::SystemLimit)
                .expect("a rejected trace reference leaves the exception terminal available");
        }
        Err(_) => {
            return call.raise(ExceptionSpec::RustPanic).expect(
                "an invalid trace reference terminal leaves the exception terminal available",
            );
        }
    };
    process
        .select_trace_delivered(target, effect_reference)
        .expect("one selected process BIF installs at most one effect");
    outcome
}

// ---------------------------------------------------------------------------
// system_profile/0,2 -- store config, no-op effect
// ---------------------------------------------------------------------------

/// Whether a system_profile target is currently registered -- a single relaxed
/// atomic load of the per-VM `system_profile_active` bool.
///
/// Scheduler callers that run outside the dispatch slot (schedule-IN/OUT hooks)
/// pass their explicit `&VmRegistries` so the read does not fall through to the
/// process-wide fallback. See [`system_profile_is_active_on`].
pub fn system_profile_is_active_on(vm: &crate::vm_registries::VmRegistries) -> bool {
    vm.system_profile_active
        .load(std::sync::atomic::Ordering::Relaxed)
}

/// `erlang:system_profile() -> undefined | {ProfilerPid, Options}`.
///
/// OTP source: `erlang.erl::system_profile/0`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "system_profile", arity = 0, cost = 1)]
pub fn bif_system_profile_0() -> Result<Term, Exception> {
    let vm = trace_vm();
    let guard = vm.system_profile.read().unwrap();
    match guard.as_ref() {
        None => Ok(atom_undefined()),
        Some((pid, opts)) => Ok(Term::tuple(vec![
            Term::pid(pid.clone()),
            opts.as_term().clone(),
        ])),
    }
}

/// Parse + validate + canonicalise a `system_profile` options list into OTP's
/// fixed read-back order, raising `badarg` on the cases OTP rejects.
///
/// OTP's `system_profile_2` parses the list into four activity flags
/// (`runnable_procs` / `runnable_ports` / `exclusive` / `scheduler`) plus an
/// internal timestamp-type, then `system_profile_get` rebuilds the read-back
/// list in a FIXED order by `CONS`-prepending `runnable_ports, runnable_procs,
/// scheduler, exclusive` -- so the final list is the reverse:
/// `[exclusive, scheduler, runnable_procs, runnable_ports]`, omitting any
/// activity not requested. The timestamp options (`timestamp` /
/// `monotonic_timestamp` / `strict_monotonic_timestamp`) set the ts-type but
/// are NOT echoed in the read-back. An unrecognised option is `badarg`.
///
/// OTP source: `erl_bif_trace.c::system_profile_2` (parse) and
/// `system_profile_get` (fixed read-back order).
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn canonicalize_system_profile_opts(opts: &Term) -> Result<Term, Exception> {
    let mut runnable_procs = false;
    let mut runnable_ports = false;
    let mut exclusive = false;
    let mut scheduler = false;
    let mut cur = opts.clone();
    loop {
        match cur.view() {
            ReprView::Nil => break,
            ReprView::Cons(boxed_h, boxed_t) => {
                let (head, tail) = (boxed_h, boxed_t);
                match head.view() {
                    ReprView::Atom(a) => match a.atom().as_str() {
                        "runnable_procs" => runnable_procs = true,
                        "runnable_ports" => runnable_ports = true,
                        "exclusive" => exclusive = true,
                        "scheduler" => scheduler = true,
                        // Timestamp options set the ts-type; they are NOT
                        // echoed by `system_profile_get`.
                        "timestamp" | "monotonic_timestamp" | "strict_monotonic_timestamp" => {}
                        _ => return Err(Exception::badarg_no_interner()),
                    },
                    _ => return Err(Exception::badarg_no_interner()),
                }
                cur = tail.clone();
            }
            _ => return Err(Exception::badarg_no_interner()),
        }
    }

    // Build in OTP's CONS-prepend order (runnable_ports, runnable_procs,
    // scheduler, exclusive); folding `cons` from the tail reverses it into the
    // read-back display order `[exclusive, scheduler, runnable_procs,
    // runnable_ports]`.
    let mut elems: Vec<Term> = Vec::new();
    if runnable_ports {
        elems.push(atom_named("runnable_ports"));
    }
    if runnable_procs {
        elems.push(atom_named("runnable_procs"));
    }
    if scheduler {
        elems.push(atom_named("scheduler"));
    }
    if exclusive {
        elems.push(atom_named("exclusive"));
    }
    Ok(elems
        .into_iter()
        .fold(term_nil(), |acc, t| Term::cons(t, acc)))
}

/// `erlang:system_profile(ProfilerPid, Options) -> PrevSettings`.
///
/// OTP source: `erlang.erl::system_profile/2`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "system_profile",
    arity = 2,
    cost = 1,
    wants_process = true
)]
pub fn bif_system_profile_2(
    _caller: &DreamPid,
    profiler_pid: Term,
    options: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    let vm = trace_vm();
    let mut guard = vm.system_profile.write().unwrap();
    let prev = match guard.as_ref() {
        None => atom_undefined(),
        Some((pid, opts)) => Term::tuple(vec![Term::pid(pid.clone()), opts.as_term().clone()]),
    };
    // OTP `system_profile_2`: `profiler == undefined` OR an EMPTY option list
    // both CLEAR the profiler (the `am_undefined || list == NIL` arm).
    let clears = matches!(options.view(), ReprView::Nil)
        || matches!(profiler_pid.view(), ReprView::Atom(a) if a.atom().as_str() == "undefined");
    if clears {
        *guard = None;
        // Mirror the cheap hot-path gate (under the write lock, so consistent).
        vm.system_profile_active
            .store(false, std::sync::atomic::Ordering::Relaxed);
        return Ok(prev);
    }
    match profiler_pid.view() {
        ReprView::Pid(p) => {
            let profiler = live_local_pid(table, p)?;
            // Validate + canonicalise BEFORE committing so a bad option leaves
            // the prior profiler untouched (OTP commits only on success).
            let canon = canonicalize_system_profile_opts(&options)?;
            // The opts term is stored in the per-VM system_profile slot, so it
            // outlives the setter's arena (its next major GC frees the slab a
            // raw process-heap term points into -> heap-use-after-free) and is
            // cloned concurrently by readers under the RwLock READ lock (a
            // non-atomic `Rc` refcount RMW race under the moving-collector
            // flip). Detach off-heap so the box is heap-independent AND atomic
            // -- the same rule ETS / persistent_term / the timer wheel follow.
            // No-op-shaped under the Box-RAII flip.
            let canon = dreamvm_term::OffHeapTerm::detach(&canon);
            *guard = Some((profiler, canon));
            vm.system_profile_active
                .store(true, std::sync::atomic::Ordering::Relaxed);
        }
        _ => return Err(Exception::badarg_no_interner()),
    }
    Ok(prev)
}

/// Read the currently-registered system profiler target, if any.
///
/// Returns `(ProfilerPid, Options)` where `Options` is the raw options list
/// passed to `system_profile/2` (e.g. `[runnable_procs, scheduler, timestamp]`).
/// The profile *emitter* (`crate::system_profile`) resolves the requested
/// activities and timestamp type from the option list and builds the
/// `{profile, ...}` messages. Kept here so the `system_profile` store stays a
/// single source of truth.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn system_profile_target() -> Option<(DreamPid, Term)> {
    let vm = trace_vm();
    system_profile_target_on(&vm)
}

/// Per-VM variant for scheduler callers that hold an explicit
/// `&VmRegistries` (the schedule-IN/OUT profile hooks run outside the dispatch
/// slot where `current_or_fallback()` would read the fallback). Mirrors the
/// `get_system_monitor_snapshot_on` / `msacc::is_enabled_on` pattern.
///
/// # Panics
///
/// Panics if `vm.system_profile`'s `RwLock` is poisoned, i.e. a prior
/// holder of the lock panicked while holding it.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn system_profile_target_on(
    vm: &crate::vm_registries::VmRegistries,
) -> Option<(DreamPid, Term)> {
    vm.system_profile
        .read()
        .unwrap()
        .as_ref()
        .map(|(pid, opts)| (pid.clone(), opts.as_term().clone()))
}

/// Build OTP's fixed-order read-back without borrowing a process heap.
#[cfg(feature = "term-heap-kernel-migration")]
fn selected_build_system_profile<'build>(
    builder: &mut dreamvm_term::TermBuilder<'build>,
    config: Option<&SelectedSystemProfileConfig>,
) -> Result<dreamvm_term::BuiltTerm<'build>, dreamvm_term::RegionSetTermBuildRejection> {
    let Some(config) = config else {
        return builder.atom(Atom::known("undefined"));
    };
    let mut options = builder.nil()?;
    for (enabled, name) in [
        (config.runnable_ports, "runnable_ports"),
        (config.runnable_procs, "runnable_procs"),
        (config.scheduler, "scheduler"),
        (config.exclusive, "exclusive"),
    ] {
        if enabled {
            let option = builder.atom(Atom::known(name))?;
            options = builder.cons(option, options)?;
        }
    }
    let target = match &config.target {
        SelectedSystemProfileTarget::Process(pid) => builder.pid(pid.clone())?,
        SelectedSystemProfileTarget::Port(port) => builder.port(port.clone())?,
    };
    builder.tuple(&[target, options])
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_build_native_system_profile<'build>(
    builder: &mut dreamvm_bif_traits::NativeBuild<'_, 'build>,
    config: Option<&SelectedSystemProfileConfig>,
) -> Result<dreamvm_bif_traits::NativeBuilt<'build>, dreamvm_term::RegionSetTermBuildRejection> {
    let Some(config) = config else {
        return builder.atom(Atom::known("undefined"));
    };
    let mut options = builder.nil()?;
    for (enabled, name) in [
        (config.runnable_ports, "runnable_ports"),
        (config.runnable_procs, "runnable_procs"),
        (config.scheduler, "scheduler"),
        (config.exclusive, "exclusive"),
    ] {
        if enabled {
            let option = builder.atom(Atom::known(name))?;
            options = builder.cons(option, options)?;
        }
    }
    let target = match &config.target {
        SelectedSystemProfileTarget::Process(pid) => builder.pid(pid.clone())?,
        SelectedSystemProfileTarget::Port(port) => builder.port(port.clone())?,
    };
    builder.tuple(&[target, options])
}

/// Clear a profiler whose receiver has exited. PortTable and LiveSet invoke
/// this after releasing their liveness locks, so a concurrent setter can hold
/// the profile lock across its exact live-target check and terminal commit.
#[cfg(feature = "term-heap-kernel-migration")]
pub fn retire_selected_system_profile_target_on(
    vm: &crate::vm_registries::VmRegistries,
    target: &SelectedSystemProfileTarget,
) {
    let mut guard = vm
        .system_profile
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if guard.as_ref().is_some_and(|config| &config.target == target) {
        *guard = None;
        vm.system_profile_active.store(false, Ordering::Relaxed);
    }
}

/// Selected `erlang:system_profile/0` reads the one typed VM setting.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "system_profile", arity = 0, cost = 1)]
pub fn bif_system_profile_0_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let vm = trace_vm();
    let config = vm
        .system_profile
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    match call.return_built(args, &[], move |builder| {
        let result = selected_build_native_system_profile(builder, config.as_ref())?;
        builder.select(result)
    }) {
        Ok(outcome) => outcome,
        Err(dreamvm_bif_traits::NativeCallInstallRejection::Allocation) => {
            selected_monitor_raise(call, ExceptionSpec::SystemLimit)
        }
        Err(_) => selected_monitor_raise(call, ExceptionSpec::RustPanic),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedSystemProfileSeed {
    vm: Arc<crate::vm_registries::VmRegistries>,
    target: Option<SelectedSystemProfileTarget>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifSeed for SelectedSystemProfileSeed {
    fn root_seed_count(&self) -> usize {
        1
    }

    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        (index == 0).then_some(if self.target.is_some() {
            YieldingRootSeed::Argument(1)
        } else {
            YieldingRootSeed::Nil
        })
    }

    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        map_snapshots: &[dreamvm_error::YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        let [options] = roots else {
            return Err(YieldingResumeFailure::InvalidRoot);
        };
        if !map_snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        Ok(Box::new(SelectedSystemProfileContinuation {
            vm: self.vm,
            target: self.target,
            options: *options,
            pending_head: None,
            config: None,
            phase: SelectedSystemProfilePhase::Options,
        }))
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy)]
enum SelectedSystemProfilePhase {
    Options,
    Settle,
    Badarg,
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedSystemProfileContinuation {
    vm: Arc<crate::vm_registries::VmRegistries>,
    target: Option<SelectedSystemProfileTarget>,
    options: YieldingRootId,
    pending_head: Option<YieldingRootId>,
    config: Option<SelectedSystemProfileConfig>,
    phase: SelectedSystemProfilePhase,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl SelectedSystemProfileContinuation {
    fn settle(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
        reductions: u32,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let mut guard = self
            .vm
            .system_profile
            .write()
            .map_err(|_| YieldingResumeFailure::BackendInvariant)?;
        if let Some(target) = &self.target {
            let alive = match target {
                SelectedSystemProfileTarget::Process(pid) => {
                    self.vm.system_monitor_receiver_is_alive(pid)
                }
                SelectedSystemProfileTarget::Port(port) => {
                    self.vm.system_profile_port_is_alive(port)
                }
            };
            match alive {
                Some(true) => {}
                Some(false) => {
                    drop(guard);
                    self.phase = SelectedSystemProfilePhase::Badarg;
                    return self.resume(context);
                }
                None => return Err(YieldingResumeFailure::BackendInvariant),
            }
        }
        let previous = guard.clone();
        let plan = dreamvm_term::PreparedTermBuildPlan::build(0, move |builder, roots| {
            debug_assert!(roots.is_empty());
            let result = selected_build_system_profile(builder, previous.as_ref())?;
            builder.select_result(result)
        });
        let plan = match plan {
            Ok(plan) => plan,
            Err(dreamvm_term::RegionSetTermBuildRejection::Allocation) => {
                return Ok(YieldingBifStep::Yielded {
                    reductions: reductions.max(1),
                });
            }
            Err(_) => return Err(YieldingResumeFailure::Build),
        };
        match context.return_prepared_term_plan(plan) {
            Ok(()) => {}
            Err(
                YieldingResumeFailure::Allocation
                | YieldingResumeFailure::Build
                | YieldingResumeFailure::RootInventory,
            ) => {
                return Ok(YieldingBifStep::Yielded {
                    reductions: reductions.max(1),
                });
            }
            Err(error) => return Err(error),
        }
        *guard = self.config.take();
        self.vm
            .system_profile_active
            .store(guard.is_some(), Ordering::Relaxed);
        Ok(YieldingBifStep::Complete { reductions })
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifContinuation for SelectedSystemProfileContinuation {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let mut work = 0_u32;
        loop {
            match self.phase {
                SelectedSystemProfilePhase::Badarg => match context.raise_badarg() {
                    Ok(()) => return Ok(YieldingBifStep::Complete { reductions: work }),
                    Err(
                        YieldingResumeFailure::Allocation
                        | YieldingResumeFailure::Build
                        | YieldingResumeFailure::RootInventory,
                    ) => {
                        return Ok(YieldingBifStep::Yielded { reductions: 1 });
                    }
                    Err(error) => return Err(error),
                },
                SelectedSystemProfilePhase::Settle => return self.settle(context, work),
                SelectedSystemProfilePhase::Options => {
                    if work == 64 {
                        return Ok(YieldingBifStep::Yielded { reductions: 4 });
                    }
                    if self.pending_head.is_none() {
                        match context.pop_list_root(self.options) {
                            Ok(YieldingListCell::Cons { head }) => self.pending_head = Some(head),
                            Ok(YieldingListCell::Nil) => {
                                context.release_root(self.options)?;
                                self.phase = SelectedSystemProfilePhase::Settle;
                                continue;
                            }
                            Ok(YieldingListCell::Improper) => {
                                self.phase = SelectedSystemProfilePhase::Badarg;
                                continue;
                            }
                            Err(
                                YieldingResumeFailure::Allocation
                                | YieldingResumeFailure::RootInventory,
                            ) => {
                                return Ok(YieldingBifStep::Yielded {
                                    reductions: work.max(1),
                                });
                            }
                            Err(error) => return Err(error),
                        }
                    }
                    let head = self.pending_head.expect("one pending list head");
                    let option = match context.atom_identity(head) {
                        Ok(Some(atom)) => atom,
                        Ok(None) => {
                            context.release_root(head)?;
                            self.pending_head = None;
                            self.phase = SelectedSystemProfilePhase::Badarg;
                            continue;
                        }
                        Err(
                            YieldingResumeFailure::Allocation
                            | YieldingResumeFailure::RootInventory,
                        ) => {
                            return Ok(YieldingBifStep::Yielded {
                                reductions: work.max(1),
                            });
                        }
                        Err(error) => return Err(error),
                    };
                    let name = option.as_str();
                    if !matches!(
                        name,
                        "runnable_procs"
                            | "runnable_ports"
                            | "exclusive"
                            | "scheduler"
                            | "timestamp"
                            | "monotonic_timestamp"
                            | "strict_monotonic_timestamp"
                    ) {
                        context.release_root(head)?;
                        self.pending_head = None;
                        self.phase = SelectedSystemProfilePhase::Badarg;
                        continue;
                    }
                    context.release_root(head)?;
                    self.pending_head = None;
                    let config = self
                        .config
                        .get_or_insert_with(|| SelectedSystemProfileConfig {
                            target: self.target.clone().expect("nonclear options have a target"),
                            runnable_procs: false,
                            runnable_ports: false,
                            exclusive: false,
                            scheduler: false,
                            timestamp: SelectedSystemProfileTimestamp::Now,
                        });
                    match name {
                        "runnable_procs" => config.runnable_procs = true,
                        "runnable_ports" => config.runnable_ports = true,
                        "exclusive" => config.exclusive = true,
                        "scheduler" => config.scheduler = true,
                        "timestamp" => config.timestamp = SelectedSystemProfileTimestamp::Now,
                        "monotonic_timestamp" => {
                            config.timestamp = SelectedSystemProfileTimestamp::Monotonic
                        }
                        "strict_monotonic_timestamp" => {
                            config.timestamp = SelectedSystemProfileTimestamp::StrictMonotonic
                        }
                        _ => unreachable!("validated option"),
                    }
                    work += 1;
                }
            }
        }
    }
}

/// Selected `erlang:system_profile/2` validates before its continuation
/// installs the old result and commits the new typed setting.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "system_profile", arity = 2, cost = 1)]
pub fn bif_system_profile_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let undefined = match args.with_term_ref(0, |value| value.as_atom()) {
        Ok(Ok(Some(atom))) => atom.as_str() == "undefined",
        Ok(Ok(None)) => false,
        Ok(Err(error)) => return selected_monitor_raise(call, selected_monitor_projection(error)),
        Err(_) => return selected_monitor_raise(call, ExceptionSpec::RustPanic),
    };
    let empty = if undefined {
        true
    } else {
        match args.with_term_ref(1, |value| value.class()) {
            Ok(Ok(dreamvm_term::LexicalTermClass::Nil)) => true,
            Ok(Ok(dreamvm_term::LexicalTermClass::ListCell)) => false,
            Ok(Ok(_)) => return selected_monitor_raise(call, ExceptionSpec::Badarg),
            Ok(Err(error)) => {
                return selected_monitor_raise(call, selected_monitor_projection(error));
            }
            Err(_) => return selected_monitor_raise(call, ExceptionSpec::RustPanic),
        }
    };
    let target = if empty {
        None
    } else {
        match args.with_term_ref(0, |value| {
            if let Some(pid) = value.with_pid(Clone::clone)? {
                return Ok(Some(SelectedSystemProfileTarget::Process(pid)));
            }
            Ok(value.as_port()?.map(SelectedSystemProfileTarget::Port))
        }) {
            Ok(Ok(Some(target))) => Some(target),
            Ok(Ok(None)) => return selected_monitor_raise(call, ExceptionSpec::Badarg),
            Ok(Err(error)) => {
                return selected_monitor_raise(call, selected_monitor_projection(error));
            }
            Err(_) => return selected_monitor_raise(call, ExceptionSpec::RustPanic),
        }
    };
    NativeOutcome::YieldingBifStart(YieldingBifStart::new(SelectedSystemProfileSeed {
        vm: trace_vm(),
        target,
    }))
}

// ---------------------------------------------------------------------------
// system_monitor/0,1,2 -- store config, no-op effect + parsed snapshot
// ---------------------------------------------------------------------------

const SYSMON_LARGE_HEAP: usize = 1 << 0;
const SYSMON_LONG_GC: usize = 1 << 1;
const SYSMON_LONG_SCHEDULE: usize = 1 << 2;
const SYSMON_LONG_MSGQ: usize = 1 << 3;
const SYSMON_BUSY_PORT: usize = 1 << 4;
const SYSMON_BUSY_DIST_PORT: usize = 1 << 5;

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_monitor_projection(
    error: dreamvm_term::RegionSetTermProjectionRejection,
) -> ExceptionSpec {
    match error {
        dreamvm_term::RegionSetTermProjectionRejection::Allocation => ExceptionSpec::SystemLimit,
        _ => ExceptionSpec::RustPanic,
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn yielding_monitor_uint(
    context: &mut YieldingResumeContext<'_>,
    root: YieldingRootId,
) -> Result<Option<u64>, YieldingResumeFailure> {
    Ok(match context.integer_sign_magnitude(root)? {
        dreamvm_term::RegionSetIntegerSignMagnitude::Nonnegative(value) => Some(value),
        _ => None,
    })
}

#[cfg(feature = "term-heap-kernel-migration")]
fn yielding_monitor_limit(
    context: &mut YieldingResumeContext<'_>,
    root: YieldingRootId,
    minimum: u64,
) -> Result<Option<u64>, YieldingResumeFailure> {
    if context
        .atom_identity(root)?
        .is_some_and(|atom| atom.as_str() == "false")
    {
        return Ok(Some(0));
    }
    Ok(yielding_monitor_uint(context, root)?.map(|value| value.max(minimum)))
}

#[cfg(feature = "term-heap-kernel-migration")]
fn yielding_monitor_bool(
    context: &mut YieldingResumeContext<'_>,
    root: YieldingRootId,
) -> Result<Option<bool>, YieldingResumeFailure> {
    Ok(
        match context.atom_identity(root)?.as_ref().map(Atom::as_str) {
            Some("true") => Some(true),
            Some("false") => Some(false),
            _ => None,
        },
    )
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Default)]
struct SelectedMonitorTouched {
    busy_port: bool,
    busy_dist_port: bool,
    long_gc: bool,
    long_schedule: bool,
    large_heap: bool,
    long_msgq: bool,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl SelectedMonitorTouched {
    fn apply(&self, parsed: &SystemMonitorSnapshot, current: &mut SystemMonitorSnapshot) {
        if self.busy_port {
            current.busy_port = parsed.busy_port;
        }
        if self.busy_dist_port {
            current.busy_dist_port = parsed.busy_dist_port;
        }
        if self.long_gc {
            current.long_gc_ms = parsed.long_gc_ms;
        }
        if self.long_schedule {
            current.long_schedule_ms = parsed.long_schedule_ms;
        }
        if self.large_heap {
            current.large_heap = parsed.large_heap;
        }
        if self.long_msgq {
            current.long_msgq_on = parsed.long_msgq_on;
            current.long_msgq_off = parsed.long_msgq_off;
        }
    }

    fn mark(&mut self, name: &str) {
        match name {
            "busy_port" => self.busy_port = true,
            "busy_dist_port" => self.busy_dist_port = true,
            "long_gc" => self.long_gc = true,
            "long_schedule" => self.long_schedule = true,
            "large_heap" => self.large_heap = true,
            "long_message_queue" => self.long_msgq = true,
            _ => {}
        }
    }
}

/// Apply one completely projected option to a private copy. `false` means an
/// OTP badarg, while a typed failure leaves the pending option root available
/// for a later slice.
#[cfg(feature = "term-heap-kernel-migration")]
fn yielding_monitor_apply_option(
    context: &mut YieldingResumeContext<'_>,
    name: &str,
    value: Option<YieldingRootId>,
    want: &mut SystemMonitorSnapshot,
    touched: &mut SelectedMonitorTouched,
) -> Result<bool, YieldingResumeFailure> {
    match name {
        "busy_port" | "busy_dist_port" => {
            let enabled = match value {
                Some(value) => yielding_monitor_bool(context, value)?,
                None => Some(true),
            };
            let Some(enabled) = enabled else {
                return Ok(false);
            };
            if name == "busy_port" {
                want.busy_port = enabled;
            } else {
                want.busy_dist_port = enabled;
            }
        }
        "long_gc" | "long_schedule" | "large_heap" => {
            let Some(value) = value else { return Ok(false) };
            let minimum = if name == "large_heap" { 16_384 } else { 1 };
            let Some(limit) = yielding_monitor_limit(context, value, minimum)? else {
                return Ok(false);
            };
            match name {
                "long_gc" => want.long_gc_ms = limit,
                "long_schedule" => want.long_schedule_ms = limit,
                _ => {
                    let Ok(limit) = usize::try_from(limit) else {
                        return Ok(false);
                    };
                    want.large_heap = limit;
                }
            }
        }
        "long_message_queue" => {
            let Some(value) = value else { return Ok(false) };
            if context
                .atom_identity(value)?
                .is_some_and(|atom| atom.as_str() == "false")
            {
                want.long_msgq_on = 0;
                want.long_msgq_off = 0;
            } else {
                if context.tuple_arity(value)? != Some(2) {
                    return Ok(false);
                }
                let off_root = context.retain_tuple_element(value, 0)?;
                let on_root = match context.retain_tuple_element(value, 1) {
                    Ok(on_root) => on_root,
                    Err(error) => {
                        context.release_root(off_root)?;
                        return Err(error);
                    }
                };
                let parsed = (|| {
                    let off = yielding_monitor_uint(context, off_root)?;
                    let on = yielding_monitor_limit(context, on_root, 0)?;
                    Ok::<_, YieldingResumeFailure>((off, on))
                })();
                context.release_root(on_root)?;
                context.release_root(off_root)?;
                let (Some(off), Some(on)) = parsed? else {
                    return Ok(false);
                };
                if off > i64::MAX as u64 || on == 0 || off >= on {
                    return Ok(false);
                }
                let (Ok(off), Ok(on)) = (usize::try_from(off), usize::try_from(on)) else {
                    return Ok(false);
                };
                want.long_msgq_off = off;
                want.long_msgq_on = on;
            }
        }
        _ => return Ok(false),
    }
    touched.mark(name);
    Ok(true)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn yielding_monitor_option(
    context: &mut YieldingResumeContext<'_>,
    root: YieldingRootId,
    want: &mut SystemMonitorSnapshot,
    touched: &mut SelectedMonitorTouched,
) -> Result<bool, YieldingResumeFailure> {
    if let Some(name) = context.atom_identity(root)? {
        return yielding_monitor_apply_option(context, name.as_str(), None, want, touched);
    }
    if context.tuple_arity(root)? != Some(2) {
        return Ok(false);
    }
    let key = context.retain_tuple_element(root, 0)?;
    let value = match context.retain_tuple_element(root, 1) {
        Ok(value) => value,
        Err(error) => {
            context.release_root(key)?;
            return Err(error);
        }
    };
    let parsed = (|| {
        let Some(name) = context.atom_identity(key)? else {
            return Ok(false);
        };
        yielding_monitor_apply_option(context, name.as_str(), Some(value), want, touched)
    })();
    context.release_root(value)?;
    context.release_root(key)?;
    parsed
}

#[cfg(feature = "term-heap-kernel-migration")]
const SYSTEM_MONITOR_OPTIONS_PER_SLICE: usize = 64;

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedLegacySystemMonitorSeed {
    vm: Arc<crate::vm_registries::VmRegistries>,
    mode: SelectedMonitorMode,
    next: SystemMonitorSnapshot,
    clear: bool,
}

#[cfg(feature = "term-heap-kernel-migration")]
enum SelectedMonitorMode {
    Replace {
        session_id: u64,
        handle: Option<Arc<SelectedTraceSessionHandle>>,
    },
    Diff {
        session_id: u64,
        handle: Arc<SelectedTraceSessionHandle>,
        tracer: DreamPid,
    },
}

#[cfg(feature = "term-heap-kernel-migration")]
impl SelectedMonitorMode {
    fn session_id(&self) -> u64 {
        match self {
            Self::Replace { session_id, .. } | Self::Diff { session_id, .. } => *session_id,
        }
    }

    fn handle(&self) -> Option<&Arc<SelectedTraceSessionHandle>> {
        match self {
            Self::Replace { handle, .. } => handle.as_ref(),
            Self::Diff { handle, .. } => Some(handle),
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifSeed for SelectedLegacySystemMonitorSeed {
    fn root_seed_count(&self) -> usize {
        1
    }

    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        (index == 0).then_some(if self.clear {
            YieldingRootSeed::Nil
        } else {
            YieldingRootSeed::Argument(2)
        })
    }

    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        map_snapshots: &[dreamvm_error::YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        let [options] = roots else {
            return Err(YieldingResumeFailure::InvalidRoot);
        };
        if !map_snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        Ok(Box::new(SelectedLegacySystemMonitorContinuation {
            vm: self.vm,
            mode: self.mode,
            next: self.next,
            touched: SelectedMonitorTouched::default(),
            options: *options,
            pending_head: None,
            phase: SelectedMonitorPhase::Options,
        }))
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy)]
enum SelectedMonitorPhase {
    Options,
    Settle,
    Badarg,
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedLegacySystemMonitorContinuation {
    vm: Arc<crate::vm_registries::VmRegistries>,
    mode: SelectedMonitorMode,
    next: SystemMonitorSnapshot,
    touched: SelectedMonitorTouched,
    options: YieldingRootId,
    pending_head: Option<YieldingRootId>,
    phase: SelectedMonitorPhase,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl SelectedLegacySystemMonitorContinuation {
    fn settle(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
        reductions: u32,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let mut sessions = self
            .vm
            .trace
            .write()
            .map_err(|_| YieldingResumeFailure::BackendInvariant)?;
        if sessions.0.try_reserve(1).is_err() {
            return Ok(YieldingBifStep::Yielded {
                reductions: reductions.max(1),
            });
        }
        let session_id = self.mode.session_id();
        if let Some(expected) = self.mode.handle() {
            let current = sessions.selected_session_handle(session_id);
            if !current.is_some_and(|current| Arc::ptr_eq(&current, expected)) {
                drop(sessions);
                self.phase = SelectedMonitorPhase::Badarg;
                return self.resume(context);
            }
        }
        if let SelectedMonitorMode::Replace { .. } = &self.mode {
            if let Some(receiver) = self.next.pid.as_ref() {
                match self.vm.system_monitor_receiver_is_alive(receiver) {
                    Some(true) => {}
                    Some(false) => {
                        drop(sessions);
                        self.phase = SelectedMonitorPhase::Badarg;
                        return self.resume(context);
                    }
                    None => return Err(YieldingResumeFailure::BackendInvariant),
                }
            }
        }
        let previous = sessions
            .get(session_id)
            .map(|session| session.system_monitor.clone())
            .unwrap_or_default();
        let mut next = match &self.mode {
            SelectedMonitorMode::Replace { .. } => self.next.clone(),
            SelectedMonitorMode::Diff { tracer, .. } => {
                let mut next = previous.clone();
                self.touched.apply(&self.next, &mut next);
                next.pid = Some(tracer.clone());
                next
            }
        };
        next.long_msgq_epoch = previous.long_msgq_epoch;
        if (next.long_msgq_on, next.long_msgq_off)
            != (previous.long_msgq_on, previous.long_msgq_off)
            || next.pid != previous.pid
        {
            next.long_msgq_epoch = next
                .long_msgq_epoch
                .checked_add(1)
                .ok_or(YieldingResumeFailure::Build)?;
        }
        let return_ok = matches!(&self.mode, SelectedMonitorMode::Diff { .. });
        let plan = dreamvm_term::PreparedTermBuildPlan::build(0, move |builder, roots| {
            debug_assert!(roots.is_empty());
            let result = if return_ok {
                builder.atom(Atom::known("ok"))?
            } else {
                selected_build_monitor_snapshot(builder, &previous)?
            };
            builder.select_result(result)
        });
        let plan = match plan {
            Ok(plan) => plan,
            Err(dreamvm_term::RegionSetTermBuildRejection::Allocation) => {
                return Ok(YieldingBifStep::Yielded {
                    reductions: reductions.max(1),
                });
            }
            Err(_) => return Err(YieldingResumeFailure::Build),
        };
        match context.return_prepared_term_plan(plan) {
            Ok(()) => {}
            Err(
                YieldingResumeFailure::Allocation
                | YieldingResumeFailure::Build
                | YieldingResumeFailure::RootInventory,
            ) => {
                return Ok(YieldingBifStep::Yielded {
                    reductions: reductions.max(1),
                });
            }
            Err(error) => return Err(error),
        }
        sessions.get_or_default_mut(session_id).system_monitor = next;
        let feature_mask = sessions.0.values().fold(0, |mask, session| {
            mask | system_monitor_snapshot_mask(&session.system_monitor)
        });
        self.vm
            .system_monitor_features
            .store(feature_mask, Ordering::Relaxed);
        Ok(YieldingBifStep::Complete { reductions })
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifContinuation for SelectedLegacySystemMonitorContinuation {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let mut work = 0usize;
        loop {
            match self.phase {
                SelectedMonitorPhase::Badarg => match context.raise_badarg() {
                    Ok(()) => {
                        return Ok(YieldingBifStep::Complete {
                            reductions: (work as u32).div_ceil(16),
                        });
                    }
                    Err(YieldingResumeFailure::Allocation | YieldingResumeFailure::Build) => {
                        return Ok(YieldingBifStep::Yielded { reductions: 1 });
                    }
                    Err(error) => return Err(error),
                },
                SelectedMonitorPhase::Settle => {
                    return self.settle(context, (work as u32).div_ceil(16));
                }
                SelectedMonitorPhase::Options => {
                    if work >= SYSTEM_MONITOR_OPTIONS_PER_SLICE {
                        return Ok(YieldingBifStep::Yielded {
                            reductions: (work as u32).div_ceil(16),
                        });
                    }
                    if self.pending_head.is_none() {
                        match context.pop_list_root(self.options) {
                            Ok(YieldingListCell::Cons { head }) => self.pending_head = Some(head),
                            Ok(YieldingListCell::Nil) => {
                                context.release_root(self.options)?;
                                self.phase = SelectedMonitorPhase::Settle;
                                continue;
                            }
                            Ok(YieldingListCell::Improper) => {
                                self.phase = SelectedMonitorPhase::Badarg;
                                continue;
                            }
                            Err(YieldingResumeFailure::Allocation) => {
                                return Ok(YieldingBifStep::Yielded { reductions: 1 });
                            }
                            Err(error) => return Err(error),
                        }
                    }
                    let head = self
                        .pending_head
                        .ok_or(YieldingResumeFailure::InvalidRoot)?;
                    let mut candidate = self.next.clone();
                    let mut touched = self.touched.clone();
                    match yielding_monitor_option(context, head, &mut candidate, &mut touched) {
                        Ok(valid) => {
                            context.release_root(head)?;
                            self.pending_head = None;
                            work += 1;
                            if valid {
                                self.next = candidate;
                                self.touched = touched;
                            } else {
                                self.phase = SelectedMonitorPhase::Badarg;
                            }
                        }
                        Err(YieldingResumeFailure::Allocation) => {
                            return Ok(YieldingBifStep::Yielded { reductions: 1 });
                        }
                        Err(error) => return Err(error),
                    }
                }
            }
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_build_monitor_snapshot<'build>(
    builder: &mut dreamvm_term::TermBuilder<'build>,
    snapshot: &SystemMonitorSnapshot,
) -> Result<dreamvm_term::BuiltTerm<'build>, dreamvm_term::RegionSetTermBuildRejection> {
    let Some(pid) = snapshot.pid.as_ref() else {
        return builder.atom(Atom::known("undefined"));
    };
    let mut options = builder.nil()?;
    if snapshot.long_msgq_on != 0 {
        let tag = builder.atom(Atom::known("long_message_queue"))?;
        let off = builder.unsigned_integer(snapshot.long_msgq_off as u64)?;
        let on = builder.unsigned_integer(snapshot.long_msgq_on as u64)?;
        let limits = builder.tuple(&[off, on])?;
        let option = builder.tuple(&[tag, limits])?;
        options = builder.cons(option, options)?;
    }
    for (name, limit) in [
        ("long_gc", snapshot.long_gc_ms),
        ("long_schedule", snapshot.long_schedule_ms),
        ("large_heap", snapshot.large_heap as u64),
    ] {
        if limit != 0 {
            let tag = builder.atom(Atom::known(name))?;
            let limit = builder.unsigned_integer(limit)?;
            let option = builder.tuple(&[tag, limit])?;
            options = builder.cons(option, options)?;
        }
    }
    if snapshot.busy_port {
        let option = builder.atom(Atom::known("busy_port"))?;
        options = builder.cons(option, options)?;
    }
    if snapshot.busy_dist_port {
        let option = builder.atom(Atom::known("busy_dist_port"))?;
        options = builder.cons(option, options)?;
    }
    let receiver = builder.pid(pid.clone())?;
    builder.tuple(&[receiver, options])
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_build_native_monitor_snapshot<'build>(
    builder: &mut dreamvm_bif_traits::NativeBuild<'_, 'build>,
    snapshot: &SystemMonitorSnapshot,
) -> Result<dreamvm_bif_traits::NativeBuilt<'build>, dreamvm_term::RegionSetTermBuildRejection> {
    let Some(pid) = snapshot.pid.as_ref() else {
        return builder.atom(Atom::known("undefined"));
    };
    let mut options = builder.nil()?;
    if snapshot.long_msgq_on != 0 {
        let tag = builder.atom(Atom::known("long_message_queue"))?;
        let off = builder.unsigned_integer(snapshot.long_msgq_off as u64)?;
        let on = builder.unsigned_integer(snapshot.long_msgq_on as u64)?;
        let limits = builder.tuple(&[off, on])?;
        let option = builder.tuple(&[tag, limits])?;
        options = builder.cons(option, options)?;
    }
    for (name, limit) in [
        ("long_gc", snapshot.long_gc_ms),
        ("long_schedule", snapshot.long_schedule_ms),
        ("large_heap", snapshot.large_heap as u64),
    ] {
        if limit != 0 {
            let tag = builder.atom(Atom::known(name))?;
            let limit = builder.unsigned_integer(limit)?;
            let option = builder.tuple(&[tag, limit])?;
            options = builder.cons(option, options)?;
        }
    }
    if snapshot.busy_port {
        let option = builder.atom(Atom::known("busy_port"))?;
        options = builder.cons(option, options)?;
    }
    if snapshot.busy_dist_port {
        let option = builder.atom(Atom::known("busy_dist_port"))?;
        options = builder.cons(option, options)?;
    }
    let receiver = builder.pid(pid.clone())?;
    builder.tuple(&[receiver, options])
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_monitor_raise<'call>(
    call: &mut NativeCall<'call>,
    error: ExceptionSpec,
) -> NativeOutcome<'call> {
    call.raise(error)
        .expect("a rejected monitor input leaves its exception terminal available")
}

/// Selected private OTP legacy monitor reader used by
/// `erlang:system_monitor/0` in the loaded wrapper.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erts_internal", name = "system_monitor", arity = 1, cost = 1)]
pub fn bif_erts_internal_system_monitor_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let specifier = match args.with_term_ref(0, selected_monitor_session_specifier) {
        Ok(Ok(Some(specifier))) => specifier,
        Ok(Ok(None)) => return selected_monitor_raise(call, ExceptionSpec::Badarg),
        Ok(Err(error)) => return selected_monitor_raise(call, selected_monitor_projection(error)),
        Err(_) => return selected_monitor_raise(call, ExceptionSpec::RustPanic),
    };
    let vm = trace_vm();
    let snapshot = {
        let sessions = vm.trace.read().unwrap();
        let Some((id, _handle)) = selected_live_monitor_session(&sessions, specifier) else {
            drop(sessions);
            return selected_monitor_raise(call, ExceptionSpec::Badarg);
        };
        sessions
            .get(id)
            .map(|session| session.system_monitor.clone())
            .unwrap_or_default()
    };
    match call.return_built(args, &[], move |builder| {
        let value = selected_build_native_monitor_snapshot(builder, &snapshot)?;
        builder.select(value)
    }) {
        Ok(outcome) => outcome,
        Err(dreamvm_bif_traits::NativeCallInstallRejection::Allocation) => {
            selected_monitor_raise(call, ExceptionSpec::SystemLimit)
        }
        Err(_) => selected_monitor_raise(call, ExceptionSpec::RustPanic),
    }
}

/// Selected private OTP legacy monitor setter. The lexical stage retains only
/// validated scalar settings and receiver identity; settlement owns the old
/// return, receiver liveness check, and state publication together.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erts_internal", name = "system_monitor", arity = 3, cost = 1)]
pub fn bif_erts_internal_system_monitor_3_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let specifier = match args.with_term_ref(0, selected_monitor_session_specifier) {
        Ok(Ok(Some(specifier))) => specifier,
        Ok(Ok(None)) => return selected_monitor_raise(call, ExceptionSpec::Badarg),
        Ok(Err(error)) => return selected_monitor_raise(call, selected_monitor_projection(error)),
        Err(_) => return selected_monitor_raise(call, ExceptionSpec::RustPanic),
    };
    let vm = trace_vm();
    let (session_id, handle) = {
        let sessions = vm.trace.read().unwrap();
        let Some(resolved) = selected_live_monitor_session(&sessions, specifier) else {
            drop(sessions);
            return selected_monitor_raise(call, ExceptionSpec::Badarg);
        };
        resolved
    };
    let options_nil = match args.with_term_ref(2, |value| {
        let class = value.class()?;
        Ok::<_, dreamvm_term::RegionSetTermProjectionRejection>(match class {
            dreamvm_term::LexicalTermClass::Nil => Some(true),
            dreamvm_term::LexicalTermClass::ListCell => Some(false),
            _ => None,
        })
    }) {
        Ok(Ok(Some(value))) => value,
        Ok(Ok(None)) => return selected_monitor_raise(call, ExceptionSpec::Badarg),
        Ok(Err(error)) => return selected_monitor_raise(call, selected_monitor_projection(error)),
        Err(_) => return selected_monitor_raise(call, ExceptionSpec::RustPanic),
    };
    let mode = match handle {
        Some(handle) => match handle.tracer() {
            SelectedSessionTracer::Pid(tracer) => {
                let marker = match args.with_term_ref(1, |value| value.as_atom()) {
                    Ok(Ok(Some(atom))) => atom.as_str() == "session",
                    Ok(Ok(None)) => false,
                    Ok(Err(error)) => {
                        return selected_monitor_raise(call, selected_monitor_projection(error));
                    }
                    Err(_) => return selected_monitor_raise(call, ExceptionSpec::RustPanic),
                };
                if !marker {
                    return selected_monitor_raise(call, ExceptionSpec::Badarg);
                }
                SelectedMonitorMode::Diff {
                    session_id,
                    handle: Arc::clone(&handle),
                    tracer: tracer.clone(),
                }
            }
            SelectedSessionTracer::Undefined => SelectedMonitorMode::Replace {
                session_id,
                handle: Some(handle),
            },
            SelectedSessionTracer::Port(_) | SelectedSessionTracer::Module { .. } => {
                return selected_monitor_raise(call, ExceptionSpec::Badarg);
            }
        },
        None => SelectedMonitorMode::Replace {
            session_id,
            handle: None,
        },
    };
    let (next, clear) = if matches!(&mode, SelectedMonitorMode::Diff { .. }) {
        (SystemMonitorSnapshot::default(), false)
    } else {
        let receiver = if options_nil {
            None
        } else {
            match args.with_term_ref(1, |value| {
                if value
                    .as_atom()?
                    .is_some_and(|atom| atom.as_str() == "undefined")
                {
                    return Ok(Some(None));
                }
                value.with_pid(Clone::clone).map(|pid| pid.map(Some))
            }) {
                Ok(Ok(Some(receiver))) => receiver,
                Ok(Ok(None)) => return selected_monitor_raise(call, ExceptionSpec::Badarg),
                Ok(Err(error)) => {
                    return selected_monitor_raise(call, selected_monitor_projection(error));
                }
                Err(_) => return selected_monitor_raise(call, ExceptionSpec::RustPanic),
            }
        };
        (
            SystemMonitorSnapshot {
                pid: receiver.clone(),
                ..Default::default()
            },
            receiver.is_none(),
        )
    };
    NativeOutcome::YieldingBifStart(YieldingBifStart::new(SelectedLegacySystemMonitorSeed {
        vm,
        mode,
        next,
        clear,
    }))
}

/// Common implementation for setting/reading the system monitor.
///
/// Called by the legacy system monitor BIFs. The default trace session is the
/// single owner of the legacy settings.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn set_system_monitor(pid: Option<DreamPid>, opts: Term) -> Term {
    let vm = trace_vm();
    let mut sessions = vm.trace.write().unwrap();
    let current = &mut sessions.get_or_default_mut(SESSION_DEFAULT).system_monitor;
    let prev = render_system_monitor(current);
    let mut next = match pid {
        Some(pid) => monitor_snapshot_from_opts(pid, &opts),
        None => SystemMonitorSnapshot::default(),
    };
    next.long_msgq_epoch = current.long_msgq_epoch;
    if (next.long_msgq_on, next.long_msgq_off) != (current.long_msgq_on, current.long_msgq_off) {
        next.long_msgq_epoch = next
            .long_msgq_epoch
            .checked_add(1)
            .expect("system monitor update counter exhausted");
    }
    *current = next;
    let feature_mask = sessions.0.values().fold(0, |mask, session| {
        mask | system_monitor_snapshot_mask(&session.system_monitor)
    });
    vm.system_monitor_features
        .store(feature_mask, Ordering::Relaxed);
    prev
}

/// Inner body for `erlang:system_monitor/0` and `erts_internal:system_monitor/1`.
///
/// Called from both `bif_system_monitor_0` and `erts_internal::bif_erts_internal_system_monitor_1`.
///
/// # Errors
///
/// The `Result` return type matches the shared BIF-body signature; this
/// function currently always returns `Ok` -- reading back the stored
/// monitor target never fails.
///
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn read_system_monitor() -> Result<Term, Exception> {
    read_system_monitor_session(SESSION_DEFAULT)
}

/// Read one live trace session's monitor settings from its typed owner.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn read_system_monitor_session(session_id: u64) -> Result<Term, Exception> {
    let vm = trace_vm();
    let sessions = vm.trace.read().unwrap();
    if session_id == SESSION_DEFAULT {
        return Ok(sessions
            .get(SESSION_DEFAULT)
            .map(|session| render_system_monitor(&session.system_monitor))
            .unwrap_or_else(atom_undefined));
    }
    let session = sessions
        .get(session_id)
        .ok_or_else(Exception::badarg_no_interner)?;
    Ok(render_system_monitor(&session.system_monitor))
}

/// Copy every session under one lock for a scheduler event. A session with no
/// receiver can still retain message-queue edge state while its limits remain
/// configured. The caller releases the trace owner before publication.
pub fn system_monitor_sessions_on(
    vm: &crate::vm_registries::VmRegistries,
) -> Result<Vec<(u64, SystemMonitorSnapshot)>, SystemMonitorSnapshotAllocationFailure> {
    let sessions = vm.trace.read().unwrap();
    let mut active = Vec::new();
    active
        .try_reserve(sessions.0.len())
        .map_err(|_| SystemMonitorSnapshotAllocationFailure)?;
    for (id, session) in &sessions.0 {
        active.push((*id, session.system_monitor.clone()));
    }
    // OTP walks the implicit default session first, then custom sessions
    // from the head-inserted trace-session list (newest first).
    active.sort_unstable_by_key(|(id, _)| (*id != SESSION_DEFAULT, std::cmp::Reverse(*id)));
    Ok(active)
}

/// The scheduler could not reserve a complete per-session monitor snapshot.
/// No event edge is consumed when this happens.
#[derive(Debug, Clone, Copy)]
pub struct SystemMonitorSnapshotAllocationFailure;

/// Whether any trace session has a live message-queue watermark, including a
/// session whose receiver has exited. The latter still owns its edge state.
#[cfg(feature = "term-heap-kernel-migration")]
pub fn system_monitor_msgq_edges_on(vm: &crate::vm_registries::VmRegistries) -> bool {
    vm.trace
        .read()
        .unwrap()
        .0
        .values()
        .any(|session| session.system_monitor.long_msgq_on > 0)
}

/// Retire an exiting process as a monitor receiver in every trace session.
/// OTP clears only the receiver, leaving the configured limits and each
/// session's message-queue edge state in place.
pub fn retire_system_monitor_receiver_on(
    vm: &crate::vm_registries::VmRegistries,
    exiting: &DreamPid,
) {
    let mut sessions = vm.trace.write().unwrap();
    let mut changed = false;
    for session in sessions.0.values_mut() {
        if session.system_monitor.pid.as_ref() == Some(exiting) {
            session.system_monitor.pid = None;
            changed = true;
        }
    }
    if changed {
        let feature_mask = sessions.0.values().fold(0, |mask, session| {
            mask | system_monitor_snapshot_mask(&session.system_monitor)
        });
        vm.system_monitor_features
            .store(feature_mask, Ordering::Relaxed);
    }
}

/// Read and parse the active system monitor settings into a typed snapshot.
///
/// Called from `dreamvm-sched` at GC trigger time and after each dispatch
/// slot to check thresholds without repeated Term traversal.
///
/// The snapshot is consistent within a read lock on the trace session map.
///
/// OTP: the global scalars (`erts_system_monitor_long_gc` etc.) are set by
/// `erl_bif_trace.c::set_sysmon_global_limit` inside `erts_internal:system_monitor/3`.
pub fn get_system_monitor_snapshot() -> SystemMonitorSnapshot {
    let vm = trace_vm();
    get_system_monitor_snapshot_on(&vm)
}

/// Per-VM variant for scheduler callers that hold an explicit
/// `&VmRegistries` (the post-dispatch epilogue in `run_one` runs AFTER
/// `clear_current_vm`, so `current_or_fallback()` would read the fallback
/// rather than this scheduler's registries). Mirrors the `msacc::is_enabled_on`
/// / `scheduler_wall_time::is_enabled_on` pattern.
///
/// # Panics
///
/// Panics if `vm.trace`'s `RwLock` is poisoned, i.e. a prior
/// holder of the lock panicked while holding it.
pub fn get_system_monitor_snapshot_on(
    vm: &crate::vm_registries::VmRegistries,
) -> SystemMonitorSnapshot {
    vm.trace
        .read()
        .unwrap()
        .get(SESSION_DEFAULT)
        .map(|session| session.system_monitor.clone())
        .unwrap_or_default()
}

/// Convert already-validated canonical legacy options to a rootless snapshot.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn monitor_snapshot_from_opts(pid: DreamPid, opts: &Term) -> SystemMonitorSnapshot {
    let mut snap = SystemMonitorSnapshot {
        pid: Some(pid),
        ..Default::default()
    };
    let mut cur = opts.clone();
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

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn render_system_monitor(snap: &SystemMonitorSnapshot) -> Term {
    let Some(pid) = &snap.pid else {
        return atom_undefined();
    };
    let mut opts = term_nil();
    if snap.long_msgq_on != 0 {
        opts = Term::cons(
            Term::tuple(vec![
                atom_named("long_message_queue"),
                Term::tuple(vec![
                    Term::int(snap.long_msgq_off as i64),
                    Term::int(snap.long_msgq_on as i64),
                ]),
            ]),
            opts,
        );
    }
    for (name, value) in [
        ("long_gc", snap.long_gc_ms),
        ("long_schedule", snap.long_schedule_ms),
        ("large_heap", snap.large_heap as u64),
    ] {
        if value != 0 {
            opts = Term::cons(
                Term::tuple(vec![atom_named(name), Term::int(value as i64)]),
                opts,
            );
        }
    }
    if snap.busy_port {
        opts = Term::cons(atom_named("busy_port"), opts);
    }
    if snap.busy_dist_port {
        opts = Term::cons(atom_named("busy_dist_port"), opts);
    }
    Term::tuple(vec![Term::pid(pid.clone()), opts])
}

fn system_monitor_snapshot_mask(snap: &SystemMonitorSnapshot) -> usize {
    if snap.pid.is_none() {
        return 0;
    }
    (if snap.large_heap != 0 {
        SYSMON_LARGE_HEAP
    } else {
        0
    }) | (if snap.long_gc_ms != 0 {
        SYSMON_LONG_GC
    } else {
        0
    }) | (if snap.long_schedule_ms != 0 {
        SYSMON_LONG_SCHEDULE
    } else {
        0
    }) | (if snap.long_msgq_on != 0 {
        SYSMON_LONG_MSGQ
    } else {
        0
    }) | (if snap.busy_port { SYSMON_BUSY_PORT } else { 0 })
        | (if snap.busy_dist_port {
            SYSMON_BUSY_DIST_PORT
        } else {
            0
        })
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn system_monitor_feature_mask(opts: &Term) -> usize {
    let mut mask = 0;
    let mut cur = opts.clone();
    while let ReprView::Cons(boxed_h, boxed_t) = cur.view() {
        let (head, tail) = (boxed_h, boxed_t);
        match head.view() {
            ReprView::Atom(a) => match a.atom().as_str() {
                "busy_port" => mask |= SYSMON_BUSY_PORT,
                "busy_dist_port" => mask |= SYSMON_BUSY_DIST_PORT,
                _ => {}
            },
            ReprView::Tuple(elems) if elems.len() == 2 => {
                if let ReprView::Atom(tag) = elems[0].view() {
                    match tag.atom().as_str() {
                        "large_heap" if term_as_u64(&elems[1]).is_some() => {
                            mask |= SYSMON_LARGE_HEAP;
                        }
                        "long_gc" if term_as_u64(&elems[1]).is_some() => {
                            mask |= SYSMON_LONG_GC;
                        }
                        "long_schedule" if term_as_u64(&elems[1]).is_some() => {
                            mask |= SYSMON_LONG_SCHEDULE;
                        }
                        "long_message_queue" => {
                            if let ReprView::Tuple(pair) = elems[1].view()
                                && pair.len() == 2
                                && term_as_u64(&pair[1]).is_some_and(|on| on > 0)
                            {
                                mask |= SYSMON_LONG_MSGQ;
                            }
                        }
                        "busy_port" if system_monitor_bool_enabled(&elems[1]) => {
                            mask |= SYSMON_BUSY_PORT;
                        }
                        "busy_dist_port" if system_monitor_bool_enabled(&elems[1]) => {
                            mask |= SYSMON_BUSY_DIST_PORT;
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
        cur = tail.clone();
    }
    mask
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn system_monitor_bool_enabled(term: &Term) -> bool {
    matches!(term.view(), ReprView::Atom(a) if a.atom().as_str() == "true")
}

fn system_monitor_features_on(vm: &crate::vm_registries::VmRegistries) -> usize {
    vm.system_monitor_features.load(Ordering::Relaxed)
}

/// Whether this VM has any system monitor hook armed.
pub fn system_monitor_any_on(vm: &crate::vm_registries::VmRegistries) -> bool {
    system_monitor_features_on(vm) != 0
}

/// Whether this VM has a `long_schedule` system monitor hook armed.
pub fn system_monitor_long_schedule_on(vm: &crate::vm_registries::VmRegistries) -> bool {
    system_monitor_features_on(vm) & SYSMON_LONG_SCHEDULE != 0
}

/// Whether this VM has a `long_message_queue` system monitor hook armed.
pub fn system_monitor_long_msgq_on(vm: &crate::vm_registries::VmRegistries) -> bool {
    system_monitor_features_on(vm) & SYSMON_LONG_MSGQ != 0
}

/// Whether this VM has a `busy_port` system monitor hook armed.
pub fn system_monitor_busy_port_on(vm: &crate::vm_registries::VmRegistries) -> bool {
    system_monitor_features_on(vm) & SYSMON_BUSY_PORT != 0
}

/// Whether this VM has a `busy_dist_port` system monitor hook armed.
pub fn system_monitor_busy_dist_port_on(vm: &crate::vm_registries::VmRegistries) -> bool {
    system_monitor_features_on(vm) & SYSMON_BUSY_DIST_PORT != 0
}

/// Whether this VM has a GC-related system monitor hook armed.
pub fn system_monitor_gc_on(vm: &crate::vm_registries::VmRegistries) -> bool {
    system_monitor_features_on(vm) & (SYSMON_LARGE_HEAP | SYSMON_LONG_GC) != 0
}

/// Decode a non-negative integer term into a `u64`, saturating an out-of-range
/// bignum to `u64::MAX`. Returns `None` for non-integers or negative values.
///
/// Thresholds and watermarks are always human-scale (ms / words / message
/// counts), so saturation is a safe upper bound for the comparison sites.
#[cfg(not(feature = "term-heap-kernel-migration"))]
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

/// The threshold limits + flags + watermark a `system_monitor` option list
/// resolves to, in OTP's `struct system_monitor` shape. A limit of `0` means
/// the option is OFF (not emitted by the canonical read-back), matching OTP's
/// `term_to_limit(false) -> 0` and `make_list`'s `limit != 0` guard.
#[derive(Default)]
struct SysmonWant {
    long_gc: u64,
    long_schedule: u64,
    large_heap: u64,
    busy_port: bool,
    busy_dist_port: bool,
    /// `Some((off, on))` when `long_message_queue` is armed; `None` when off.
    long_msgq: Option<(u64, u64)>,
}

/// A threshold value: a non-negative integer (clamped up to `min`), or the atom
/// `false` -> `0` (off). OTP's `term_to_limit` (`erl_bif_trace.c`); anything
/// else is `badarg`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn sysmon_term_to_limit(t: &Term, min: u64) -> Result<u64, Exception> {
    match t.view() {
        ReprView::Atom(a) if a.atom().as_str() == "false" => Ok(0),
        _ => match term_as_u64(t) {
            Some(n) => Ok(n.max(min)),
            None => Err(Exception::badarg_no_interner()),
        },
    }
}

/// A boolean flag value: the atoms `true` / `false` (OTP's `term_to_boolean`);
/// anything else is `badarg`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn sysmon_term_to_boolean(t: &Term) -> Result<bool, Exception> {
    match t.view() {
        ReprView::Atom(a) => match a.atom().as_str() {
            "true" => Ok(true),
            "false" => Ok(false),
            _ => Err(Exception::badarg_no_interner()),
        },
        _ => Err(Exception::badarg_no_interner()),
    }
}

/// Parse + validate + canonicalise a `system_monitor` options list into OTP's
/// fixed read-back order, raising `badarg` on the cases OTP rejects.
///
/// OTP does NOT echo the caller's list verbatim. `system_monitor_2` parses the
/// list into a `struct system_monitor` (clamping `large_heap` to a minimum of
/// `16384` words and `long_gc` / `long_schedule` to `1`, treating a `false`
/// threshold value as remove), then `system_monitor_make_list` rebuilds the
/// read-back list in a FIXED order by `CONS`-prepending
/// `long_message_queue, long_gc, long_schedule, large_heap, busy_port,
/// busy_dist_port` -- so the final list is the reverse:
/// `[busy_dist_port, busy_port, {large_heap, _}, {long_schedule, _},
/// {long_gc, _}, {long_message_queue, {Off, On}}]`, omitting any off option.
///
/// A bare atom in the list is OTP's `{Atom, true}` shortcut (only meaningful
/// for `busy_port` / `busy_dist_port`). An unrecognised tag, a non-2-tuple
/// non-atom element, or a bad value is `badarg`; the prior monitor is left
/// untouched because the caller only commits the returned canonical term.
///
/// `{long_message_queue, false}` disables; `{long_message_queue, {Off, On}}`
/// requires `Off >= 0`, `On > 0`, `Off < On`.
///
/// OTP source: `erl_bif_trace.c::system_monitor_2` (parse + clamp) and
/// `system_monitor_make_list` (fixed read-back order).
///
/// # Errors
///
/// Returns `Err` with a `badarg` [`Exception`] if `opts` is not a proper
/// list, contains an unrecognised tag, a non-2-tuple/non-atom element, or a
/// value of the wrong shape for its tag (e.g. a non-boolean `busy_port`
/// value, or a `long_message_queue` value other than `false` or a valid
/// `{Off, On}` pair with `Off >= 0`, `On > 0`, `Off < On`).
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn canonicalize_system_monitor_opts(opts: &Term) -> Result<Term, Exception> {
    let mut want = SysmonWant::default();
    let mut cur = opts.clone();
    loop {
        match cur.view() {
            ReprView::Nil => break,
            ReprView::Cons(boxed_h, boxed_t) => {
                let (head, tail) = (boxed_h, boxed_t);
                // A bare atom is OTP's `{Atom, true}` shortcut.
                let (tag, val): (String, Term) = match head.view() {
                    ReprView::Atom(a) => (a.atom().as_str().to_string(), atom_named("true")),
                    ReprView::Tuple(elems) if elems.len() == 2 => match elems[0].view() {
                        ReprView::Atom(a) => (a.atom().as_str().to_string(), elems[1].clone()),
                        _ => return Err(Exception::badarg_no_interner()),
                    },
                    _ => return Err(Exception::badarg_no_interner()),
                };
                match tag.as_str() {
                    "long_gc" => want.long_gc = sysmon_term_to_limit(&val, 1)?,
                    "long_schedule" => want.long_schedule = sysmon_term_to_limit(&val, 1)?,
                    "large_heap" => want.large_heap = sysmon_term_to_limit(&val, 16384)?,
                    "busy_port" => want.busy_port = sysmon_term_to_boolean(&val)?,
                    "busy_dist_port" => want.busy_dist_port = sysmon_term_to_boolean(&val)?,
                    "long_message_queue" => match val.view() {
                        ReprView::Atom(a) if a.atom().as_str() == "false" => {
                            want.long_msgq = None;
                        }
                        ReprView::Tuple(pair) if pair.len() == 2 => {
                            match (term_as_u64(&pair[0]), term_as_u64(&pair[1])) {
                                (Some(off), Some(on)) if on > 0 && off < on => {
                                    want.long_msgq = Some((off, on));
                                }
                                _ => return Err(Exception::badarg_no_interner()),
                            }
                        }
                        _ => return Err(Exception::badarg_no_interner()),
                    },
                    _ => return Err(Exception::badarg_no_interner()),
                }
                cur = tail.clone();
            }
            // A non-proper / non-list arg is badarg.
            _ => return Err(Exception::badarg_no_interner()),
        }
    }

    // Build in OTP's CONS-prepend order: long_message_queue, long_gc,
    // long_schedule, large_heap, busy_port, busy_dist_port. Folding `cons` from
    // the tail reverses it into the read-back display order
    // `[busy_dist_port, busy_port, {large_heap, _}, {long_schedule, _},
    // {long_gc, _}, {long_message_queue, _}]`. Only non-off options are emitted.
    let mut elems: Vec<Term> = Vec::new();
    if let Some((off, on)) = want.long_msgq {
        elems.push(Term::tuple(vec![
            atom_named("long_message_queue"),
            Term::tuple(vec![Term::int(off as i64), Term::int(on as i64)]),
        ]));
    }
    if want.long_gc != 0 {
        elems.push(Term::tuple(vec![
            atom_named("long_gc"),
            Term::int(want.long_gc as i64),
        ]));
    }
    if want.long_schedule != 0 {
        elems.push(Term::tuple(vec![
            atom_named("long_schedule"),
            Term::int(want.long_schedule as i64),
        ]));
    }
    if want.large_heap != 0 {
        elems.push(Term::tuple(vec![
            atom_named("large_heap"),
            Term::int(want.large_heap as i64),
        ]));
    }
    if want.busy_port {
        elems.push(atom_named("busy_port"));
    }
    if want.busy_dist_port {
        elems.push(atom_named("busy_dist_port"));
    }
    Ok(elems
        .into_iter()
        .fold(term_nil(), |acc, t| Term::cons(t, acc)))
}

/// Apply one custom-session option diff to a private scalar copy. A rejected
/// list leaves the live session untouched.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn apply_system_monitor_option_diff(
    opts: &Term,
    want: &mut SystemMonitorSnapshot,
) -> Result<(), Exception> {
    let mut cur = opts.clone();
    loop {
        match cur.view() {
            ReprView::Nil => return Ok(()),
            ReprView::Cons(head, tail) => {
                let (tag, value) = match head.view() {
                    ReprView::Atom(atom) => (atom.atom().as_str().to_string(), atom_named("true")),
                    ReprView::Tuple(pair) if pair.len() == 2 => match pair[0].view() {
                        ReprView::Atom(atom) => (atom.atom().as_str().to_string(), pair[1].clone()),
                        _ => return Err(Exception::badarg_no_interner()),
                    },
                    _ => return Err(Exception::badarg_no_interner()),
                };
                match tag.as_str() {
                    "long_gc" => want.long_gc_ms = sysmon_term_to_limit(&value, 1)?,
                    "long_schedule" => want.long_schedule_ms = sysmon_term_to_limit(&value, 1)?,
                    "large_heap" => want.large_heap = sysmon_term_to_limit(&value, 16384)? as usize,
                    "busy_port" => want.busy_port = sysmon_term_to_boolean(&value)?,
                    "busy_dist_port" => want.busy_dist_port = sysmon_term_to_boolean(&value)?,
                    "long_message_queue" => match value.view() {
                        ReprView::Atom(atom) if atom.atom().as_str() == "false" => {
                            want.long_msgq_on = 0;
                            want.long_msgq_off = 0;
                        }
                        ReprView::Tuple(pair) if pair.len() == 2 => {
                            match (term_as_u64(&pair[0]), term_as_u64(&pair[1])) {
                                (Some(off), Some(on)) if on > 0 && off < on => {
                                    want.long_msgq_off = off as usize;
                                    want.long_msgq_on = on as usize;
                                }
                                _ => return Err(Exception::badarg_no_interner()),
                            }
                        }
                        _ => return Err(Exception::badarg_no_interner()),
                    },
                    _ => return Err(Exception::badarg_no_interner()),
                }
                cur = tail.clone();
            }
            _ => return Err(Exception::badarg_no_interner()),
        }
    }
}

/// OTP's custom-session `/3` applies a diff and returns `ok`; its session
/// tracer, rather than the `session` marker, receives monitor events.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn apply_session_system_monitor(
    session_id: u64,
    receiver: &Term,
    options: &Term,
) -> Result<Term, Exception> {
    if !matches!(options.view(), ReprView::Nil | ReprView::Cons(_, _)) {
        return Err(Exception::badarg_no_interner());
    }
    if !matches!(receiver.view(), ReprView::Atom(atom) if atom.atom().as_str() == "session") {
        return Err(Exception::badarg_no_interner());
    }
    let vm = trace_vm();
    let mut sessions = vm.trace.write().unwrap();
    let session = sessions
        .get(session_id)
        .ok_or_else(Exception::badarg_no_interner)?;
    let tracer = session
        .session_tracer
        .clone()
        .ok_or_else(Exception::badarg_no_interner)?;
    let mut next = session.system_monitor.clone();
    next.pid = Some(tracer);
    apply_system_monitor_option_diff(options, &mut next)?;
    if (next.long_msgq_on, next.long_msgq_off)
        != (
            session.system_monitor.long_msgq_on,
            session.system_monitor.long_msgq_off,
        )
    {
        next.long_msgq_epoch = next
            .long_msgq_epoch
            .checked_add(1)
            .expect("system monitor update counter exhausted");
    }
    sessions.get_or_default_mut(session_id).system_monitor = next;
    let feature_mask = sessions.0.values().fold(0, |mask, session| {
        mask | system_monitor_snapshot_mask(&session.system_monitor)
    });
    vm.system_monitor_features
        .store(feature_mask, Ordering::Relaxed);
    Ok(atom_named("ok"))
}

// ---------------------------------------------------------------------------
// Trace timestamps (observability O2)
// ---------------------------------------------------------------------------

/// Read the timestamp-type bits from a tracee's PCB `trace_flags`.
///
/// Returns `0` (no timestamp) when the process is absent from the table. Every
/// emit helper calls this so the timestamp form is sourced from one place --
/// the PCB flags union, which carries the TS bits set by `erlang:trace/3`.
#[inline]
fn tracee_ts_type(table: &dreamvm_process::ResidentOps<'_>, tracee: &DreamPid) -> u32 {
    table
        .process_trace_flags(tracee)
        .map(trace_flags::ts_type)
        .unwrap_or(0)
}

// ---------------------------------------------------------------------------
// emit_call_event -- called by the interpreter's call hook
// ---------------------------------------------------------------------------

/// Registry keys that can cover a concrete `(module, function, arity)`.
///
/// Most-specific state wins: the exact key, the arity wildcard, the function
/// wildcard, then the global catch-all (`{'_','_','_'}`). The order lets a
/// narrow disabled or paused entry override a broader active wildcard while
/// retaining the broader pattern for sibling functions.
fn covering_call_count_keys(concrete: &MfaKey) -> [MfaKey; 4] {
    [
        concrete.clone(),
        MfaKey {
            module: concrete.module.clone(),
            function: concrete.function.clone(),
            arity: u32::MAX,
        },
        MfaKey {
            module: concrete.module.clone(),
            function: "$all$".to_string(),
            arity: u32::MAX,
        },
        MfaKey {
            module: "$all$".to_string(),
            function: "$all$".to_string(),
            arity: u32::MAX,
        },
    ]
}

/// Whether any session has `call_count` tracking active right now.
///
/// The interpreter's local-`call` arm builds the callee MFA name strings and
/// scans `function_at_ip` only to feed [`maybe_increment_call_count`]. Both
/// the name allocations and the O(n) lookup are pure tax on a non-traced hot
/// loop (e.g. `fib/1`, which is one `call` per recursion and runs 2^N times).
/// This probe lets that arm skip the whole block when no call_count session is
/// active -- the same `sessions_with_call_count == 0` fast-path
/// [`maybe_increment_call_count`] checks internally, exposed so the *caller*
/// can avoid the work too, not just the callee's body.
///
/// One relaxed atomic load through the slot-scoped VM registry borrow; the
/// per-process trace-flag check stays the caller's responsibility.
#[inline]
pub fn any_call_count_active() -> bool {
    // Hot path: called per local call by the interp trace gate. Read the counter
    // through a borrow (no `Arc` clone) so the shared `VmRegistries` refcount is
    // not RMW'd on every call -- that ping-pong was 85% of CPU at +S8 (R6 #31).
    crate::vm_registries::with_current_or_fallback(|vm| {
        vm.sessions_with_call_count.load(Ordering::Relaxed) != 0
    })
}

/// Active call-profile classes for the current VM.
///
/// The interpreter's call-enter path needs three independent probes:
/// `call_count`, `call_time`, and `call_memory`. Reading them through one
/// slot-scoped VM-registry borrow keeps the default no-profile path to one
/// thread-local lookup and three relaxed loads.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct CallProfileActivity {
    /// At least one trace session has call-count profiling active.
    pub call_count: bool,
    /// At least one trace session has call-time profiling active.
    pub call_time: bool,
    /// At least one trace session has call-memory profiling active.
    pub call_memory: bool,
}

impl CallProfileActivity {
    /// Return true when any call-profile class has an active session.
    #[inline]
    pub fn any(self) -> bool {
        self.call_count || self.call_time || self.call_memory
    }
}

/// Return which call-profile hooks have any active session in this VM.
#[inline]
pub fn call_profile_activity() -> CallProfileActivity {
    crate::vm_registries::with_current_or_fallback(|vm| CallProfileActivity {
        call_count: vm.sessions_with_call_count.load(Ordering::Relaxed) != 0,
        call_time: vm.sessions_with_call_time.load(Ordering::Relaxed) != 0,
        call_memory: vm.sessions_with_call_memory.load(Ordering::Relaxed) != 0,
    })
}

/// Whether any call-profile hook has an active session in this VM.
#[inline]
pub fn any_call_profile_active() -> bool {
    call_profile_activity().any()
}

/// Fire call-profile enter hooks for a dispatched call.
///
/// `call_count` is process-independent and must fire even when the caller does
/// not have `TRACE_CALLS`. `call_time` and `call_memory` keep OTP's per-process
/// `TRACE_CALLS` gate. The common no-profile path returns after one combined
/// activity probe, avoiding three separate registry lookups at every call site.
#[inline]
pub fn call_profile_enter(
    pid: &DreamPid,
    process_trace_flags: u32,
    now_words: u64,
    module: &str,
    function: &str,
    arity: u32,
) {
    let active = call_profile_activity();
    if !active.any() {
        return;
    }

    if active.call_count {
        maybe_increment_call_count(module, function, arity);
    }

    if process_trace_flags & dreamvm_trace::flags::TRACE_CALLS == 0 {
        return;
    }
    if active.call_time {
        call_time_enter(pid, process_trace_flags, module, function, arity);
    }
    if active.call_memory {
        maybe_increment_call_memory(pid, process_trace_flags, now_words, module, function, arity);
    }
}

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
///
/// # Panics
///
/// Panics if the current VM's `trace` `RwLock` is poisoned, i.e. a prior
/// holder of the write lock panicked while holding it.
pub fn maybe_increment_call_count(module: &str, function: &str, arity: u32) {
    // Fast-path: no session has call_count tracking active. Borrow the current
    // VM registry for the zero check so an untraced call site does not clone the
    // slot-scoped Arc on every dispatch.
    if !any_call_count_active() {
        return;
    }

    let concrete_key = MfaKey {
        module: module.to_string(),
        function: function.to_string(),
        arity,
    };
    // The concrete call-site key. OTP keeps a per-code-info `call_count` word
    // for every function the breakpoint covers, so the count for a wildcard
    // pattern (`{'_','_','_'}` -- what `cprof:start/0` installs) still lands on
    // the *specific* MFA's counter, and `trace_info({M,F,A}, call_count)` reads
    // that specific counter back. DREAM mirrors this by always accumulating on
    // the concrete MFA key whenever *any* covering pattern (exact or wildcard)
    // is enabled -- never on the wildcard bucket itself -- so per-MFA read-back
    // works for cprof's module-wide profile.
    let concrete = &concrete_key;

    let vm = trace_vm();
    let mut map = vm.trace.write().unwrap();
    for reg in map.0.values_mut() {
        if !profile_patterns_have_active(&reg.call_count_patterns) {
            continue;
        }
        if profile_pattern_is_active(&reg.call_count_patterns, concrete) {
            *reg.call_counts.entry(concrete.clone()).or_insert(0) += 1;
        }
    }
}

/// Whether any session has `call_memory` tracking active right now.
///
/// The `call_memory` analogue of [`any_call_count_active`]. The interpreter's
/// call-enter hook reads this (one relaxed atomic load through the slot-scoped
/// VM registry borrow) to skip the per-pid count bookkeeping when no `tprof`
/// `call_memory` session is profiling.
#[inline]
pub fn any_call_memory_active() -> bool {
    // Hot per-call trace gate: borrow, don't clone the shared `Arc` (R6 #31).
    crate::vm_registries::with_current_or_fallback(|vm| {
        vm.sessions_with_call_memory.load(Ordering::Relaxed) != 0
    })
}

/// Flush the per-pid memory cursor for `reg` at cumulative word count
/// `now_words`: charge the elapsed `now_words - entered_words` into the
/// currently-active MFA's accumulator. Shared by [`call_memory_enter`] (flush
/// previous before advancing) and [`call_memory_return`] (flush then clear).
/// The `call_memory` analogue of [`call_time_flush_cursor`].
fn call_memory_flush_cursor(reg: &mut TraceRegistry, pid: &DreamPid, now_words: u64) {
    if let Some(frame) = reg.call_memory_cursors.get(pid).cloned() {
        let allocated = now_words.saturating_sub(frame.entered_words);
        if let Some(acc) = reg
            .call_memories
            .get_mut(&frame.mfa)
            .and_then(|m| m.get_mut(pid))
        {
            acc.words = acc.words.saturating_add(allocated);
        }
    }
}

/// Record a call-enter for `(pid, module, function, arity)` under any session
/// that has `call_memory` tracking covering that MFA, charging the process's
/// cumulative allocated-word count `now_words` so the heap WORDS allocated from
/// this entry until the *next* instrumented call in this pid is attributed to
/// this MFA.
///
/// The `call_memory` analogue of [`call_time_enter`]: it bumps the per-pid call
/// COUNT (the OTP-exact column `tprof` folds) and advances the per-pid single-
/// slot memory cursor. Where `call_time_enter` reads the monotonic clock,
/// `call_memory_enter` reads the caller-supplied cumulative allocated-word count
/// (`now_words`), the DREAM analogue of OTP's `get_allocated_words(c_p, ...)`.
///
/// **Memory model:** OTP keeps a per-process cursor (`process_breakpoint_trace_t`)
/// of the currently-running instrumented MFA plus its allocated-word baseline;
/// on each call-enter the previously-active MFA's allocated-word delta is flushed
/// and the cursor advances. DREAM mirrors that enter-side flush with a single
/// per-pid slot. The COUNT is matched against OTP exactly; the per-MFA word total
/// is allocator-shaped (DREAM's term layout is not OTP's flat-word layout), so it
/// is asserted non-zero / structurally, not byte-for-byte against C BEAM.
///
/// **`process_trace_flags` gate:** OTP only fires the call_memory breakpoint when
/// the calling process has `F_TRACE_CALLS` set (same `do_session_breakpoint` mask
/// as `call_time`). Pass the process PCB's `trace_flags` field here.
///
/// **Fast-path:** returns immediately when `sessions_with_call_memory == 0` or
/// the process has no call trace flag.
///
/// OTP source: `erts/emulator/beam/beam_bp.c::erts_trace_call_acc` with the
/// `ERTS_PSD_CALL_MEMORY_BP` slot; the per-process accounting trap is installed
/// by `erts_set_memory_trace_bif`.
///
/// # Panics
///
/// Panics if the current VM's `trace` `RwLock` is poisoned, i.e. a prior
/// holder of the write lock panicked while holding it.
pub fn maybe_increment_call_memory(
    pid: &DreamPid,
    process_trace_flags: u32,
    now_words: u64,
    module: &str,
    function: &str,
    arity: u32,
) {
    if !any_call_memory_active() {
        return;
    }
    // OTP: call_memory only fires when the process has F_TRACE_CALLS.
    if process_trace_flags & dreamvm_trace::flags::TRACE_CALLS == 0 {
        return;
    }
    let concrete = MfaKey {
        module: module.to_string(),
        function: function.to_string(),
        arity,
    };
    let vm = trace_vm();
    let mut map = vm.trace.write().unwrap();
    for reg in map.0.values_mut() {
        if !profile_patterns_have_active(&reg.call_memory_patterns) {
            continue;
        }
        if !profile_pattern_is_active(&reg.call_memory_patterns, &concrete) {
            // This MFA is not covered by this session's call_memory patterns.
            continue;
        }
        // Flush the previously-active MFA's allocated-word delta before advancing
        // the cursor to this callee. OTP: `sitem.accumulator = accum - pbt->accumulator`.
        call_memory_flush_cursor(reg, pid, now_words);
        // Bump this callee's per-pid count.
        let acc = reg
            .call_memories
            .entry(concrete.clone())
            .or_default()
            .entry(pid.clone())
            .or_default();
        acc.count = acc.count.saturating_add(1);
        // Advance the cursor to this MFA at the current word count.
        reg.call_memory_cursors.insert(
            pid.clone(),
            CallMemoryFrame {
                mfa: concrete.clone(),
                entered_words: now_words,
            },
        );
    }
}

/// Record a return for `pid` under any session that has `call_memory` tracking:
/// flush the currently-active MFA's allocated-word delta at cumulative count
/// `now_words`, then RE-ARM the per-pid cursor onto the CALLER MFA (`caller`,
/// the MFA now active at the restored return IP) if that MFA is itself
/// call_memory-covered. This is OTP's `pbt->ci = prev_info` restore: heap the
/// caller allocates between this return and its own next instrumented call is
/// charged to the caller, not the callee. The `call_memory` analogue of
/// [`call_time_return`], plus the caller-restore refinement OTP's
/// `erts_call_trace_return` performs (which DREAM's call_time intentionally
/// drops, since wall-time exclusivity is not the same correctness lever as the
/// allocated-word attribution `tprof`'s `Words > 0` filter depends on).
///
/// `caller` is `None` when the return IP resolves to no enclosing function (the
/// top frame / a sentinel), in which case the cursor is simply cleared.
///
/// OTP source: `erts/emulator/beam/beam_bp.c::erts_call_trace_return` (the
/// `ERTS_BPF_MEM_TRACE_ACTIVE` arm, `beam_bp.c:1399-1410`).
///
/// # Panics
///
/// Panics if the current VM's `trace` `RwLock` is poisoned, i.e. a prior
/// holder of the write lock panicked while holding it.
pub fn call_memory_return(pid: &DreamPid, now_words: u64, caller: Option<(&str, &str, u32)>) {
    if !any_call_memory_active() {
        return;
    }
    let caller_key = caller.map(|(m, f, a)| MfaKey {
        module: m.to_string(),
        function: f.to_string(),
        arity: a,
    });

    let vm = trace_vm();
    let mut map = vm.trace.write().unwrap();
    for reg in map.0.values_mut() {
        if !reg.call_memory_cursors.contains_key(pid) {
            continue;
        }
        // Flush the returning callee's delta.
        call_memory_flush_cursor(reg, pid, now_words);
        // Re-arm onto the caller MFA if it is covered by this session's
        // call_memory patterns; otherwise clear the cursor.
        match &caller_key {
            Some(concrete) if profile_pattern_is_active(&reg.call_memory_patterns, concrete) => {
                reg.call_memory_cursors.insert(
                    pid.clone(),
                    CallMemoryFrame {
                        mfa: concrete.clone(),
                        entered_words: now_words,
                    },
                );
            }
            _ => {
                reg.call_memory_cursors.remove(pid);
            }
        }
    }
}

/// The `call_memory` analogue of [`call_time_charge_interval`]: charge a
/// COMPLETED call's allocated-word delta to `(module, function, arity)`.
///
/// Same three steps, denominated in the process's cumulative allocated-word
/// counter instead of microseconds: flush the previously-active MFA as of
/// `entered_words`, charge `now_words - entered_words` plus one count to the
/// callee, and re-arm the cursor onto `caller` at `now_words`.
///
/// Words charged here are what DREAM's `alloc_words` counter observed across
/// the body. A native body that builds its result outside the interpreter's
/// data-construction opcodes contributes nothing, which is the same limitation
/// the interpreter's other `call_memory` sites carry; the per-pid COUNT is
/// exact either way, and that is the column `tprof` folds and filters on.
///
/// # Panics
///
/// Panics if the current VM's `trace` `RwLock` is poisoned, i.e. a prior
/// holder of the write lock panicked while holding it.
#[allow(clippy::too_many_arguments)]
pub fn call_memory_charge_interval(
    pid: &DreamPid,
    process_trace_flags: u32,
    module: &str,
    function: &str,
    arity: u32,
    entered_words: u64,
    now_words: u64,
    caller: Option<(&str, &str, u32)>,
) {
    if !any_call_memory_active() {
        return;
    }
    if process_trace_flags & dreamvm_trace::flags::TRACE_CALLS == 0 {
        return;
    }
    let concrete = MfaKey {
        module: module.to_string(),
        function: function.to_string(),
        arity,
    };
    let caller_key = caller.map(|(m, f, a)| MfaKey {
        module: m.to_string(),
        function: f.to_string(),
        arity: a,
    });
    let allocated = now_words.saturating_sub(entered_words);
    let vm = trace_vm();
    let mut map = vm.trace.write().unwrap();
    for reg in map.0.values_mut() {
        if !profile_patterns_have_active(&reg.call_memory_patterns) {
            continue;
        }
        if !profile_pattern_is_active(&reg.call_memory_patterns, &concrete) {
            continue;
        }
        call_memory_flush_cursor(reg, pid, entered_words);
        let acc = reg
            .call_memories
            .entry(concrete.clone())
            .or_default()
            .entry(pid.clone())
            .or_default();
        acc.count = acc.count.saturating_add(1);
        acc.words = acc.words.saturating_add(allocated);
        match &caller_key {
            Some(back) if profile_pattern_is_active(&reg.call_memory_patterns, back) => {
                reg.call_memory_cursors.insert(
                    pid.clone(),
                    CallMemoryFrame {
                        mfa: back.clone(),
                        entered_words: now_words,
                    },
                );
            }
            _ => {
                reg.call_memory_cursors.remove(pid);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// call_time -- per-MFA, per-pid call timing (:eprof substrate)
// ---------------------------------------------------------------------------

/// Whether any session has `call_time` tracking active right now.
///
/// The `call_time` analogue of [`any_call_count_active`]. The interpreter's
/// call-enter and `return_to` hooks read this (one relaxed atomic load through
/// the slot-scoped VM registry borrow) to skip all per-pid cursor bookkeeping
/// when no eprof-style session is profiling.
#[inline]
pub fn any_call_time_active() -> bool {
    // Hot per-call trace gate: borrow, don't clone the shared `Arc` (R6 #31).
    crate::vm_registries::with_current_or_fallback(|vm| {
        vm.sessions_with_call_time.load(Ordering::Relaxed) != 0
    })
}

/// Flush the per-pid timing cursor for `reg` at time `now`: charge the elapsed
/// `now - entered` into the currently-active MFA's accumulator. Shared by
/// `call_time_enter` (flush previous before advancing) and `call_time_return`
/// (flush then clear). Returns nothing; leaves the cursor in place.
fn call_time_flush_cursor(reg: &mut TraceRegistry, pid: &DreamPid, now: u64) {
    if let Some(frame) = reg.call_time_cursors.get(pid).cloned() {
        let elapsed = now.saturating_sub(frame.entered_us);
        if let Some(acc) = reg
            .call_times
            .get_mut(&frame.mfa)
            .and_then(|m| m.get_mut(pid))
        {
            acc.time_us = acc.time_us.saturating_add(elapsed);
        }
    }
}

/// Record a call-enter for `(pid, module, function, arity)` under any session
/// that has `call_time` tracking covering that MFA.
///
/// This is the `call_time` analogue of [`maybe_increment_call_count`]: it bumps
/// the per-pid call COUNT (the OTP-exact column eprof reports) and advances the
/// per-pid single-slot timing cursor so the wall time from this entry until the
/// *next* instrumented call in this pid is charged to this MFA.
///
/// **Timing model:** OTP keeps a per-process cursor
/// (`process_breakpoint_trace_t`) of the currently-running instrumented MFA
/// plus its entry timestamp; on each call-enter the previously-active MFA's
/// elapsed time is flushed and the cursor advances. DREAM mirrors that enter-
/// side flush with a single per-pid slot (no return-restore, to stay out of the
/// interpreter's tail-call machinery). The COUNT is matched against OTP exactly;
/// the microseconds are wall-volatile (asserted present, never by value).
///
/// **`process_trace_flags` gate:** OTP only fires the call_time breakpoint when
/// the calling process has `F_TRACE_CALLS` set (`beam_bp.c::do_session_breakpoint`:
/// `ERTS_BPF_TIME_TRACE_ACTIVE` is masked off if `!IS_SESSION_TRACED_FL(ref,
/// F_TRACE_CALLS)`). Pass the process PCB's `trace_flags` field here; when it
/// does not have `TRACE_CALLS` set, this function is a no-op.
///
/// **Fast-path:** returns immediately when no session has `call_time` active
/// or the process has no call trace flag.
///
/// OTP source: `erts/emulator/beam/beam_bp.c::erts_trace_call_acc`.
///
/// # Panics
///
/// Panics if the current VM's `trace` `RwLock` is poisoned, i.e. a prior
/// holder of the write lock panicked while holding it.
pub fn call_time_enter(
    pid: &DreamPid,
    process_trace_flags: u32,
    module: &str,
    function: &str,
    arity: u32,
) {
    if !any_call_time_active() {
        return;
    }
    // OTP: call_time only fires when the process has F_TRACE_CALLS.
    // beam_bp.c::do_session_breakpoint strips ERTS_BPF_TIME_TRACE_ACTIVE when
    // !IS_SESSION_TRACED_FL(ref, F_TRACE_CALLS).
    if process_trace_flags & dreamvm_trace::flags::TRACE_CALLS == 0 {
        return;
    }
    let now = monotonic_micros();
    let concrete = MfaKey {
        module: module.to_string(),
        function: function.to_string(),
        arity,
    };
    let vm = trace_vm();
    let mut map = vm.trace.write().unwrap();
    for reg in map.0.values_mut() {
        if !profile_patterns_have_active(&reg.call_time_patterns) {
            continue;
        }
        if !profile_pattern_is_active(&reg.call_time_patterns, &concrete) {
            // This MFA is not covered by this session's call_time patterns.
            continue;
        }
        // Flush the previously-active MFA's elapsed time before advancing the
        // cursor to this callee. OTP: `sitem.accumulator = accum - pbt->accumulator`.
        call_time_flush_cursor(reg, pid, now);
        // Bump this callee's per-pid count.
        let acc = reg
            .call_times
            .entry(concrete.clone())
            .or_default()
            .entry(pid.clone())
            .or_default();
        acc.count = acc.count.saturating_add(1);
        // Advance the cursor to this MFA at `now`.
        reg.call_time_cursors.insert(
            pid.clone(),
            CallTimeFrame {
                mfa: concrete.clone(),
                entered_us: now,
            },
        );
    }
}

/// Record a return for `pid` under any session that has `call_time` tracking:
/// flush the currently-active MFA's elapsed time and clear the per-pid cursor
/// so the next instrumented call starts fresh.
///
/// Best-effort companion to [`call_time_enter`]; not required for COUNT
/// correctness (counts come from enter alone). Fired from the interpreter's
/// `return_to`/exit seam to bound the open interval.
///
/// OTP source: `erts/emulator/beam/beam_bp.c::erts_call_trace_return`.
///
/// # Panics
///
/// Panics if the current VM's `trace` `RwLock` is poisoned, i.e. a prior
/// holder of the write lock panicked while holding it.
pub fn call_time_return(pid: &DreamPid) {
    if !any_call_time_active() {
        return;
    }
    let now = monotonic_micros();
    let vm = trace_vm();
    let mut map = vm.trace.write().unwrap();
    for reg in map.0.values_mut() {
        if reg.call_time_cursors.contains_key(pid) {
            call_time_flush_cursor(reg, pid, now);
            reg.call_time_cursors.remove(pid);
        }
    }
}

/// The monotonic microsecond reading a completed-interval charge needs at the
/// OPENING edge of a call, or `0` when no session is tracking `call_time` (in
/// which case [`call_time_charge_interval`] never reads it). Keeps the gate and
/// the clock in one place, so a caller that must sample before it knows whether
/// the call will be charged does not duplicate either.
#[inline]
#[must_use]
pub fn call_time_now_if_active() -> u64 {
    if any_call_time_active() {
        monotonic_micros()
    } else {
        0
    }
}
/// Charge a COMPLETED call interval to `(module, function, arity)` for `pid`.
///
/// The enter-side [`call_time_enter`] assumes the call is beginning now: it
/// flushes the previous cursor at the current instant and leaves the new MFA
/// cursor open. That is the wrong shape for a seam that can only fire once the
/// call is already OVER, which is the situation for an MFA served by an
/// interpreter intercept: which arm of the ordered chain claims an MFA is only
/// decidable by running it, so the trace seam runs after the body. Opening a
/// cursor there would charge the caller with the callee's time and then charge
/// the callee with the caller's next span.
///
/// A finished call needs no cursor. Both ends of the interval are known, so
/// this charges `now_us - entered_us` to the callee directly and repairs the
/// surrounding attribution the way an enter/return pair would have:
///
/// 1. the previously-active MFA is flushed as of `entered_us`, so the caller is
///    charged up to the moment this call began and not through it;
/// 2. the callee's per-pid count and accumulated time are bumped;
/// 3. the cursor is re-armed onto `caller` at the closing instant, so the
///    caller resumes accumulating from the moment this call returned.
///
/// `caller` is the MFA that regains control, or `None` when it resolves to no
/// enclosing function, in which case the cursor is cleared. Re-arming only
/// happens when the caller MFA is itself covered by the session's patterns,
/// matching [`call_memory_return`].
///
/// OTP has no separate primitive here: `erts_trace_call_acc` and
/// `erts_call_trace_return` bracket the same interval across two breakpoint
/// events, because OTP can arm the breakpoint before the body runs. This is the
/// same accounting expressed as one event.
///
/// # Panics
///
/// Panics if the current VM's `trace` `RwLock` is poisoned, i.e. a prior
/// holder of the write lock panicked while holding it.
pub fn call_time_charge_interval(
    pid: &DreamPid,
    process_trace_flags: u32,
    module: &str,
    function: &str,
    arity: u32,
    entered_us: u64,
    caller: Option<(&str, &str, u32)>,
) {
    if !any_call_time_active() {
        return;
    }
    // The closing edge is *now*: this runs at the instant the call finished.
    let now_us = monotonic_micros();
    if process_trace_flags & dreamvm_trace::flags::TRACE_CALLS == 0 {
        return;
    }
    let concrete = MfaKey {
        module: module.to_string(),
        function: function.to_string(),
        arity,
    };
    let caller_key = caller.map(|(m, f, a)| MfaKey {
        module: m.to_string(),
        function: f.to_string(),
        arity: a,
    });
    let elapsed = now_us.saturating_sub(entered_us);
    let vm = trace_vm();
    let mut map = vm.trace.write().unwrap();
    for reg in map.0.values_mut() {
        if !profile_patterns_have_active(&reg.call_time_patterns) {
            continue;
        }
        if !profile_pattern_is_active(&reg.call_time_patterns, &concrete) {
            continue;
        }
        // (1) The caller's span ends where this call began, not where it ended.
        call_time_flush_cursor(reg, pid, entered_us);
        // (2) The callee's own count and time.
        let acc = reg
            .call_times
            .entry(concrete.clone())
            .or_default()
            .entry(pid.clone())
            .or_default();
        acc.count = acc.count.saturating_add(1);
        acc.time_us = acc.time_us.saturating_add(elapsed);
        // (3) The caller resumes accumulating from the return.
        match &caller_key {
            Some(back) if profile_pattern_is_active(&reg.call_time_patterns, back) => {
                reg.call_time_cursors.insert(
                    pid.clone(),
                    CallTimeFrame {
                        mfa: back.clone(),
                        entered_us: now_us,
                    },
                );
            }
            _ => {
                reg.call_time_cursors.remove(pid);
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
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn emit_call_event(
    table: &mut dreamvm_process::ResidentOps<'_>,
    tracee: &DreamPid,
    pcb_tracer: &DreamPid,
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
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn emit_call_event_ms(
    table: &mut dreamvm_process::ResidentOps<'_>,
    tracee: &DreamPid,
    pcb_tracer: &DreamPid,
    module: &str,
    function: &str,
    args_list: Term,
    eval_ms: &dyn Fn(&Term, &Term) -> CallTraceDecision,
) -> CallTraceDecision {
    emit_call_event_ms_silent(
        table, tracee, pcb_tracer, module, function, args_list, false, eval_ms,
    )
}

/// `emit_call_event_ms` with an explicit pre-PAM `silent_before` gate.
///
/// `silent_before` is the process's `F_TRACE_SILENT` state read BEFORE the
/// match spec runs. The CURRENT event's suppression, however, is decided by the
/// POST-PAM silent state: OTP re-reads `tracee_flags = ref->flags` after
/// `erts_match_set_run_trace` (`erl_trace.c:1281`) and `return 0` (no message)
/// when `F_TRACE_SILENT` is set at that point (`erl_trace.c:1288`). So a
/// `{silent, true}` action that fires during THIS call suppresses THIS call's
/// message (not merely subsequent ones), and a `{silent, false}` action that
/// clears an already-set flag lets THIS call's message through. Each session's
/// match spec still runs regardless, so the silent toggles take effect. The
/// aggregated [`CallTraceDecision`] carries the actions for the caller to apply
/// to the PCB for subsequent calls.
///
/// # Panics
///
/// Panics if the current VM's `trace` `RwLock` is poisoned, i.e. a prior
/// holder of the write lock panicked while holding it.
#[allow(clippy::too_many_arguments)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn emit_call_event_ms_silent(
    table: &mut dreamvm_process::ResidentOps<'_>,
    tracee: &DreamPid,
    pcb_tracer: &DreamPid,
    module: &str,
    function: &str,
    args_list: Term,
    silent_before: bool,
    eval_ms: &dyn Fn(&Term, &Term) -> CallTraceDecision,
) -> CallTraceDecision {
    let Some(tracee_identity) = table.resident_pid(tracee) else {
        return CallTraceDecision::suppress();
    };
    // The arity used for the per-MFA pattern lookup.
    //
    // `args_list` is EITHER the real argument list (the default `call` form)
    // OR a bare arity integer (when the tracee has `F_TRACE_ARITY_ONLY` set --
    // OTP sends `{M,F,Arity}` not `{M,F,Args}`; fprof always sets `arity`).
    // Counting Cons cells gives the arity for the list form; for the int form
    // the integer IS the arity. Deriving arity by walking the term yields 0 for
    // the int form, which would miss a concrete-arity pattern (e.g. `classify/1`)
    // and fall through to the `DISABLE_SENTINEL` -> spuriously SUPPRESS every
    // call event under `arity` tracing. Read the int directly to fix that.
    //
    // OTP: `erts_call_trace` does the pattern match against the real arity
    // regardless of `F_TRACE_ARITY_ONLY`; the flag only changes the BUILT mfa
    // tuple (`erl_trace.c` `arity` vs `args`).
    let arity = match args_list.view() {
        ReprView::Int(n) if n >= 0 => n as u32,
        _ => {
            let mut n = 0u32;
            let mut cur = &args_list;
            while let ReprView::Cons(_cell_h, cell_t) = cur.view() {
                n += 1;
                cur = cell_t;
            }
            n
        }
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
    let emit_targets: Vec<(DreamPid, CallTraceDecision)> = {
        let vm = trace_vm();
        let mut map = vm.trace.write().unwrap();
        let mut targets = Vec::new();

        for (session_id, reg) in map.0.iter_mut() {
            // Resolve the tracer for this session.
            // Priority: per-session tracees map -> PCB tracer (legacy fallback
            // for SESSION_DEFAULT only).
            let session_tracer: DreamPid =
                if let Some((session_flags, tracer)) = reg.tracees.get(&tracee_identity) {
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

            // Look up the call-trace pattern (breakpoint) for this MFA in this
            // session (probe order: exact -> arity-wildcard -> func-wildcard ->
            // catch-all). `registry_mfa_pattern` always returns `Some`; when no
            // pattern covers the MFA -- including a session with no call-trace
            // patterns at all (e.g. a breakpoint-only `call_count`/`call_time`
            // profiling session, or a process that has the `call` flag set but
            // no `dbg:tpl` pattern installed yet) -- it returns
            // `Some(Disable)`, so no call message is emitted. Call-trace
            // patterns are a strict whitelist (OTP semantics): a function
            // without an installed breakpoint is never traced.
            let mut decision = match registry_mfa_pattern(reg, module, function, arity) {
                // No breakpoint covers this MFA on this session -- suppress.
                // (`registry_mfa_pattern` returns `Some(Disable)`, never `None`,
                // for the no-coverage case; the `None` arm is defensive.)
                None | Some(MatchSpecValue::Disable) => continue,
                Some(MatchSpecValue::Enable) => CallTraceDecision::emit(),
                // A real match-spec: evaluate it against the args via the
                // interpreter-supplied evaluator (the shared ETS engine).
                Some(MatchSpecValue::MatchSpec(ms_term)) => {
                    let d = eval_ms(ms_term.as_term(), &args_list);
                    if !d.emit {
                        // pam_result == am_false: suppress this session's
                        // message, but still surface return_trace/silent --
                        // OTP returns return_flags even on am_false
                        // (`erl_trace.c:1273`). Carry the decision forward so
                        // the aggregate reflects it. `return_to` is NOT armed on
                        // the `false` path (OTP returns before the `local &&
                        // F_TRACE_RETURN_TO` check at `erl_trace.c:1295-1302`).
                        targets.push((session_tracer, d));
                        continue;
                    }
                    d
                }
            };

            // return_to arming (`local` half): a `[local]` breakpoint that
            // emits a call message arms the process's `return_to` event (OTP
            // `erl_trace.c:1300`). The covering pattern's scope is tracked in
            // distinct `reg.local_patterns` surface. A `global` (`dbg:tp`)
            // breakpoint never arms `return_to`. The process-flag half
            // (`F_TRACE_RETURN_TO`) is checked by the interpreter at the call
            // site.
            let key = MfaKey {
                module: module.to_string(),
                function: function.to_string(),
                arity,
            };
            decision.return_to = covering_pattern_key(reg, &key)
                .map(|(_, is_local)| is_local)
                .unwrap_or(false);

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
        aggregate.return_to |= d.return_to;
        if let Some(s) = d.silent {
            aggregate.silent = Some(s);
        }
        // enable_trace / disable_trace ops accumulate across sessions in
        // evaluation order (OTP applies each PAM action as it runs; DREAM
        // applies the aggregated list once after the session walk).
        aggregate.flag_ops.extend(d.flag_ops.iter().cloned());
        aggregate.emit |= d.emit;
    }

    // Post-PAM `F_TRACE_SILENT` re-read (`erl_trace.c:1281`). OTP decides the
    // CURRENT event's suppression from the flag state AFTER the match spec ran,
    // not before it: a `{silent, true}` firing on this call suppresses this
    // call's message, and a `{silent, false}` clearing an already-set flag lets
    // this call's message through. The PCB carries one silent flag, so the
    // aggregate's `silent` (the union simplification, see below) is the
    // post-PAM state; when no session touched silent, it stays `silent_before`.
    let silent_now = match aggregate.silent {
        Some(s) => s,
        None => silent_before,
    };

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
        if !decision.emit || silent_now {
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
            pid_term(table, tracee),
            atom_named("call"),
            mfa_tuple,
        ];
        if let Some(msg) = &decision.message {
            elems.push(msg.clone());
        }
        let msg = finish_trace_message(elems, ts);
        // Route to the port tracer (queued for the post-slot IP-tracer drain)
        // or the process tracer's mailbox.
        route_trace_event(table, tracee, session_tracer, msg);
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
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn emit_return_to_event(
    table: &mut dreamvm_process::ResidentOps<'_>,
    tracee: &DreamPid,
    tracer: &DreamPid,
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
            pid_term(table, tracee),
            atom_named("return_to"),
            mfa,
        ],
        ts,
    );
    route_trace_event(table, tracee, tracer, msg);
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
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn emit_return_from_event(
    table: &mut dreamvm_process::ResidentOps<'_>,
    tracee: &DreamPid,
    tracer: &DreamPid,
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
            pid_term(table, tracee),
            atom_named("return_from"),
            mfa,
            ret_val,
        ],
        ts,
    );
    route_trace_event(table, tracee, tracer, msg);
}

/// Emit `{trace, Pid, exception_from, {M,F,Arity}, {Class,Value}}` when an
/// exception unwinds through a frame armed with the `{exception_trace}`
/// match-spec action.
///
/// The follow-on half of `{exception_trace}`: O1 landed the
/// `return_from`-on-normal-return half (exception_trace is a strict superset
/// of return_trace -- a function that returns normally produces `return_from`
/// under both); this fires `exception_from` instead when the traced call
/// raises rather than returns. The interpreter's `raise_exception` collects the
/// armed-frame marks it unwinds past and the dispatcher drains them here, so
/// the events land in OTP's order (innermost frame first, after the `call`).
///
/// `Class` is the exception class atom (`error` / `exit` / `throw`) and `Value`
/// is the reason term, exactly as they stand at unwind time (an uncaught
/// `throw` is still `{throw, V}` here -- OTP promotes it to `{nocatch, V}` only
/// at process termination, one layer up).
///
/// OTP: `erts_trace_exception` (`erl_trace.c:1131`, builds the
/// `{Class, Value}` info tuple and routes it through the same `send_to_tracer`
/// path as `return_from`).
#[allow(clippy::too_many_arguments)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn emit_exception_from_event(
    table: &mut dreamvm_process::ResidentOps<'_>,
    tracee: &DreamPid,
    tracer: &DreamPid,
    module: &str,
    function: &str,
    arity: u32,
    class: Term,
    value: Term,
) {
    let mfa = Term::tuple(vec![
        atom_named(module),
        atom_named(function),
        Term::int(arity as i64),
    ]);
    let class_value = Term::tuple(vec![class, value]);
    let ts = tracee_ts_type(table, tracee);
    let msg = finish_trace_message(
        vec![
            atom_named("trace"),
            pid_term(table, tracee),
            atom_named("exception_from"),
            mfa,
            class_value,
        ],
        ts,
    );
    route_trace_event(table, tracee, tracer, msg);
}

// ---------------------------------------------------------------------------
// emit_send_event -- called by the interpreter's op_send hook
// ---------------------------------------------------------------------------

/// Whether any session that would report this tracee's `send` (or
/// `'receive'`) events currently has that event class turned on.
///
/// The `send` and `'receive'` process flags say *whether* a process is
/// observed; the session's event pattern says *whether that class is reported
/// at all*. Both must hold. OTP checks the pattern per session immediately
/// before building the message -- `erl_trace.c`'s `trace_send` reads
/// `ref->session->send_tracing[erts_active_bp_ix()]` and returns without
/// emitting when the slot is off, and `trace_receive` does the same with
/// `receive_tracing`.
///
/// A session that turns the class off while leaving the flag on is not a
/// contrived case: `trace_sessions:init_group/2` builds exactly that shape
/// for its dummy sessions -- `trace:send(S, false, [])` and then
/// `trace:process(S, all, true, [send])` -- and its `end_per_testcase` fails
/// the case if the dummy tracer receives anything.
///
/// Sessions are located through the same per-session `tracees` map the call
/// dispatch walks. A tracee no session claims for this class carries the
/// legacy `erlang:trace/3` registration, whose pattern is the default
/// session's slot.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn event_class_reported(
    table: &dreamvm_process::ResidentOps<'_>,
    tracee: &DreamPid,
    class: u32,
) -> bool {
    // The `tracees` map is keyed by the resident identity, the same
    // normalization `route_trace_event` and the call dispatch apply before any
    // registry lookup. Querying with the caller's own pid handle misses the
    // entry whose slot decides.
    let Some(tracee) = table.resident_pid(tracee) else {
        return false;
    };
    let tracee = &tracee;
    let vm = trace_vm();
    let map = vm.trace.read().unwrap();
    fn slot_of(reg: &TraceRegistry, class: u32) -> &EventTracing {
        if class == trace_flags::TRACE_RECEIVE {
            &reg.recv_tracing
        } else {
            &reg.send_tracing
        }
    }
    let mut claimed = false;
    for reg in map.0.values() {
        // A session claims the tracee either by an explicit registration or,
        // for a process that was spawned after `trace:process(S, all, ...)`,
        // by the new-process flags it inherited from. Both are that session's
        // doing, so both consult that session's slot.
        let explicit = reg
            .tracees
            .get(tracee)
            .is_some_and(|(flags, _)| flags & class != 0);
        if !explicit && reg.new_process_flags & class == 0 {
            continue;
        }
        claimed = true;
        if slot_of(reg, class).on {
            return true;
        }
    }
    if claimed {
        return false;
    }
    map.get(SESSION_DEFAULT)
        .is_none_or(|reg| slot_of(reg, class).on)
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn build_send_event(
    table: &dreamvm_process::ResidentOps<'_>,
    tracee: &DreamPid,
    msg: Term,
    to: Term,
) -> Term {
    let ts = tracee_ts_type(table, tracee);
    finish_trace_message(
        vec![
            atom_named("trace"),
            pid_term(table, tracee),
            atom_named("send"),
            msg,
            to,
        ],
        ts,
    )
}

/// Emit a `{trace, From, send, Msg, To}` event to the tracer.
///
/// Called immediately before delivery when the sender's `TRACE_SEND` flag is
/// set. Suppressed when the reporting session's `send` pattern is off, which
/// is the check OTP's `trace_send` makes on `session->send_tracing` before it
/// builds anything.
///
/// OTP: `trace_send` / `trace_send_session` in `erl_trace.c`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn emit_send_event(
    table: &mut dreamvm_process::ResidentOps<'_>,
    tracee: &DreamPid,
    tracer: &DreamPid,
    msg: Term,
    to: Term,
) {
    if !event_class_reported(table, tracee, TRACE_SEND) {
        return;
    }
    let event_msg = build_send_event(table, tracee, msg, to);
    route_trace_event(table, tracee, tracer, event_msg);
}

/// Emit a successful Rustler NIF send's ordinary process-trace event.
///
/// The event uses the same builder and routing policy as [`emit_send_event`].
/// Its prepared-send handle adds one narrow route: when a sibling target is
/// also the tracer, the target's liveness reservation stages the trace before
/// the payload despite a concurrent close, and the payload commit wakes once
/// for both entries.
///
/// Rustler compatibility seam. DREAM-native sends should use
/// [`emit_send_event`] and ordinary scoped resident delivery.
#[doc(hidden)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn emit_prepared_nif_send_event(
    table: &mut dreamvm_process::ResidentOps<'_>,
    prepared: &PreparedNifSend,
    tracee: &DreamPid,
    tracer: &DreamPid,
    msg: Term,
    to: Term,
) {
    if !event_class_reported(table, tracee, TRACE_SEND) {
        return;
    }
    let event_msg = build_send_event(table, tracee, msg, to);
    route_trace_event_with_prepared_nif(table, tracee, tracer, event_msg, Some(prepared));
}

/// Admit, trace, and commit one Rustler `enif_send(env, pid, NULL, message)`.
///
/// Both normal and dirty Rustler calls enter here while the caller's scheduler
/// owns its authoritative resident state. Keeping the three phases together
/// preserves ERTS's trace-before-payload ordering and the null-message-env
/// undefined-token behavior across both scheduling classes.
#[doc(hidden)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn execute_nif_send(
    table: &mut dreamvm_process::ResidentOps<'_>,
    caller: &DreamPid,
    target: &DreamPid,
    msg: Term,
) -> bool {
    // `prepare_nif_send` is the authority and liveness gate for both resident
    // and sibling-owned targets. Requiring a resident lookup here would reject
    // a valid same-VM target before the inbox directory can route it.
    let Some(prepared) = table.prepare_nif_send(caller, target) else {
        return false;
    };

    // The prepared sibling route holds a liveness reservation rather than the
    // producer mutex, so the tracer may safely be the receiver itself.
    let (flags, tracer) = process_trace_pair(table, caller);
    if flags & TRACE_SEND != 0
        && let Some(tracer) = tracer
    {
        emit_prepared_nif_send_event(
            table,
            &prepared,
            caller,
            &tracer,
            msg.clone(),
            Term::pid(target.clone()),
        );
    }
    table.commit_nif_send(prepared, &msg);
    true
}

// ---------------------------------------------------------------------------
// emit_recv_event -- called when a message becomes visible in the mailbox
// ---------------------------------------------------------------------------

/// Emit a `{trace, Pid, 'receive', Msg}` event to the tracer.
///
/// Called from the scheduler-installed resident enqueue hook when a
/// message becomes visible in the mailbox and `TRACE_RECEIVE` is set.
/// Suppressed when the reporting session's `'receive'` pattern is off, the
/// check OTP's `trace_receive` makes on `session->receive_tracing`.
///
/// OTP: `trace_receive` / `trace_receive_session` in `erl_trace.c`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn emit_recv_event(
    table: &mut dreamvm_process::ResidentOps<'_>,
    tracee: &DreamPid,
    tracer: &DreamPid,
    msg: Term,
) {
    if !event_class_reported(table, tracee, trace_flags::TRACE_RECEIVE) {
        return;
    }
    let ts = tracee_ts_type(table, tracee);
    let event_msg = finish_trace_message(
        vec![
            atom_named("trace"),
            pid_term(table, tracee),
            atom_named("receive"),
            msg,
        ],
        ts,
    );
    route_trace_event(table, tracee, tracer, event_msg);
}

/// Emit ordinary receive tracing for one message that just became visible in
/// `receiver`'s mailbox.
///
/// OTP fires this from `handle_message_enqueued_tracing`, not from the receive
/// expression that later removes a matching message. Keeping this callback in
/// the trace crate lets resident process authority own the visibility point
/// without depending upward on trace term construction or tracer routing.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn emit_receive_on_enqueue(
    table: &mut dreamvm_process::ResidentOps<'_>,
    receiver: &DreamPid,
    msg: &Term,
) {
    use dreamvm_trace::flags::TRACE_RECEIVE;

    let (trace_flags, tracer) = process_trace_pair(table, receiver);
    if trace_flags & TRACE_RECEIVE != 0
        && let Some(tracer) = tracer
        && tracer != *receiver
    {
        emit_recv_event(table, receiver, &tracer, msg.clone());
    }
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
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn emit_spawn_event(
    table: &mut dreamvm_process::ResidentOps<'_>,
    parent: &DreamPid,
    tracer: &DreamPid,
    child: &DreamPid,
    module: &str,
    function: &str,
    args: Term,
) {
    let mfa = Term::tuple(vec![atom_named(module), atom_named(function), args]);
    let ts = tracee_ts_type(table, parent);
    let msg = finish_trace_message(
        vec![
            atom_named("trace"),
            pid_term(table, parent),
            atom_named("spawn"),
            pid_term(table, child),
            mfa,
        ],
        ts,
    );
    route_trace_event(table, parent, tracer, msg);
}

/// Emit a `{trace, ChildPid, spawned, ParentPid, {M, F, Args}}` event.
///
/// The child-side counterpart to [`emit_spawn_event`]: when a freshly-spawned
/// child INHERITS tracing via `set_on_spawn` / `set_on_first_spawn` (so it now
/// carries `TRACE_PROCS` + a tracer), OTP delivers a `spawned` event ON THE
/// CHILD, paired right after the parent's `spawn`. The `tracee` is the child;
/// the data carries the parent pid + the spawn MFA.
///
/// OTP: `trace_proc_spawn(p, am_spawned, parent_id, mod, func, args)` in
/// `erl_process.c:12899` (the `ERTS_IS_P_TRACED_FL(p, F_TRACE_PROCS)` branch of
/// `erl_create_process`).
#[allow(clippy::too_many_arguments)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn emit_spawned_event(
    table: &mut dreamvm_process::ResidentOps<'_>,
    child: &DreamPid,
    tracer: &DreamPid,
    parent: &DreamPid,
    module: &str,
    function: &str,
    args: Term,
) {
    let mfa = Term::tuple(vec![atom_named(module), atom_named(function), args]);
    let ts = tracee_ts_type(table, child);
    let msg = finish_trace_message(
        vec![
            atom_named("trace"),
            pid_term(table, child),
            atom_named("spawned"),
            pid_term(table, parent),
            mfa,
        ],
        ts,
    );
    route_trace_event(table, child, tracer, msg);
}

// ---------------------------------------------------------------------------
// emit_exit_event -- called by the scheduler before exit_process
// ---------------------------------------------------------------------------

/// Emit a `{trace, Pid, exit, Reason}` event to the tracer.
///
/// Called from the scheduler before the common resident exit walk when
/// `TRACE_PROCS` is set on the exiting process.
///
/// `tracer` is the tracer PID read from the process's PCB before the process
/// is removed from the table.
///
/// OTP: `trace_proc(p, ..., am_exit, reason)` in `erl_process.c:14216`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn emit_exit_event(
    table: &mut dreamvm_process::ResidentOps<'_>,
    tracee: &DreamPid,
    tracer: &DreamPid,
    reason: Term,
) {
    // Read the TS form before the caller removes the process from the table
    // (this helper runs before `exit_process`, so the PCB flags are still live).
    let ts = tracee_ts_type(table, tracee);
    let msg = finish_trace_message(
        vec![
            atom_named("trace"),
            pid_term(table, tracee),
            atom_named("exit"),
            reason,
        ],
        ts,
    );
    route_trace_event(table, tracee, tracer, msg);
}

// ---------------------------------------------------------------------------
// emit_gc_event -- called by the scheduler around gc_minor/gc_major
// ---------------------------------------------------------------------------

/// Build the 11-key `erts_process_gc_info` proplist from a [`GcInfoSnapshot`].
///
/// This is the SINGLE source for the GC-counter proplist that both
/// `process_info(Pid, garbage_collection_info)` and the `garbage_collection`
/// trace events report. OTP has exactly one source too: `trace_gc` calls
/// `erts_process_gc_info` -- the same function `ERTS_PI_IX_GARBAGE_COLLECTION_INFO`
/// calls -- and only prepends `{wordsize, Size}` to its result
/// (`erl_trace.c:1439`). Building the trace list separately is how the two
/// paths drift, so they share this builder instead.
///
/// Key order is OTP's `tags[]` array in `erl_gc.c::erts_process_gc_info`,
/// emitted head-first: `old_heap_block_size, heap_block_size, mbuf_size,
/// recent_size, stack_size, old_heap_size, heap_size, bin_vheap_size,
/// bin_vheap_block_size, bin_old_vheap_size, bin_old_vheap_block_size`.
///
/// `stack_size` is threaded by the caller because it is a layer-7 value
/// (OTP `STACK_START(p) - p->stop`): the self-`process_info` intercept in the
/// interpreter has the Y-stack watermark in hand, while the cross-process
/// serve point and the scheduler's GC-trace emit point do not and pass `0`.
/// `mbuf_size` is `0` by construction: DREAM has no off-heap message-fragment
/// (`MBUF`) chain to size. Both bounds are documented on [`GcInfoSnapshot`].
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn gc_info_proplist(gc: &GcInfoSnapshot, stack_size: usize) -> Term {
    let kv = |k: &str, v: usize| Term::tuple(vec![atom_named(k), Term::int(v as i64)]);
    [
        kv("old_heap_block_size", gc.old_heap_block_size),
        kv("heap_block_size", gc.heap_block_size),
        kv("mbuf_size", 0),
        kv("recent_size", gc.recent_size),
        kv("stack_size", stack_size),
        kv("old_heap_size", gc.old_heap_size),
        kv("heap_size", gc.heap_size),
        kv("bin_vheap_size", gc.bin_vheap_size),
        kv("bin_vheap_block_size", gc.bin_vheap_block_size),
        kv("bin_old_vheap_size", gc.bin_old_vheap_size),
        kv("bin_old_vheap_block_size", gc.bin_old_vheap_block_size),
    ]
    .into_iter()
    .rev()
    .fold(Term::nil(), |tail, h| Term::cons(h, tail))
}

/// Emit `{trace, Pid, gc_minor_start | gc_major_start | gc_minor_end | gc_major_end, Info}`.
///
/// `what` is one of `"gc_minor_start"`, `"gc_minor_end"`, `"gc_major_start"`,
/// `"gc_major_end"` -- mirroring OTP's `am_gc_minor_start` etc.
///
/// `Info` is `[{wordsize, Wordsize} | gc_info_proplist(gc_info)]`: exactly
/// OTP's construction, so the trace list and
/// `process_info(Pid, garbage_collection_info)` cannot disagree.
///
/// `wordsize` is NOT a heap size. OTP passes `trace_gc`'s `size` argument
/// straight through as `{wordsize, size}` (`erl_trace.c:1462`), and the four
/// `erl_gc.c` call sites pass two different quantities:
///
///   - `gc_minor_start` / `gc_major_start` (`erl_gc.c:802`, `:827`): `need`,
///     the word count the allocation that triggered this collection asked
///     for. `0` for a collection with no pending allocation request (an
///     explicit `erlang:garbage_collect/0,1`).
///   - `gc_minor_end` / `gc_major_end` (`erl_gc.c:810`, `:870`):
///     `reclaimed_now`, the words this collection reclaimed
///     (`size_before - size_after`, `erl_gc.c:1476` / `:1922`).
///
/// The caller computes both; this function only forwards.
///
/// OTP source:
///   `erl_trace.c:1439` (`trace_gc`): calls `erts_process_gc_info` then
///   prepends `{wordsize, size}`.
///   `erl_gc.c::erts_process_gc_info`: the 11-key list.
///
/// Verified against OTP 29.0.5:
///   key order = `[wordsize, old_heap_block_size, heap_block_size, mbuf_size,
///                 recent_size, stack_size, old_heap_size, heap_size,
///                 bin_vheap_size, bin_vheap_block_size, bin_old_vheap_size,
///                 bin_old_vheap_block_size]`
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn emit_gc_event(
    table: &mut dreamvm_process::ResidentOps<'_>,
    tracee: &DreamPid,
    tracer: &DreamPid,
    what: &str,
    wordsize: usize,
    gc_info: &GcInfoSnapshot,
) {
    // `[{wordsize, Wordsize} | erts_process_gc_info(p)]` -- OTP's exact shape.
    // `stack_size` is 0 here for the same reason the cross-process
    // `process_info` arm reports 0: the scheduler's emit point holds
    // `&mut dreamvm_process::ResidentOps<'_>`, not the running task's Y-stack watermark.
    let info = Term::cons(
        Term::tuple(vec![atom_named("wordsize"), Term::int(wordsize as i64)]),
        gc_info_proplist(gc_info, 0),
    );

    let ts = tracee_ts_type(table, tracee);
    let msg = finish_trace_message(
        vec![
            atom_named("trace"),
            pid_term(table, tracee),
            atom_named(what),
            info,
        ],
        ts,
    );
    route_trace_event(table, tracee, tracer, msg);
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
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn emit_proc_event(
    table: &mut dreamvm_process::ResidentOps<'_>,
    tracee: &DreamPid,
    tracer: &DreamPid,
    what: &str,
    data: Term,
) {
    let ts = tracee_ts_type(table, tracee);
    let msg = finish_trace_message(
        vec![
            atom_named("trace"),
            pid_term(table, tracee),
            atom_named(what),
            data,
        ],
        ts,
    );
    route_trace_event(table, tracee, tracer, msg);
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
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn emit_sched_event(
    table: &mut dreamvm_process::ResidentOps<'_>,
    tracee: &DreamPid,
    tracer: &DreamPid,
    what: &str,
    mfa: Term,
) {
    let ts = tracee_ts_type(table, tracee);
    let msg = finish_trace_message(
        vec![
            atom_named("trace"),
            pid_term(table, tracee),
            atom_named(what),
            mfa,
        ],
        ts,
    );
    route_trace_event(table, tracee, tracer, msg);
}

// ---------------------------------------------------------------------------
// Helper: read (trace_flags, tracer) from a process without holding a borrow
// ---------------------------------------------------------------------------

/// Read `(trace_flags, tracer)` from `table[pid]`.
///
/// Returns `(0, None)` if the process is not in the table.  The caller can
/// use this to make a cheap flag check before constructing event terms.
#[inline]
pub fn process_trace_pair(
    table: &dreamvm_process::ResidentOps<'_>,
    pid: &DreamPid,
) -> (u32, Option<DreamPid>) {
    // `effective_trace_flags` honors the `sensitive` process flag: a sensitive
    // tracee reports zero active trace flags, so every shared emission gate is
    // suppressed just as OTP does when `all_trace_flags` collapses to
    // `F_SENSITIVE`.
    table.process_trace_pair(pid)
}

/// Check whether a call to `(module, function, arity)` should generate a
/// trace event for the process identified by `process_pid`.
///
/// Walks ALL sessions in the `SessionMap`.  For each session, checks whether
/// the session has a call-trace pattern (a breakpoint) that matches the MFA.
///
/// Returns `true` if ANY session has a matching, non-disabled pattern.
///
/// **Trace patterns are a strict whitelist** (OTP semantics). The `call`
/// process flag enables call tracing, but a `{trace,_,call,_}` message is
/// only emitted for functions that carry a trace breakpoint -- i.e. an MFA
/// for which `erlang:trace_pattern/3` (or `trace:function/4`) installed a
/// pattern. A process with the `call` flag set but NO pattern covering the
/// called MFA traces NOTHING. This is what `dbg:p(Pid, call)` followed by
/// `dbg:tpl(M, F, A)` relies on: only `M:F/A` is traced, not every function
/// the process happens to call (`dbg` calls dozens of its own internals
/// between arming the flag and installing the pattern).
///
/// **Fast-paths:**
///   - If `process_trace_flags & TRACE_CALLS == 0`: call tracing is off for
///     this process, return `false` immediately without locking.
///   - If `SESSIONS_WITH_PATTERNS == 0`: no session has any call-trace
///     pattern, so no MFA carries a breakpoint -- nothing is traced. Returns
///     `false` without acquiring the `SessionMap` lock (the common case when
///     only the `call` flag was set, e.g. mid-`dbg:p`).
///
/// OTP analog: `erts_call_trace_enabled` / the per-function `GenericBp`
/// breakpoint lookup in `erl_trace.c` / `beam_bp.c`, which requires a
/// breakpoint to be installed for the called function before any call trace
/// message is generated.
///
/// # Panics
///
/// Panics if the current VM's `trace` `RwLock` is poisoned, i.e. a prior
/// holder of the read lock panicked while holding it.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn call_trace_active(
    process_trace_flags: u32,
    module: &str,
    function: &str,
    arity: u32,
) -> bool {
    if process_trace_flags & TRACE_CALLS == 0 {
        return false;
    }

    // Fast-path: if no session has any call-trace pattern, no MFA carries a
    // breakpoint, so no call trace message can fire -- the `call` flag alone
    // traces nothing (OTP whitelist semantics). Reads the per-VM counter;
    // avoids acquiring the SessionMap read lock in the common case where the
    // process has the `call` flag but no pattern has been installed yet.
    if trace_vm().sessions_with_patterns.load(Ordering::Relaxed) == 0 {
        return false;
    }

    let vm = trace_vm();
    let map = vm.trace.read().unwrap();

    // Walk all sessions.  For each, check if a non-disabled pattern covers
    // this MFA (the per-function breakpoint).
    //
    // Note: we intentionally do NOT require that the calling pid be present
    // in session.tracees here -- `call_trace_active` is called with only
    // the PCB flags, not the pid, to keep the interpreter hot-path cheap.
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

    false
}

/// Return the [`MatchSpecValue`] that governs `(module, function, arity)` in
/// `reg`. The local surface is resolved first, then the global surface. Each
/// uses exact MFA, arity-wildcard, function-wildcard, catch-all precedence.
///
/// Always returns `Some`: when no installed pattern covers this MFA (including
/// the case where the session has no call-trace patterns at all), returns
/// `Some(&DISABLE_SENTINEL)` so the caller's `Some(Disable) => continue` arm
/// fires and no call message is emitted. Call-trace patterns are a strict
/// whitelist -- a function without a breakpoint is never traced, even when the
/// process carries the `call` flag (OTP semantics).
///
/// OTP: the per-function breakpoint lookup in `erts_call_trace` /
/// `erts_bif_trace_pattern_helper`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn registry_mfa_pattern<'a>(
    reg: &'a TraceRegistry,
    module: &str,
    function: &str,
    arity: u32,
) -> Option<&'a MatchSpecValue> {
    if reg.patterns.is_empty() && reg.local_patterns.is_empty() {
        // No call-trace pattern -> no breakpoint -> the `call` flag traces
        // nothing for this session (OTP whitelist semantics).
        return Some(&DISABLE_SENTINEL);
    }
    let key = MfaKey {
        module: module.to_string(),
        function: function.to_string(),
        arity,
    };
    for surface in [&reg.local_patterns, &reg.patterns] {
        if let Some((_, msv)) = surface_covering_pattern(surface, &key)
            && !matches!(msv, MatchSpecValue::Disable)
        {
            return Some(msv);
        }
    }
    // Patterns exist but none cover this MFA: caller must NOT trace. Return a
    // sentinel Disable so the caller's `Some(Disable) => continue` arm fires.
    Some(&DISABLE_SENTINEL)
}

/// Shared `Disable` value returned by [`registry_mfa_pattern`] when patterns
/// exist but none cover the queried MFA (explicit-whitelist semantics).
#[cfg(not(feature = "term-heap-kernel-migration"))]
static DISABLE_SENTINEL: MatchSpecValue = MatchSpecValue::Disable;

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn registry_mfa_trace_active(
    reg: &TraceRegistry,
    module: &str,
    function: &str,
    arity: u32,
) -> bool {
    !matches!(
        registry_mfa_pattern(reg, module, function, arity),
        None | Some(MatchSpecValue::Disable)
    )
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(all(test, not(feature = "term-heap-kernel-migration")))]
mod tests {
    use super::*;
    use dreamvm_term::{ReprView, Term};
    use dreamvm_trace::flags::{TRACE_RECEIVE, TRACE_SEND};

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

    fn exception_reason(error: &Exception) -> &str {
        match error.value.view() {
            ReprView::Atom(atom) => atom.atom().as_str(),
            other => panic!("exception reason must be an atom, got {other:?}"),
        }
    }

    fn assert_exception_cause(error: &Exception, expected: &str) {
        let info = error
            .top_frame_error_info
            .as_ref()
            .expect("exception must carry EEP-54 error info");
        let ReprView::Map(map) = info.view() else {
            panic!("error info must be a map, got {info:?}");
        };
        let cause = map
            .as_slice()
            .iter()
            .find(|(key, _)| {
                matches!(key.view(), ReprView::Atom(atom) if atom.atom().as_str() == "cause")
            })
            .map(|(_, value)| value)
            .expect("error info must include a cause");
        assert!(
            matches!(cause.view(), ReprView::Atom(atom) if atom.atom().as_str() == expected),
            "expected cause {expected}, got {cause:?}"
        );
    }

    /// Flatten a proper Erlang list term into a `Vec<Term>` of its elements.
    fn list_to_vec(t: &Term) -> Vec<Term> {
        let mut out = Vec::new();
        let mut cur = t.clone();
        loop {
            match cur.view() {
                ReprView::Nil => break,
                ReprView::Cons(h, tail) => {
                    out.push(h.clone());
                    cur = tail.clone();
                }
                _ => break,
            }
        }
        out
    }

    /// RAII guard that installs a fresh `VmRegistries` for the current test
    /// thread and restores the previous context on drop.
    ///
    /// Every test that reads or writes trace registry state must obtain one of
    /// these before registry access. Trace routing performs indirect registry
    /// reads for module and port tracers, so event-shape tests need the guard as
    /// well. Tests that only parse terms without touching trace state are exempt.
    ///
    /// The guard is safe for `#[test]` because Rust's test runner runs each
    /// test fn on its own thread; `CURRENT_VM` is a thread-local, so installing
    /// it here is private to this test's thread.
    ///
    /// OTP analog: OTP test suites spin up a fresh node per test case to
    /// achieve the same isolation.  DREAM's single-process unit tests approximate
    /// this by swapping the per-thread VM registry.
    struct VmGuard {
        vm: std::sync::Arc<crate::vm_registries::VmRegistries>,
        identity_domain: dreamvm_term::VmIdentityDomain,
        previous: Option<std::sync::Arc<crate::vm_registries::VmRegistries>>,
    }

    impl VmGuard {
        fn new() -> Self {
            let previous = crate::vm_registries::current_vm();
            let vm = std::sync::Arc::new(crate::vm_registries::VmRegistries::new());
            crate::vm_registries::set_current_vm(std::sync::Arc::clone(&vm));
            VmGuard {
                vm,
                identity_domain: dreamvm_term::VmIdentityDomain::new(),
                previous,
            }
        }

        fn registries(&self) -> &std::sync::Arc<crate::vm_registries::VmRegistries> {
            &self.vm
        }

        fn pid(&self, id: u32) -> DreamPid {
            self.identity_domain
                .mint_pid(id, 0)
                .expect("test identity domain remains active")
        }

        fn process_table(&self) -> dreamvm_process::ProcessTable {
            let atom_table = std::sync::Arc::new(dreamvm_atom_table::AtomTable::default());
            dreamvm_process::ProcessTable::new_in_domain(atom_table, self.identity_domain.clone())
        }
    }

    impl Drop for VmGuard {
        fn drop(&mut self) {
            if let Some(previous) = self.previous.take() {
                crate::vm_registries::set_current_vm(previous);
            } else {
                crate::vm_registries::clear_current_vm();
            }
        }
    }

    #[test]
    fn parse_empty_flag_list_returns_zero() {
        let parsed = parse_flag_list(&nil()).unwrap();
        assert_eq!(parsed.flags, 0);
        assert!(parsed.tracer.is_none());
        assert!(parsed.port_tracer.is_none());
    }

    #[test]
    fn parse_call_flag() {
        let parsed = parse_flag_list(&list1(atom("call"))).unwrap();
        assert!(parsed.flags & TRACE_CALLS != 0);
    }

    #[test]
    fn parse_send_and_receive_flags() {
        let fl = list2(atom("send"), atom("receive"));
        let parsed = parse_flag_list(&fl).unwrap();
        assert!(parsed.flags & TRACE_SEND != 0);
        assert!(parsed.flags & TRACE_RECEIVE != 0);
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    #[test]
    fn selected_exit_snapshot_preserves_route_priority_and_self_suppression() {
        use crate::vm_registries::ModuleTracer;
        use dreamvm_term::OffHeapTerm;
        use erly_symbols::Atom as SymAtom;

        let guard = VmGuard::new();
        let tracee = guard.pid(10);
        let tracer = guard.pid(11);
        let flags = dreamvm_trace::flags::TRACE_PROCS | dreamvm_trace::flags::TRACE_TS_MONOTONIC;
        assert!(matches!(
            snapshot_selected_exit_trace(guard.registries(), &tracee, flags, Some(tracer.clone())),
            SelectedExitTraceSnapshot::Process(_)
        ));

        guard.registries().module_tracers.write().unwrap().insert(
            tracee.clone(),
            ModuleTracer {
                module: SymAtom::from_utf8(b"selected_trace_test").unwrap(),
                state: OffHeapTerm::detach(&atom("state")),
            },
        );
        assert!(matches!(
            snapshot_selected_exit_trace(guard.registries(), &tracee, flags, Some(tracer)),
            SelectedExitTraceSnapshot::UnsupportedModule
        ));

        guard.registries().module_tracers.write().unwrap().clear();
        assert!(matches!(
            snapshot_selected_exit_trace(guard.registries(), &tracee, flags, Some(tracee.clone())),
            SelectedExitTraceSnapshot::None
        ));
        assert!(matches!(
            snapshot_selected_exit_trace(guard.registries(), &tracee, 0, Some(tracee)),
            SelectedExitTraceSnapshot::None
        ));
    }

    /// A `{tracer, Port}` option parses into `port_tracer` (the IP-tracer port
    /// path), not `tracer`, and does not badarg -- BEAM-compat of the option
    /// surface for `dbg:trace_port(ip, ...)`.
    #[test]
    fn parse_port_tracer_option() {
        use erly_symbols::{Atom as SymAtom, Port as SymPort};
        let node = SymAtom::from_utf8(b"nonode@nohost").unwrap();
        let port = SymPort::new(node, 7, 0);
        let fl = list2(
            atom("call"),
            Term::tuple(vec![
                atom("tracer"),
                Term::port(dreamvm_term::Port::external(port.clone())),
            ]),
        );
        let parsed = parse_flag_list(&fl).unwrap();
        assert!(parsed.flags & TRACE_CALLS != 0);
        assert!(parsed.tracer.is_none(), "a port tracer is not a pid tracer");
        assert_eq!(
            parsed.port_tracer.map(|p| p.id()),
            Some(7),
            "the IP-tracer port is captured as port_tracer"
        );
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

    /// `on_load` is represented by its own subject variant rather than an MFA
    /// string sentinel.
    ///
    /// OTP source: `erts/emulator/beam/erl_bif_trace.c`, `am_on_load` branch in
    /// `erts_bif_trace_pattern_helper`; `erts/preloaded/src/erlang.erl` type
    /// `trace_pattern_mfa()` lists `on_load` as a valid MFA-spec atom.
    ///
    /// DREAM v0.6 stub: `on_load` is accepted without badarg so that
    /// `tprof:profile/4` does not crash (Gap 1 per tprof_probe.rs), but the
    /// deferred per-module pattern is not yet applied at module-load time.
    #[test]
    fn parse_trace_pattern_subject_on_load_is_typed() {
        assert_eq!(
            parse_trace_pattern_subject(&atom("on_load")).unwrap(),
            TracePatternSubject::OnLoad
        );
    }

    /// Legal MFA module atoms that resemble the old implementation sentinels
    /// remain ordinary function subjects.
    #[test]
    fn trace_pattern_subject_mfa_atoms_do_not_collide_with_special_subjects() {
        for module in ["$event$", "$on_load$"] {
            assert_eq!(
                parse_trace_pattern_subject(&mfa_tuple(module, "send", 0)).unwrap(),
                TracePatternSubject::Mfa {
                    module: Some(module.to_string()),
                    function: Some("send".to_string()),
                    arity: Some(0),
                }
            );
        }
    }

    /// MFA wildcards form a suffix, and the arity slot accepts every BEAM
    /// small integer before loaded-function enumeration narrows it.
    #[test]
    fn trace_pattern_subject_requires_a_wildcard_suffix() {
        let tuple = |m: Term, f: Term, a: Term| Term::tuple(vec![m, f, a]);

        for subject in [
            tuple(atom("lists"), atom("seq"), atom("_")),
            tuple(atom("lists"), atom("_"), atom("_")),
            tuple(atom("_"), atom("_"), atom("_")),
            tuple(atom("lists"), atom("seq"), Term::int(-1)),
            tuple(atom("lists"), atom("seq"), Term::int(256)),
            tuple(
                atom("lists"),
                atom("seq"),
                Term::int(576_460_752_303_423_487),
            ),
        ] {
            assert!(
                matches!(
                    parse_trace_pattern_subject(&subject),
                    Ok(TracePatternSubject::Mfa { .. })
                ),
                "legal suffix subject {subject:?}"
            );
        }

        for subject in [
            tuple(atom("_"), atom("seq"), Term::int(2)),
            tuple(atom("lists"), atom("_"), Term::int(2)),
            tuple(atom("_"), atom("_"), Term::int(2)),
            tuple(
                atom("lists"),
                atom("seq"),
                Term::int(576_460_752_303_423_488),
            ),
            tuple(
                atom("lists"),
                atom("seq"),
                Term::int(-576_460_752_303_423_489),
            ),
        ] {
            let error = parse_trace_pattern_subject(&subject)
                .expect_err("non-suffix wildcard must be badarg");
            assert_eq!(exception_reason(&error), "badarg");
        }
    }

    #[test]
    fn sentinel_named_mfa_publishes_only_as_a_call_pattern() {
        let _vm = VmGuard::new();
        apply_trace_pattern_body(&atom("send"), &atom("false"), &nil(), SESSION_DEFAULT)
            .expect("disable the event slot");

        for module in ["$event$", "$on_load$"] {
            let subject = mfa_tuple(module, "send", 0);
            apply_trace_pattern_body(&subject, &atom("true"), &nil(), SESSION_DEFAULT)
                .expect("publish the legal MFA pattern");
        }

        let vm = trace_vm();
        let map = vm.trace.read().unwrap();
        let registry = map.get(SESSION_DEFAULT).expect("default session");
        assert!(
            !registry.send_tracing.on,
            "the send slot must stay disabled"
        );
        for module in ["$event$", "$on_load$"] {
            assert!(matches!(
                registry.patterns.get(&MfaKey {
                    module: module.to_string(),
                    function: "send".to_string(),
                    arity: 0,
                }),
                Some(MatchSpecValue::Enable)
            ));
        }
    }

    /// `on_load` names no function, so it reports no matches -- and yet it is
    /// not a no-op: the request lands on the session for the load seam to
    /// replay, and it arms the counter that keeps that seam free otherwise.
    #[test]
    fn apply_trace_pattern_body_on_load_records_the_request() {
        let vm = VmGuard::new();
        let result = apply_trace_pattern_body(
            &atom("on_load"),
            &atom("true"),
            &list1(atom("call_count")),
            SESSION_DEFAULT,
        )
        .unwrap();
        assert!(matches!(result.view(), ReprView::Int(0)));

        let map = vm.registries().trace.read().unwrap();
        let on_load = &map.get(SESSION_DEFAULT).unwrap().on_load;
        assert!(on_load.is_on);
        assert!(on_load.breakpoint);
        assert!(on_load.call_count);
        assert!(!on_load.local);
        drop(map);
        assert_eq!(
            vm.registries()
                .sessions_with_on_load
                .load(Ordering::Relaxed),
            1,
            "the module-registration seam short-circuits on this counter, so an \
             on-load pattern that does not raise it is never replayed"
        );
    }

    /// The load seam is the only place an installed pattern reaches new code,
    /// and it must leave the session counters describing the state it produced
    /// rather than the transitions it passed through: here the prune drops the
    /// session's only call-count pattern and the replay installs another, which
    /// is a net no-change.
    #[test]
    fn the_load_seam_replays_an_on_load_pattern_over_the_module() {
        let vm = VmGuard::new();
        apply_trace_pattern_body(
            &atom("on_load"),
            &atom("true"),
            &list1(atom("call_count")),
            SESSION_DEFAULT,
        )
        .unwrap();
        forget_module_breakpoints("dream_late_mod");

        let map = vm.registries().trace.read().unwrap();
        let reg = map.get(SESSION_DEFAULT).unwrap();
        assert_eq!(
            reg.call_count_patterns
                .get(&module_scope_key("dream_late_mod")),
            Some(&ProfilePatternState::Active),
            "the replayed pattern is module-scope, exactly what OTP's \
             `set_on_load_trace_pattern` installs with `specified = 1`"
        );
        drop(map);
        assert_eq!(
            vm.registries()
                .sessions_with_call_count
                .load(Ordering::Relaxed),
            1
        );

        // A second generation of the same module: prune then replay, still one.
        forget_module_breakpoints("dream_late_mod");
        assert_eq!(
            vm.registries()
                .sessions_with_call_count
                .load(Ordering::Relaxed),
            1,
            "a prune-then-replay pair is a net no-change, not a decrement \
             followed by an increment"
        );
    }

    /// A cleared on-load pattern stops reaching new code, and the seam is free
    /// again.
    #[test]
    fn clearing_the_on_load_pattern_stops_the_replay() {
        let vm = VmGuard::new();
        let flags = list1(atom("call_count"));
        apply_trace_pattern_body(&atom("on_load"), &atom("true"), &flags, SESSION_DEFAULT).unwrap();
        apply_trace_pattern_body(&atom("on_load"), &atom("false"), &flags, SESSION_DEFAULT)
            .unwrap();
        assert_eq!(
            vm.registries()
                .sessions_with_on_load
                .load(Ordering::Relaxed),
            0
        );

        forget_module_breakpoints("dream_late_mod");
        let map = vm.registries().trace.read().unwrap();
        assert!(
            map.get(SESSION_DEFAULT)
                .unwrap()
                .call_count_patterns
                .is_empty()
        );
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

    /// Every real match-spec path validates before it can replace an MFA,
    /// event, or on-load pattern. OTP propagates the compiler's `freason`, so
    /// the native-stack refusal is `system_limit` while malformed source stays
    /// `badarg`.
    #[test]
    fn trace_match_spec_validation_is_typed_and_precedes_publication() {
        fn reject_call_system_limit(
            _: &Term,
            target: TraceMatchSpecTarget,
        ) -> Result<(), TraceMatchSpecValidationError> {
            assert_eq!(target, TraceMatchSpecTarget::Call);
            Err(TraceMatchSpecValidationError::SystemLimit)
        }
        fn reject_send_system_limit(
            _: &Term,
            target: TraceMatchSpecTarget,
        ) -> Result<(), TraceMatchSpecValidationError> {
            assert_eq!(target, TraceMatchSpecTarget::Send);
            Err(TraceMatchSpecValidationError::SystemLimit)
        }
        fn reject_receive_system_limit(
            _: &Term,
            target: TraceMatchSpecTarget,
        ) -> Result<(), TraceMatchSpecValidationError> {
            assert_eq!(target, TraceMatchSpecTarget::Receive);
            Err(TraceMatchSpecValidationError::SystemLimit)
        }
        fn reject_invalid(
            _: &Term,
            target: TraceMatchSpecTarget,
        ) -> Result<(), TraceMatchSpecValidationError> {
            assert_eq!(target, TraceMatchSpecTarget::Call);
            Err(TraceMatchSpecValidationError::Invalid)
        }
        fn reason(error: &Exception) -> &str {
            match error.value.view() {
                ReprView::Atom(atom) => atom.atom().as_str(),
                other => panic!("trace-pattern exception reason must be an atom, got {other:?}"),
            }
        }

        let _vm = VmGuard::new();
        let mfa = mfa_tuple("lists", "sort", 1);
        apply_trace_pattern_body(&mfa, &atom("true"), &nil(), SESSION_DEFAULT)
            .expect("establish prior MFA pattern");
        let source = list1(Term::tuple(vec![atom("_"), nil(), nil()]));

        let error = apply_trace_pattern_body_with_exports(
            &mfa,
            &source,
            &nil(),
            SESSION_DEFAULT,
            None,
            None,
            Some(reject_call_system_limit),
        )
        .expect_err("the compiler cap must reject before MFA publication");
        assert_eq!(reason(&error), "system_limit");
        let vm = trace_vm();
        let map = vm.trace.read().unwrap();
        let key = MfaKey {
            module: "lists".to_string(),
            function: "sort".to_string(),
            arity: 1,
        };
        assert!(matches!(
            map.get(SESSION_DEFAULT)
                .and_then(|registry| registry.patterns.get(&key)),
            Some(MatchSpecValue::Enable)
        ));
        drop(map);

        let error = apply_trace_pattern_body_with_exports(
            &mfa_tuple("$event$", "send", 0),
            &source,
            &nil(),
            SESSION_DEFAULT,
            None,
            None,
            Some(reject_call_system_limit),
        )
        .expect_err("an MFA tuple resembling an event sentinel must use Call");
        assert_eq!(reason(&error), "system_limit");

        let malformed_subject = Term::tuple(vec![Term::int(1), atom("f"), Term::int(0)]);
        let error = apply_trace_pattern_body_with_exports(
            &malformed_subject,
            &source,
            &nil(),
            SESSION_DEFAULT,
            None,
            None,
            Some(reject_call_system_limit),
        )
        .expect_err("OTP compiles source before rejecting a malformed MFA");
        assert_eq!(reason(&error), "system_limit");

        let error = apply_trace_pattern_body_with_exports(
            &atom("send"),
            &source,
            &nil(),
            SESSION_DEFAULT,
            None,
            None,
            Some(reject_send_system_limit),
        )
        .expect_err("the compiler cap must reject before event publication");
        assert_eq!(reason(&error), "system_limit");
        assert_event_match_spec_atom("send", "true");

        let error = apply_trace_pattern_body_with_exports(
            &atom("receive"),
            &source,
            &nil(),
            SESSION_DEFAULT,
            None,
            None,
            Some(reject_receive_system_limit),
        )
        .expect_err("the compiler cap must reject before receive publication");
        assert_eq!(reason(&error), "system_limit");
        assert_event_match_spec_atom("receive", "true");

        let error = apply_trace_pattern_body_with_exports(
            &atom("on_load"),
            &source,
            &nil(),
            SESSION_DEFAULT,
            None,
            None,
            Some(reject_call_system_limit),
        )
        .expect_err("on-load source must validate before the current no-op arm");
        assert_eq!(reason(&error), "system_limit");

        let error = apply_trace_pattern_body_with_exports(
            &mfa,
            &source,
            &nil(),
            SESSION_DEFAULT,
            None,
            None,
            Some(reject_invalid),
        )
        .expect_err("malformed source must remain badarg");
        assert_eq!(reason(&error), "badarg");
    }

    /// Compilation precedes the profile-only cross-flag check, which in turn
    /// precedes subject parsing. Every rejection leaves both trace surfaces
    /// and all three profiler classes unchanged.
    #[test]
    fn profile_source_rejection_has_otp_precedence_cause_and_atomicity() {
        fn accept(_: &Term, _: TraceMatchSpecTarget) -> Result<(), TraceMatchSpecValidationError> {
            Ok(())
        }
        fn reject_invalid(
            _: &Term,
            _: TraceMatchSpecTarget,
        ) -> Result<(), TraceMatchSpecValidationError> {
            Err(TraceMatchSpecValidationError::Invalid)
        }
        fn reject_system_limit(
            _: &Term,
            _: TraceMatchSpecTarget,
        ) -> Result<(), TraceMatchSpecValidationError> {
            Err(TraceMatchSpecValidationError::SystemLimit)
        }
        fn must_not_compile(
            _: &Term,
            _: TraceMatchSpecTarget,
        ) -> Result<(), TraceMatchSpecValidationError> {
            panic!("invalid flags must win before source compilation")
        }

        fn snapshot(mfa: &Term) -> Vec<Term> {
            [
                "traced",
                "match_spec",
                "call_count",
                "call_time",
                "call_memory",
            ]
            .into_iter()
            .map(|item| trace_info_body(None, mfa, &atom(item), SESSION_DEFAULT).unwrap())
            .collect()
        }

        let vm = VmGuard::new();
        let mfa = mfa_tuple("profile_atomic", "f", 1);
        let key = MfaKey {
            module: "profile_atomic".to_string(),
            function: "f".to_string(),
            arity: 1,
        };
        let source = list1(Term::tuple(vec![list1(atom("$1")), nil(), nil()]));

        apply_trace_pattern_body(&mfa, &atom("true"), &list1(atom("local")), SESSION_DEFAULT)
            .expect("seed the local call pattern");
        for class in ["call_count", "call_time", "call_memory"] {
            apply_trace_pattern_body(&mfa, &atom("true"), &list1(atom(class)), SESSION_DEFAULT)
                .expect("seed the profile breakpoint");
        }
        {
            let trace_vm = trace_vm();
            let mut map = trace_vm.trace.write().unwrap();
            let registry = map.get_or_default_mut(SESSION_DEFAULT);
            registry.call_counts.insert(key.clone(), 7);
            registry.call_times.insert(
                key.clone(),
                std::collections::HashMap::from([(
                    vm.pid(41),
                    dreamvm_trace::registry::CallTimeAcc {
                        count: 5,
                        time_us: 11,
                    },
                )]),
            );
            registry.call_memories.insert(
                key,
                std::collections::HashMap::from([(
                    vm.pid(42),
                    dreamvm_trace::registry::CallMemoryAcc {
                        count: 3,
                        words: 13,
                    },
                )]),
            );
        }
        let before = snapshot(&mfa);
        let malformed_subject = Term::tuple(vec![Term::int(1), atom("f"), Term::int(1)]);

        let error = apply_trace_pattern_body_with_exports(
            &malformed_subject,
            &source,
            &list1(atom("unknown_flag")),
            SESSION_DEFAULT,
            None,
            None,
            Some(must_not_compile),
        )
        .expect_err("invalid flags must reject before compilation");
        assert_eq!(exception_reason(&error), "badarg");
        assert_eq!(snapshot(&mfa), before);

        let error = apply_trace_pattern_body_with_exports(
            &malformed_subject,
            &source,
            &call_count_list(),
            SESSION_DEFAULT,
            None,
            None,
            Some(reject_invalid),
        )
        .expect_err("invalid source must win before cross-flag and subject checks");
        assert_eq!(exception_reason(&error), "badarg");
        assert!(
            error.top_frame_error_info.is_none(),
            "compiler invalid must not be relabelled as call_count"
        );
        assert_eq!(snapshot(&mfa), before);

        let error = apply_trace_pattern_body_with_exports(
            &malformed_subject,
            &source,
            &call_count_list(),
            SESSION_DEFAULT,
            None,
            None,
            Some(reject_system_limit),
        )
        .expect_err("system limit must win before cross-flag and subject checks");
        assert_eq!(exception_reason(&error), "system_limit");
        assert_eq!(snapshot(&mfa), before);

        for class in ["call_count", "call_time", "call_memory"] {
            let error = apply_trace_pattern_body_with_exports(
                &malformed_subject,
                &source,
                &list1(atom(class)),
                SESSION_DEFAULT,
                None,
                None,
                Some(accept),
            )
            .expect_err("compiled source with profile-only flags must reject");
            assert_eq!(exception_reason(&error), "badarg");
            assert_exception_cause(&error, "call_count");
            assert_eq!(snapshot(&mfa), before);
        }
    }

    /// Profile-only short forms publish just the profiler breakpoint. `local`
    /// publishes an ordinary pattern, while `meta` publishes only the distinct
    /// meta record. `false` clears every selected surface.
    #[test]
    fn profile_short_forms_and_combined_trace_surfaces_are_independent() {
        #[derive(Clone, Copy)]
        enum TraceState {
            MatchSpec,
            Enable,
            Disable,
        }

        fn profile_enabled(registry: &TraceRegistry, class: &str, key: &MfaKey) -> bool {
            match class {
                "call_count" => profile_pattern_is_active(&registry.call_count_patterns, key),
                "call_time" => profile_pattern_is_active(&registry.call_time_patterns, key),
                "call_memory" => profile_pattern_is_active(&registry.call_memory_patterns, key),
                other => panic!("unexpected profile class {other}"),
            }
        }

        fn profile_paused(registry: &TraceRegistry, class: &str, key: &MfaKey) -> bool {
            match class {
                "call_count" => matches!(
                    profile_pattern_state(&registry.call_count_patterns, key),
                    Some(ProfilePatternState::Paused)
                ),
                "call_time" => matches!(
                    profile_pattern_state(&registry.call_time_patterns, key),
                    Some(ProfilePatternState::Paused)
                ),
                "call_memory" => matches!(
                    profile_pattern_state(&registry.call_memory_patterns, key),
                    Some(ProfilePatternState::Paused)
                ),
                other => panic!("unexpected profile class {other}"),
            }
        }

        fn assert_trace_surface(
            registry: &TraceRegistry,
            scope: &str,
            key: &MfaKey,
            expected: TraceState,
        ) {
            if scope == "local" {
                let matches = match expected {
                    TraceState::MatchSpec => matches!(
                        registry.local_patterns.get(key),
                        Some(MatchSpecValue::MatchSpec(_))
                    ),
                    TraceState::Enable => {
                        matches!(
                            registry.local_patterns.get(key),
                            Some(MatchSpecValue::Enable)
                        )
                    }
                    TraceState::Disable => {
                        matches!(
                            registry.local_patterns.get(key),
                            Some(MatchSpecValue::Disable)
                        )
                    }
                };
                assert!(matches, "local surface has the expected ordinary pattern");
                assert!(!matches!(
                    registry.patterns.get(key),
                    Some(MatchSpecValue::Enable | MatchSpecValue::MatchSpec(_))
                ));
                assert!(!registry.meta_patterns.contains_key(key));
                return;
            }

            assert_eq!(scope, "meta");
            assert!(!matches!(
                registry.patterns.get(key),
                Some(MatchSpecValue::Enable | MatchSpecValue::MatchSpec(_))
            ));
            assert!(!matches!(
                registry.local_patterns.get(key),
                Some(MatchSpecValue::Enable | MatchSpecValue::MatchSpec(_))
            ));
            let matches = match expected {
                TraceState::MatchSpec => matches!(
                    registry.meta_patterns.get(key),
                    Some(MetaPattern {
                        match_spec: MatchSpecValue::MatchSpec(_),
                        tracer: MetaTracer::Default,
                    })
                ),
                TraceState::Enable => matches!(
                    registry.meta_patterns.get(key),
                    Some(MetaPattern {
                        match_spec: MatchSpecValue::Enable,
                        tracer: MetaTracer::Default,
                    })
                ),
                TraceState::Disable => !registry.meta_patterns.contains_key(key),
            };
            assert!(matches, "meta surface has the expected distinct pattern");
        }

        let vm = VmGuard::new();
        let source = list1(Term::tuple(vec![list1(atom("$1")), nil(), nil()]));

        for (index, class) in ["call_count", "call_time", "call_memory"]
            .into_iter()
            .enumerate()
        {
            let pure_mfa = mfa_tuple(&format!("profile_pure_{index}"), "f", 1);
            let pure_key = MfaKey {
                module: format!("profile_pure_{index}"),
                function: "f".to_string(),
                arity: 1,
            };
            let class_flags = list1(atom(class));
            apply_trace_pattern_body(&pure_mfa, &atom("true"), &class_flags, SESSION_DEFAULT)
                .expect("true is legal for a profile-only breakpoint");
            apply_trace_pattern_body(&pure_mfa, &nil(), &class_flags, SESSION_DEFAULT)
                .expect("nil is legal for a profile-only breakpoint");
            {
                let trace_vm = trace_vm();
                let map = trace_vm.trace.read().unwrap();
                let registry = map.get(SESSION_DEFAULT).expect("default session");
                assert!(profile_enabled(registry, class, &pure_key));
                assert!(
                    !matches!(
                        registry.patterns.get(&pure_key),
                        Some(MatchSpecValue::Enable | MatchSpecValue::MatchSpec(_))
                    ),
                    "profile-only short forms must not publish a call pattern"
                );
            }
            let error = apply_trace_pattern_body(&pure_mfa, &source, &class_flags, SESSION_DEFAULT)
                .expect_err("real source is illegal with profile-only flags");
            assert_exception_cause(&error, "call_count");

            for scope in ["local", "meta"] {
                let module = format!("profile_{scope}_{index}");
                let mfa = mfa_tuple(&module, "f", 1);
                let key = MfaKey {
                    module,
                    function: "f".to_string(),
                    arity: 1,
                };
                let flags = list2(atom(scope), atom(class));
                apply_trace_pattern_body(&mfa, &source, &flags, SESSION_DEFAULT)
                    .expect("combined trace and profile flags accept real source");
                {
                    let trace_vm = trace_vm();
                    let map = trace_vm.trace.read().unwrap();
                    let registry = map.get(SESSION_DEFAULT).expect("default session");
                    assert_trace_surface(registry, scope, &key, TraceState::MatchSpec);
                    assert!(profile_enabled(registry, class, &key));
                    assert_eq!(
                        matches!(
                            registry.local_patterns.get(&key),
                            Some(MatchSpecValue::Enable | MatchSpecValue::MatchSpec(_))
                        ),
                        scope == "local",
                        "only local scope activates the local surface"
                    );
                }

                apply_trace_pattern_body(&mfa, &atom("pause"), &flags, SESSION_DEFAULT)
                    .expect("combined pause keeps the trace surface and pauses the profile");
                {
                    let trace_vm = trace_vm();
                    let map = trace_vm.trace.read().unwrap();
                    let registry = map.get(SESSION_DEFAULT).expect("default session");
                    assert_trace_surface(registry, scope, &key, TraceState::Enable);
                    assert_eq!(
                        matches!(
                            registry.local_patterns.get(&key),
                            Some(MatchSpecValue::Enable | MatchSpecValue::MatchSpec(_))
                        ),
                        scope == "local"
                    );
                    assert!(!profile_enabled(registry, class, &key));
                    assert!(profile_paused(registry, class, &key));
                }

                apply_trace_pattern_body(&mfa, &atom("restart"), &flags, SESSION_DEFAULT)
                    .expect("combined restart keeps the trace surface and restarts the profile");
                {
                    let trace_vm = trace_vm();
                    let map = trace_vm.trace.read().unwrap();
                    let registry = map.get(SESSION_DEFAULT).expect("default session");
                    assert_trace_surface(registry, scope, &key, TraceState::Enable);
                    assert_eq!(
                        matches!(
                            registry.local_patterns.get(&key),
                            Some(MatchSpecValue::Enable | MatchSpecValue::MatchSpec(_))
                        ),
                        scope == "local"
                    );
                    assert!(profile_enabled(registry, class, &key));
                    assert!(!profile_paused(registry, class, &key));
                }

                apply_trace_pattern_body(&mfa, &atom("false"), &flags, SESSION_DEFAULT)
                    .expect("combined false clears both selected surfaces");
                let trace_vm = trace_vm();
                let map = trace_vm.trace.read().unwrap();
                let registry = map.get(SESSION_DEFAULT).expect("default session");
                assert_trace_surface(registry, scope, &key, TraceState::Disable);
                assert!(!matches!(
                    registry.local_patterns.get(&key),
                    Some(MatchSpecValue::Enable | MatchSpecValue::MatchSpec(_))
                ));
                assert!(!profile_enabled(registry, class, &key));
            }
        }

        let explicit_mfa = mfa_tuple("profile_meta_explicit", "f", 1);
        let explicit_key = MfaKey {
            module: "profile_meta_explicit".to_string(),
            function: "f".to_string(),
            arity: 1,
        };
        let explicit_tracer = vm.pid(91);
        let flags = list2(
            Term::tuple(vec![atom("meta"), Term::pid(explicit_tracer.clone())]),
            atom("call_count"),
        );
        apply_trace_pattern_body(&explicit_mfa, &source, &flags, SESSION_DEFAULT)
            .expect("an explicit meta process tracer is retained independently");
        let trace_vm = trace_vm();
        let map = trace_vm.trace.read().unwrap();
        let registry = map.get(SESSION_DEFAULT).expect("default session");
        assert!(!matches!(
            registry.patterns.get(&explicit_key),
            Some(MatchSpecValue::Enable | MatchSpecValue::MatchSpec(_))
        ));
        let meta = registry
            .meta_patterns
            .get(&explicit_key)
            .expect("meta pattern must have its own record");
        let MetaTracer::Process(actual_tracer) = &meta.tracer else {
            panic!("explicit process tracer must retain its typed identity");
        };
        assert_eq!(actual_tracer.id(), explicit_tracer.id());
        assert_eq!(actual_tracer.serial(), explicit_tracer.serial());
    }

    /// Enabling a global pattern clears the matching meta breakpoint, while
    /// disabling only the global surface preserves independently retained meta
    /// state. Neither transition exposes meta state as an ordinary pattern.
    #[test]
    fn global_pattern_transitions_keep_meta_state_distinct() {
        let _vm = VmGuard::new();
        let mfa = mfa_tuple("global_meta_distinct", "f", 1);
        let key = MfaKey {
            module: "global_meta_distinct".to_string(),
            function: "f".to_string(),
            arity: 1,
        };
        let meta_flags = list1(atom("meta"));

        apply_trace_pattern_body(&mfa, &atom("true"), &meta_flags, SESSION_DEFAULT)
            .expect("seed the distinct meta pattern");
        apply_trace_pattern_body(&mfa, &atom("true"), &nil(), SESSION_DEFAULT)
            .expect("global enable clears every breakpoint class");
        {
            let trace_vm = trace_vm();
            let map = trace_vm.trace.read().unwrap();
            let registry = map.get(SESSION_DEFAULT).expect("default session");
            assert!(!registry.meta_patterns.contains_key(&key));
            assert!(matches!(
                registry.patterns.get(&key),
                Some(MatchSpecValue::Enable)
            ));
        }

        apply_trace_pattern_body(&mfa, &atom("true"), &meta_flags, SESSION_DEFAULT)
            .expect("reseed the meta pattern");
        apply_trace_pattern_body(&mfa, &atom("false"), &nil(), SESSION_DEFAULT)
            .expect("global false clears only the ordinary surface");
        let trace_vm = trace_vm();
        let map = trace_vm.trace.read().unwrap();
        let registry = map.get(SESSION_DEFAULT).expect("default session");
        assert!(registry.meta_patterns.contains_key(&key));
        assert!(matches!(
            registry.patterns.get(&key),
            Some(MatchSpecValue::Disable)
        ));
        assert!(!matches!(
            registry.local_patterns.get(&key),
            Some(MatchSpecValue::Enable | MatchSpecValue::MatchSpec(_))
        ));
    }

    /// Global, local, meta, and profile breakpoints retain OTP's independent
    /// surface transitions. In particular, global `false` preserves local,
    /// breakpoint `false` preserves global, and every non-false breakpoint
    /// operation clears global before mutating its own class.
    #[test]
    fn ordinary_global_and_breakpoint_surfaces_transition_independently() {
        let _vm = VmGuard::new();
        let mfa = mfa_tuple("ordinary_surface_split", "f", 1);
        let key = MfaKey {
            module: "ordinary_surface_split".to_string(),
            function: "f".to_string(),
            arity: 1,
        };
        let scope = || resolve_mfa_pattern(&key, SESSION_DEFAULT).map(|(_, local)| local);

        apply_trace_pattern_body(&mfa, &atom("true"), &list1(atom("local")), SESSION_DEFAULT)
            .expect("seed local surface");
        apply_trace_pattern_body(&mfa, &atom("false"), &nil(), SESSION_DEFAULT)
            .expect("global false preserves local");
        assert_eq!(scope(), Some(true));
        apply_trace_pattern_body(&mfa, &atom("false"), &list1(atom("local")), SESSION_DEFAULT)
            .expect("clear local surface");

        apply_trace_pattern_body(&mfa, &atom("true"), &nil(), SESSION_DEFAULT)
            .expect("seed global for local checks");
        apply_trace_pattern_body(&mfa, &atom("false"), &list1(atom("local")), SESSION_DEFAULT)
            .expect("local false preserves global");
        assert_eq!(scope(), Some(false));
        apply_trace_pattern_body(&mfa, &atom("true"), &list1(atom("local")), SESSION_DEFAULT)
            .expect("local enable clears global");
        assert_eq!(scope(), Some(true));
        apply_trace_pattern_body(&mfa, &atom("false"), &list1(atom("local")), SESSION_DEFAULT)
            .expect("clear local after activation");

        apply_trace_pattern_body(&mfa, &atom("true"), &nil(), SESSION_DEFAULT)
            .expect("seed global for meta checks");
        apply_trace_pattern_body(&mfa, &atom("false"), &list1(atom("meta")), SESSION_DEFAULT)
            .expect("meta false preserves global");
        assert_eq!(scope(), Some(false));
        apply_trace_pattern_body(&mfa, &atom("true"), &list1(atom("meta")), SESSION_DEFAULT)
            .expect("meta enable clears global");
        assert_eq!(scope(), None);
        {
            let vm = trace_vm();
            let map = vm.trace.read().unwrap();
            assert!(
                map.get(SESSION_DEFAULT)
                    .expect("default session")
                    .meta_patterns
                    .contains_key(&key)
            );
        }
        apply_trace_pattern_body(&mfa, &atom("false"), &list1(atom("meta")), SESSION_DEFAULT)
            .expect("clear meta after activation");

        for class in ["call_count", "call_time", "call_memory"] {
            for operation in ["true", "pause", "restart"] {
                apply_trace_pattern_body(&mfa, &atom("true"), &nil(), SESSION_DEFAULT)
                    .expect("seed global for profile operation");
                apply_trace_pattern_body(
                    &mfa,
                    &atom(operation),
                    &list1(atom(class)),
                    SESSION_DEFAULT,
                )
                .expect("non-false profile operation clears global");
                assert_eq!(scope(), None, "{class} {operation} must clear global");
                apply_trace_pattern_body(
                    &mfa,
                    &atom("false"),
                    &list1(atom(class)),
                    SESSION_DEFAULT,
                )
                .expect("clear selected profile class");
            }

            apply_trace_pattern_body(&mfa, &atom("true"), &nil(), SESSION_DEFAULT)
                .expect("seed global for profile false");
            apply_trace_pattern_body(&mfa, &atom("false"), &list1(atom(class)), SESSION_DEFAULT)
                .expect("profile false preserves global");
            assert_eq!(scope(), Some(false), "{class} false must preserve global");
        }
    }

    /// Narrow profile operations and global activation override a broader
    /// profile wildcard only for the selected function. Local and meta
    /// activation coexist with the profile breakpoint until a global pattern
    /// clears every breakpoint class for that MFA.
    #[test]
    fn profile_wildcard_exclusions_are_mfa_specific() {
        fn state(registry: &TraceRegistry, class: &str, key: &MfaKey) -> ProfilePatternState {
            let patterns = match class {
                "call_count" => &registry.call_count_patterns,
                "call_time" => &registry.call_time_patterns,
                "call_memory" => &registry.call_memory_patterns,
                other => panic!("unexpected profile class {other}"),
            };
            profile_pattern_state(patterns, key).expect("profile state")
        }

        let _vm = VmGuard::new();
        let wildcard = Term::tuple(vec![atom("_"), atom("_"), atom("_")]);
        let exact = mfa_tuple("profile_exclusion", "exact", 1);
        let exact_key = MfaKey {
            module: "profile_exclusion".to_string(),
            function: "exact".to_string(),
            arity: 1,
        };
        let sibling_key = MfaKey {
            module: "profile_exclusion".to_string(),
            function: "sibling".to_string(),
            arity: 1,
        };

        for class in ["call_count", "call_time", "call_memory"] {
            let class_flags = list1(atom(class));

            apply_trace_pattern_body(&wildcard, &atom("true"), &class_flags, SESSION_DEFAULT)
                .expect("seed broad profile wildcard");
            apply_trace_pattern_body(&exact, &atom("true"), &nil(), SESSION_DEFAULT)
                .expect("global activation clears only the exact profile breakpoint");
            {
                let vm = trace_vm();
                let map = vm.trace.read().unwrap();
                let registry = map.get(SESSION_DEFAULT).expect("default session");
                assert_eq!(
                    state(registry, class, &exact_key),
                    ProfilePatternState::Disabled
                );
                assert_eq!(
                    state(registry, class, &sibling_key),
                    ProfilePatternState::Active
                );
            }
            if class == "call_count" {
                maybe_increment_call_count("profile_exclusion", "exact", 1);
                maybe_increment_call_count("profile_exclusion", "sibling", 1);
                let vm = trace_vm();
                let map = vm.trace.read().unwrap();
                let registry = map.get(SESSION_DEFAULT).expect("default session");
                assert!(!registry.call_counts.contains_key(&exact_key));
                assert_eq!(registry.call_counts.get(&sibling_key), Some(&1));
            }

            apply_trace_pattern_body(&wildcard, &atom("true"), &class_flags, SESSION_DEFAULT)
                .expect("reset broad profile wildcard");
            apply_trace_pattern_body(&exact, &atom("false"), &class_flags, SESSION_DEFAULT)
                .expect("narrow profile false creates an exclusion");
            {
                let vm = trace_vm();
                let map = vm.trace.read().unwrap();
                let registry = map.get(SESSION_DEFAULT).expect("default session");
                assert_eq!(
                    state(registry, class, &exact_key),
                    ProfilePatternState::Disabled
                );
                assert_eq!(
                    state(registry, class, &sibling_key),
                    ProfilePatternState::Active
                );
            }

            apply_trace_pattern_body(&wildcard, &atom("true"), &class_flags, SESSION_DEFAULT)
                .expect("reset before narrow pause");
            apply_trace_pattern_body(&exact, &atom("pause"), &class_flags, SESSION_DEFAULT)
                .expect("pause overrides broad active state narrowly");
            {
                let vm = trace_vm();
                let map = vm.trace.read().unwrap();
                let registry = map.get(SESSION_DEFAULT).expect("default session");
                assert_eq!(
                    state(registry, class, &exact_key),
                    ProfilePatternState::Paused
                );
                assert_eq!(
                    state(registry, class, &sibling_key),
                    ProfilePatternState::Active
                );
            }
            apply_trace_pattern_body(&exact, &atom("restart"), &class_flags, SESSION_DEFAULT)
                .expect("restart reactivates only the selected paused MFA");
            {
                let vm = trace_vm();
                let map = vm.trace.read().unwrap();
                let registry = map.get(SESSION_DEFAULT).expect("default session");
                assert_eq!(
                    state(registry, class, &exact_key),
                    ProfilePatternState::Active
                );
                assert_eq!(
                    state(registry, class, &sibling_key),
                    ProfilePatternState::Active
                );
            }

            apply_trace_pattern_body(
                &exact,
                &atom("true"),
                &list1(atom("local")),
                SESSION_DEFAULT,
            )
            .expect("local pattern coexists with profile state");
            {
                let vm = trace_vm();
                let map = vm.trace.read().unwrap();
                let registry = map.get(SESSION_DEFAULT).expect("default session");
                assert_eq!(
                    state(registry, class, &exact_key),
                    ProfilePatternState::Active
                );
            }
            apply_trace_pattern_body(
                &exact,
                &atom("false"),
                &list1(atom("local")),
                SESSION_DEFAULT,
            )
            .expect("clear local surface");

            apply_trace_pattern_body(&exact, &atom("true"), &list1(atom("meta")), SESSION_DEFAULT)
                .expect("meta pattern coexists with profile state");
            {
                let vm = trace_vm();
                let map = vm.trace.read().unwrap();
                let registry = map.get(SESSION_DEFAULT).expect("default session");
                assert_eq!(
                    state(registry, class, &exact_key),
                    ProfilePatternState::Active
                );
                assert!(registry.meta_patterns.contains_key(&exact_key));
            }
            apply_trace_pattern_body(&exact, &atom("true"), &nil(), SESSION_DEFAULT)
                .expect("global activation clears exact meta and profile state");
            {
                let vm = trace_vm();
                let map = vm.trace.read().unwrap();
                let registry = map.get(SESSION_DEFAULT).expect("default session");
                assert_eq!(
                    state(registry, class, &exact_key),
                    ProfilePatternState::Disabled
                );
                assert_eq!(
                    state(registry, class, &sibling_key),
                    ProfilePatternState::Active
                );
                assert!(!registry.meta_patterns.contains_key(&exact_key));
            }

            apply_trace_pattern_body(&wildcard, &atom("false"), &class_flags, SESSION_DEFAULT)
                .expect("clear class before the next matrix row");
            apply_trace_pattern_body(&exact, &atom("false"), &nil(), SESSION_DEFAULT)
                .expect("clear exact global surface");
        }
    }

    /// Global `pause` and `restart` install an unconditional global pattern
    /// and clear all breakpoint classes. Global `false` only clears the global
    /// pattern and must preserve independently selected profiler breakpoints.
    #[test]
    fn global_pause_restart_and_false_keep_breakpoint_surfaces_separate() {
        fn profile_enabled(registry: &TraceRegistry, class: &str, key: &MfaKey) -> bool {
            match class {
                "call_count" => profile_pattern_is_active(&registry.call_count_patterns, key),
                "call_time" => profile_pattern_is_active(&registry.call_time_patterns, key),
                "call_memory" => profile_pattern_is_active(&registry.call_memory_patterns, key),
                other => panic!("unexpected profile class {other}"),
            }
        }

        let _vm = VmGuard::new();
        for (index, class) in ["call_count", "call_time", "call_memory"]
            .into_iter()
            .enumerate()
        {
            let module = format!("global_profile_{index}");
            let mfa = mfa_tuple(&module, "f", 1);
            let key = MfaKey {
                module,
                function: "f".to_string(),
                arity: 1,
            };
            let class_flags = list1(atom(class));

            apply_trace_pattern_body(&mfa, &atom("true"), &class_flags, SESSION_DEFAULT)
                .expect("seed the profile breakpoint");
            apply_trace_pattern_body(&mfa, &atom("false"), &nil(), SESSION_DEFAULT)
                .expect("global false clears only the global surface");
            {
                let trace_vm = trace_vm();
                let map = trace_vm.trace.read().unwrap();
                let registry = map.get(SESSION_DEFAULT).expect("default session");
                assert!(matches!(
                    registry.patterns.get(&key),
                    Some(MatchSpecValue::Disable)
                ));
                assert!(profile_enabled(registry, class, &key));
            }

            for operation in ["pause", "restart"] {
                apply_trace_pattern_body(&mfa, &atom("true"), &class_flags, SESSION_DEFAULT)
                    .expect("reseed the profile breakpoint");
                apply_trace_pattern_body(&mfa, &atom(operation), &nil(), SESSION_DEFAULT)
                    .expect("global operation installs the trace surface");
                let trace_vm = trace_vm();
                let map = trace_vm.trace.read().unwrap();
                let registry = map.get(SESSION_DEFAULT).expect("default session");
                assert!(matches!(
                    registry.patterns.get(&key),
                    Some(MatchSpecValue::Enable)
                ));
                assert!(!profile_enabled(registry, class, &key));
            }
        }
    }

    /// Call-trace patterns are a strict whitelist. With the TRACE_CALLS flag
    /// set but NO pattern installed for the called MFA, `call_trace_active`
    /// returns false -- the `call` flag alone traces nothing. Without the
    /// TRACE_CALLS flag it always returns false.
    ///
    /// OTP: a `{trace,_,call,_}` message is emitted only for functions carrying
    /// a trace breakpoint (installed by `erlang:trace_pattern/3`). The `call`
    /// process flag enables call tracing but is not, by itself, sufficient.
    /// This is what `dbg:p(Pid, call)` then `dbg:tpl(M,F,A)` relies on: only
    /// `M:F/A` is traced, not every function the process happens to call.
    ///
    /// OTP source: `erts/emulator/beam/beam_bp.c` (`erts_generic_breakpoint`),
    /// `erts/emulator/beam/erl_trace.c` (`erts_call_trace`).
    #[test]
    fn call_trace_active_requires_a_pattern() {
        // Fresh VM: no patterns in any session, so sessions_with_patterns == 0.
        let _vm = VmGuard::new();
        // Without the TRACE_CALLS flag, nothing is traced.
        assert!(!call_trace_active(0, "lists", "reverse_test_unique", 1));
        // With TRACE_CALLS but no pattern covering the MFA, the call flag alone
        // traces nothing (whitelist semantics -- OTP).
        assert!(!call_trace_active(
            TRACE_CALLS,
            "lists",
            "reverse_test_unique",
            1
        ));
    }

    /// With an explicit pattern installed for an MFA, `call_trace_active`
    /// returns true for that MFA when the process carries TRACE_CALLS, and
    /// false for an MFA the pattern does not cover (whitelist).
    #[test]
    fn call_trace_active_fires_only_for_patterned_mfa() {
        let _vm = VmGuard::new();
        {
            let vm = trace_vm();
            let mut map = vm.trace.write().unwrap();
            let reg = map.get_or_default_mut(SESSION_DEFAULT);
            reg.patterns.insert(
                MfaKey {
                    module: "mymod".to_string(),
                    function: "traced".to_string(),
                    arity: 1,
                },
                MatchSpecValue::Enable,
            );
            session_pattern_count_delta(1);
        }
        // The patterned MFA is traced.
        assert!(call_trace_active(TRACE_CALLS, "mymod", "traced", 1));
        // A sibling MFA with no pattern is NOT traced (strict whitelist).
        assert!(!call_trace_active(TRACE_CALLS, "mymod", "untraced", 1));
        // Clean up the global counter so other tests stay isolated.
        session_pattern_count_delta(-1);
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
    // They use a real ProcessTable with two processes so routed delivery can
    // land the message in the tracer's mailbox.

    use dreamvm_process::SpawnOpts;

    fn make_table_with_two_pids(
        vm: &VmGuard,
    ) -> (dreamvm_process::ProcessTable, DreamPid, DreamPid) {
        let mut table = vm.process_table();
        let tracee = table.spawn(SpawnOpts::default());
        let tracer = table.spawn(SpawnOpts::default());
        (table, tracee, tracer)
    }

    /// Helper: pop the first message from the tracer's mailbox.
    ///
    /// Uses `consume_current_message_token` to remove the message and its token
    /// slot in lockstep (documented invariant in `process.rs`: the two queues
    /// stay the same length AND positionally aligned at all times).
    fn pop_tracer_msg(
        table: &mut dreamvm_process::ProcessTable,
        tracer: &DreamPid,
    ) -> Option<Term> {
        tracer.local_parts(table.identity_domain())?;
        let msg = table.get(tracer)?.inbox.peek_current().cloned()?;
        table.get_mut(tracer)?.consume_current_message_token();
        Some(msg)
    }

    #[test]
    fn emit_return_to_delivers_correct_shape() {
        let _vm = VmGuard::new();
        let (mut table, tracee, tracer) = make_table_with_two_pids(&_vm);
        emit_return_to_event(
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
            &tracee,
            &tracer,
            "mymod",
            "myfun",
            2,
        );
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
        let _vm = VmGuard::new();
        let (mut table, tracee, tracer) = make_table_with_two_pids(&_vm);
        let to_pid = Term::pid(tracer.clone());
        emit_send_event(
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
            &tracee,
            &tracer,
            Term::int(42),
            to_pid,
        );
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
        let _vm = VmGuard::new();
        let (mut table, tracee, tracer) = make_table_with_two_pids(&_vm);
        emit_recv_event(
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
            &tracee,
            &tracer,
            Term::int(99),
        );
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
        let _vm = VmGuard::new();
        let (mut table, parent, tracer) = make_table_with_two_pids(&_vm);
        let child = table.spawn(SpawnOpts::default());
        emit_spawn_event(
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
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
        let _vm = VmGuard::new();
        let (mut table, tracee, tracer) = make_table_with_two_pids(&_vm);
        emit_exit_event(
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
            &tracee,
            &tracer,
            atom("normal"),
        );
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
        let _vm = VmGuard::new();
        let (mut table, tracee, tracer) = make_table_with_two_pids(&_vm);
        emit_gc_event(
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
            &tracee,
            &tracer,
            "gc_minor_start",
            128,
            &GcInfoSnapshot::default(),
        );
        let msg = pop_tracer_msg(&mut table, &tracer).expect("must have message");
        if let ReprView::Tuple(elems) = msg.view() {
            assert_eq!(elems.len(), 4, "gc tuple must have 4 elements");
            assert!(matches!(
                elems[2].view(),
                ReprView::Atom(a) if a.atom().as_str() == "gc_minor_start"
            ));
            // elems[3] is the info proplist -- must be a list
            assert!(matches!(elems[3].view(), ReprView::Cons(_, _)));
        } else {
            panic!("expected tuple");
        }
    }

    #[test]
    fn builtin_process_tracer_discards_event_delivery_to_self() {
        let vm = VmGuard::new();
        let mut table = vm.process_table();
        let tracee = table.spawn(SpawnOpts::default());

        emit_gc_event(
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
            &tracee,
            &tracee,
            "gc_minor_start",
            128,
            &GcInfoSnapshot::default(),
        );

        assert!(
            pop_tracer_msg(&mut table, &tracee).is_none(),
            "OTP's built-in erl_tracer discards events when tracer equals tracee"
        );
    }

    /// The GC info proplist must contain all 12 OTP-verified keys in the
    /// correct order, matching the OTP 29.0.5 `trace_gc` output exactly.
    ///
    /// OTP: `erts_process_gc_info` prepended with `{wordsize, size}` produces:
    ///   `[{wordsize,N}, {old_heap_block_size,_}, {heap_block_size,_},
    ///     {mbuf_size,_}, {recent_size,_}, {stack_size,_}, {old_heap_size,_},
    ///     {heap_size,N}, {bin_vheap_size,_}, {bin_vheap_block_size,_},
    ///     {bin_old_vheap_size,_}, {bin_old_vheap_block_size,_}]`
    ///
    /// Verified against OTP 29.0.5 (gc_info_check.erl).
    ///
    /// The values are checked too: every key except `wordsize` must come from
    /// the [`GcInfoSnapshot`] the scheduler threads in, so the trace event and
    /// `process_info(Pid, garbage_collection_info)` report one set of facts.
    /// The snapshot below uses a distinct value per field so a mis-wired key
    /// shows up as a wrong number rather than a coincidental match.
    #[test]
    fn emit_gc_event_info_proplist_has_otp_keys() {
        let _vm = VmGuard::new();
        let (mut table, tracee, tracer) = make_table_with_two_pids(&_vm);
        let snapshot = GcInfoSnapshot {
            old_heap_block_size: 11,
            heap_block_size: 22,
            recent_size: 33,
            old_heap_size: 44,
            heap_size: 55,
            bin_vheap_size: 66,
            bin_vheap_block_size: 77,
            bin_old_vheap_size: 88,
            bin_old_vheap_block_size: 99,
        };
        emit_gc_event(
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
            &tracee,
            &tracer,
            "gc_minor_start",
            42,
            &snapshot,
        );
        let msg = pop_tracer_msg(&mut table, &tracer).expect("must have message");
        let info = match msg.view() {
            ReprView::Tuple(elems) => {
                assert_eq!(elems.len(), 4);
                elems[3].clone()
            }
            _ => panic!("expected 4-tuple"),
        };
        // Collect the key-value pairs from the proplist.
        let mut pairs = Vec::new();
        let mut cur = info.clone();
        loop {
            match cur.view() {
                ReprView::Nil => break,
                ReprView::Cons(h, t) => {
                    match h.view() {
                        ReprView::Tuple(kv) if kv.len() == 2 => {
                            let k = match kv[0].view() {
                                ReprView::Atom(a) => a.atom().as_str().to_string(),
                                _ => panic!("key must be atom"),
                            };
                            let v = match kv[1].view() {
                                ReprView::Int(i) => i,
                                _ => panic!("gc info value must be a small integer"),
                            };
                            pairs.push((k, v));
                        }
                        _ => panic!("proplist element must be {{K,V}}"),
                    }
                    cur = t.clone();
                }
                _ => panic!("proplist must be a proper list"),
            }
        }
        // `wordsize` is the caller's `need` / `reclaimed_now`; `mbuf_size` and
        // `stack_size` are the two documented 0-bounds at this emit point (no
        // MBUF chain, and the Y-stack watermark is not reachable here). Every
        // other key must be the snapshot's value.
        let expected = [
            ("wordsize", 42),
            ("old_heap_block_size", 11),
            ("heap_block_size", 22),
            ("mbuf_size", 0),
            ("recent_size", 33),
            ("stack_size", 0),
            ("old_heap_size", 44),
            ("heap_size", 55),
            ("bin_vheap_size", 66),
            ("bin_vheap_block_size", 77),
            ("bin_old_vheap_size", 88),
            ("bin_old_vheap_block_size", 99),
        ];
        assert_eq!(
            pairs.len(),
            expected.len(),
            "GC proplist must have {} keys (OTP 29.0.5 shape), got {:?}",
            expected.len(),
            pairs
        );
        for ((got_k, got_v), (exp_k, exp_v)) in pairs.iter().zip(expected.iter()) {
            assert_eq!(got_k, exp_k, "key mismatch: expected {exp_k}, got {got_k}");
            assert_eq!(got_v, exp_v, "value mismatch for {exp_k}");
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

    /// `call_profile_enter` keeps call_count independent of per-process
    /// `TRACE_CALLS` while collapsing the no-active fast path for dispatch.
    #[test]
    fn call_profile_enter_counts_without_trace_flags() {
        let _vm = VmGuard::new();
        let mfa = mfa_tuple("cc_mod_profile_enter", "fun_profile_enter", 2);
        apply_trace_pattern_body(&mfa, &atom("true"), &call_count_list(), SESSION_DEFAULT).unwrap();

        let (_table, tracee, _tracer) = make_table_with_two_pids(&_vm);
        for _ in 0..2 {
            call_profile_enter(
                &tracee,
                0,
                0,
                "cc_mod_profile_enter",
                "fun_profile_enter",
                2,
            );
        }

        let info_target = Term::tuple(vec![
            atom("cc_mod_profile_enter"),
            atom("fun_profile_enter"),
            Term::int(2),
        ]);
        let result =
            trace_info_body(None, &info_target, &atom("call_count"), SESSION_DEFAULT).unwrap();
        let val = tuple_value(&result);
        assert!(
            matches!(val.view(), ReprView::Int(2)),
            "call_count must be 2 after two call_profile_enter calls, got {val:?}"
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

        let (mut table, tracee, tracer) = make_table_with_two_pids(&_vm);
        // Call emit_call_event without calling maybe_increment_call_count first.
        let args = list1(Term::int(99));
        emit_call_event(
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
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

    /// A wildcard call_count pattern (`{'_','_','_'}` -- what `cprof:start/0`
    /// installs) must make a concrete MFA's count observable per-MFA through
    /// `trace_info({M,F,A}, call_count)`.
    ///
    /// Regression: previously the wildcard accumulated into a single `$all$`
    /// bucket and `trace_info` on the concrete MFA returned `false`, so
    /// `cprof:analyse/1` saw zero counts for every function.
    ///
    /// OTP: the wildcard breakpoint installs a per-code-info `call_count` word on
    /// every matching function; `trace_info` reads that specific counter back
    /// (`erl_bif_trace.c::function_is_traced`, `am_call_count`).
    #[test]
    fn call_count_wildcard_is_observable_per_mfa() {
        let _vm = VmGuard::new();
        // trace_pattern({'_','_','_'}, true, [call_count]) -- the cprof wildcard.
        let wildcard = Term::tuple(vec![atom("_"), atom("_"), atom("_")]);
        apply_trace_pattern_body(
            &wildcard,
            &atom("true"),
            &call_count_list(),
            SESSION_DEFAULT,
        )
        .unwrap();

        // Two distinct concrete MFAs called a different number of times.
        for _ in 0..7 {
            maybe_increment_call_count("cc_wild_mod", "go", 1);
        }
        for _ in 0..3 {
            maybe_increment_call_count("cc_wild_mod", "helper", 1);
        }

        let go_info = trace_info_body(
            None,
            &mfa_tuple("cc_wild_mod", "go", 1),
            &atom("call_count"),
            SESSION_DEFAULT,
        )
        .unwrap();
        assert!(
            matches!(tuple_value(&go_info).view(), ReprView::Int(7)),
            "wildcard pattern must make go/1 readable as 7; got {:?}",
            tuple_value(&go_info)
        );

        let helper_info = trace_info_body(
            None,
            &mfa_tuple("cc_wild_mod", "helper", 1),
            &atom("call_count"),
            SESSION_DEFAULT,
        )
        .unwrap();
        assert!(
            matches!(tuple_value(&helper_info).view(), ReprView::Int(3)),
            "wildcard pattern must make helper/1 readable as 3; got {:?}",
            tuple_value(&helper_info)
        );
    }

    /// `trace_pattern(MFA, pause, [call_count])` (what `cprof:pause/0` installs)
    /// stops counting but PRESERVES the accumulator as readable. `false` clears
    /// it. This is the distinction `cprof:analyse/1` depends on: it pauses, then
    /// reads the per-MFA counts.
    ///
    /// OTP: `pause` clears `ERTS_BPF_COUNT_ACTIVE` only; `false`
    /// (`erts_clear_count_break`) clears `ERTS_BPF_COUNT` too
    /// (`erts/emulator/beam/beam_bp.c:2224`).
    #[test]
    fn call_count_pause_preserves_counter_false_clears_it() {
        let _vm = VmGuard::new();
        let mfa = mfa_tuple("cc_pause_mod", "fun_pause", 0);
        apply_trace_pattern_body(&mfa, &atom("true"), &call_count_list(), SESSION_DEFAULT).unwrap();

        for _ in 0..4 {
            maybe_increment_call_count("cc_pause_mod", "fun_pause", 0);
        }

        // pause: counting stops, but the count of 4 stays readable.
        apply_trace_pattern_body(&mfa, &atom("pause"), &call_count_list(), SESSION_DEFAULT)
            .unwrap();
        // Further increments are inert while the covering state is paused.
        for _ in 0..10 {
            maybe_increment_call_count("cc_pause_mod", "fun_pause", 0);
        }

        let paused = trace_info_body(None, &mfa, &atom("call_count"), SESSION_DEFAULT).unwrap();
        assert!(
            matches!(tuple_value(&paused).view(), ReprView::Int(4)),
            "paused counter must still read 4 (counting stopped, value preserved); got {:?}",
            tuple_value(&paused)
        );

        // false: now the breakpoint and counter are cleared -> false.
        apply_trace_pattern_body(&mfa, &atom("false"), &call_count_list(), SESSION_DEFAULT)
            .unwrap();
        let cleared = trace_info_body(None, &mfa, &atom("call_count"), SESSION_DEFAULT).unwrap();
        assert!(
            matches!(tuple_value(&cleared).view(), ReprView::Atom(a) if a.atom().as_str() == "false"),
            "false must clear the counter -> false; got {:?}",
            tuple_value(&cleared)
        );
    }

    // ---------------------------------------------------------------------------
    // call_time tests (:eprof substrate)
    // ---------------------------------------------------------------------------

    fn call_time_list() -> Term {
        list1(atom("call_time"))
    }

    /// `trace_info(Mfa, call_time)` on an enabled-but-uncalled MFA is the empty
    /// list (`[]`), distinct from `false` (not enabled).
    ///
    /// OTP: a matched function with no recorded samples reads back as
    /// `{call_time, []}` (verified against escript on OTP 29.0.5); only a
    /// not-traced function reads `{call_time, false}`. `eprof.erl:668` /
    /// `:678` branch on exactly this `[]` vs `false` distinction.
    #[test]
    fn call_time_enabled_uncalled_is_empty_list() {
        let _vm = VmGuard::new();
        let mfa = mfa_tuple("ct_mod_empty", "f", 1);
        apply_trace_pattern_body(&mfa, &atom("true"), &call_time_list(), SESSION_DEFAULT).unwrap();

        let info = trace_info_body(None, &mfa, &atom("call_time"), SESSION_DEFAULT).unwrap();
        assert!(
            matches!(tuple_value(&info).view(), ReprView::Nil),
            "enabled-but-uncalled call_time must be [], got {:?}",
            tuple_value(&info)
        );
    }

    /// `trace_info(Mfa, call_time)` on a not-traced MFA is `false`.
    #[test]
    fn call_time_not_enabled_is_false() {
        let _vm = VmGuard::new();
        let mfa = mfa_tuple("ct_mod_off", "f", 1);
        let info = trace_info_body(None, &mfa, &atom("call_time"), SESSION_DEFAULT).unwrap();
        assert!(
            matches!(tuple_value(&info).view(), ReprView::Atom(a) if a.atom().as_str() == "false"),
            "not-enabled call_time must be false, got {:?}",
            tuple_value(&info)
        );
    }

    /// The accumulator records the per-pid CALL COUNT exactly (the
    /// OTP-deterministic column eprof reports). Three enter/exit cycles in one
    /// pid -> `[{Pid, 3, _Sec, _USec}]`.
    ///
    /// OTP: `beam_bp.c::erts_build_timem_info` emits `{Pid, Count, Sec, USec}`;
    /// `Count` is `+1` per call-enter (`erts_trace_call_acc`).
    #[test]
    fn call_time_records_count_per_pid() {
        let vm = VmGuard::new();
        let mfa = mfa_tuple("ct_mod_count", "go", 0);
        apply_trace_pattern_body(&mfa, &atom("true"), &call_time_list(), SESSION_DEFAULT).unwrap();

        let pid = vm.pid(10);
        for _ in 0..3 {
            call_time_enter(
                &pid,
                dreamvm_trace::flags::TRACE_CALLS,
                "ct_mod_count",
                "go",
                0,
            );
            call_time_return(&pid);
        }

        let info = trace_info_body(None, &mfa, &atom("call_time"), SESSION_DEFAULT).unwrap();
        let list = tuple_value(&info);
        // [{Pid, 3, Sec, USec}]
        let entries = list_to_vec(&list);
        assert_eq!(entries.len(), 1, "exactly one pid bucket, got {entries:?}");
        if let ReprView::Tuple(t) = entries[0].view() {
            assert_eq!(t.len(), 4, "bucket must be a 4-tuple {{Pid,N,S,US}}");
            assert!(
                matches!(t[1].view(), ReprView::Int(3)),
                "count must be 3, got {:?}",
                t[1]
            );
            // Sec and USec are present integers (value is wall-volatile).
            assert!(matches!(t[2].view(), ReprView::Int(_)), "Sec must be int");
            assert!(matches!(t[3].view(), ReprView::Int(_)), "USec must be int");
        } else {
            panic!("bucket must be a tuple, got {:?}", entries[0]);
        }
    }

    /// Counts accumulate per-pid: two distinct pids calling the same MFA yield
    /// two buckets, each with its own count.
    #[test]
    fn call_time_buckets_per_pid() {
        let vm = VmGuard::new();
        let mfa = mfa_tuple("ct_mod_multi", "go", 1);
        apply_trace_pattern_body(&mfa, &atom("true"), &call_time_list(), SESSION_DEFAULT).unwrap();

        let p1 = vm.pid(1);
        let p2 = vm.pid(2);
        for _ in 0..2 {
            call_time_enter(
                &p1,
                dreamvm_trace::flags::TRACE_CALLS,
                "ct_mod_multi",
                "go",
                1,
            );
            call_time_return(&p1);
        }
        for _ in 0..5 {
            call_time_enter(
                &p2,
                dreamvm_trace::flags::TRACE_CALLS,
                "ct_mod_multi",
                "go",
                1,
            );
            call_time_return(&p2);
        }

        let info = trace_info_body(None, &mfa, &atom("call_time"), SESSION_DEFAULT).unwrap();
        let entries = list_to_vec(&tuple_value(&info));
        assert_eq!(entries.len(), 2, "two pid buckets, got {entries:?}");
        let mut counts: Vec<i64> = entries
            .iter()
            .filter_map(|e| match e.view() {
                ReprView::Tuple(t) if t.len() == 4 => match t[1].view() {
                    ReprView::Int(n) => Some(n),
                    _ => None,
                },
                _ => None,
            })
            .collect();
        counts.sort_unstable();
        assert_eq!(counts, vec![2, 5], "per-pid counts must be 2 and 5");
    }

    /// A wildcard call_time pattern (`{'_','_','_'}` -- what eprof installs via
    /// `set_pattern_trace`) is observable per-concrete-MFA, mirroring the
    /// call_count wildcard contract.
    #[test]
    fn call_time_wildcard_observable_per_mfa() {
        let vm = VmGuard::new();
        apply_trace_pattern_body(
            &mfa_tuple("_", "_", -1), // {'_','_','_'} wildcard
            &atom("true"),
            &call_time_list(),
            SESSION_DEFAULT,
        )
        .ok();
        // The wildcard MFA-spec uses atoms '_'; build it explicitly.
        let wild = Term::tuple(vec![atom("_"), atom("_"), atom("_")]);
        apply_trace_pattern_body(&wild, &atom("true"), &call_time_list(), SESSION_DEFAULT).unwrap();

        let pid = vm.pid(7);
        call_time_enter(&pid, dreamvm_trace::flags::TRACE_CALLS, "ct_wild", "go", 1);
        call_time_return(&pid);
        call_time_enter(
            &pid,
            dreamvm_trace::flags::TRACE_CALLS,
            "ct_wild",
            "helper",
            2,
        );
        call_time_return(&pid);
        call_time_enter(
            &pid,
            dreamvm_trace::flags::TRACE_CALLS,
            "ct_wild",
            "helper",
            2,
        );
        call_time_return(&pid);

        let go = trace_info_body(
            None,
            &mfa_tuple("ct_wild", "go", 1),
            &atom("call_time"),
            SESSION_DEFAULT,
        )
        .unwrap();
        let go_entries = list_to_vec(&tuple_value(&go));
        assert_eq!(go_entries.len(), 1);
        assert!(
            matches!(go_entries[0].view(), ReprView::Tuple(t) if matches!(t[1].view(), ReprView::Int(1)))
        );

        let helper = trace_info_body(
            None,
            &mfa_tuple("ct_wild", "helper", 2),
            &atom("call_time"),
            SESSION_DEFAULT,
        )
        .unwrap();
        let helper_entries = list_to_vec(&tuple_value(&helper));
        assert_eq!(helper_entries.len(), 1);
        assert!(
            matches!(helper_entries[0].view(), ReprView::Tuple(t) if matches!(t[1].view(), ReprView::Int(2)))
        );
    }

    /// `pause` preserves the accumulator as readable (eprof reads back AFTER
    /// pausing); `false` clears it; `restart` zeroes it. Mirrors the call_count
    /// pause/false/restart contract.
    #[test]
    fn call_time_pause_preserves_false_clears_restart_zeroes() {
        let vm = VmGuard::new();
        let mfa = mfa_tuple("ct_pause", "go", 0);
        apply_trace_pattern_body(&mfa, &atom("true"), &call_time_list(), SESSION_DEFAULT).unwrap();

        let pid = vm.pid(3);
        for _ in 0..4 {
            call_time_enter(&pid, dreamvm_trace::flags::TRACE_CALLS, "ct_pause", "go", 0);
            call_time_return(&pid);
        }

        // pause: counting stops, count of 4 stays readable.
        apply_trace_pattern_body(&mfa, &atom("pause"), &call_time_list(), SESSION_DEFAULT).unwrap();
        // Inert while paused (TRACE_CALLS set, but pattern is paused so no increment).
        call_time_enter(&pid, dreamvm_trace::flags::TRACE_CALLS, "ct_pause", "go", 0);
        call_time_return(&pid);

        let paused = trace_info_body(None, &mfa, &atom("call_time"), SESSION_DEFAULT).unwrap();
        let pe = list_to_vec(&tuple_value(&paused));
        assert_eq!(pe.len(), 1, "paused accumulator must still be readable");
        assert!(
            matches!(pe[0].view(), ReprView::Tuple(t) if matches!(t[1].view(), ReprView::Int(4))),
            "paused count must read 4, got {:?}",
            pe[0]
        );

        // restart: re-enable + zero the accumulator -> [].
        apply_trace_pattern_body(&mfa, &atom("restart"), &call_time_list(), SESSION_DEFAULT)
            .unwrap();
        let restarted = trace_info_body(None, &mfa, &atom("call_time"), SESSION_DEFAULT).unwrap();
        assert!(
            matches!(tuple_value(&restarted).view(), ReprView::Nil),
            "restart must zero the accumulator -> [], got {:?}",
            tuple_value(&restarted)
        );

        // false: clear the breakpoint and accumulator -> false.
        apply_trace_pattern_body(&mfa, &atom("false"), &call_time_list(), SESSION_DEFAULT).unwrap();
        let cleared = trace_info_body(None, &mfa, &atom("call_time"), SESSION_DEFAULT).unwrap();
        assert!(
            matches!(tuple_value(&cleared).view(), ReprView::Atom(a) if a.atom().as_str() == "false"),
            "false must clear -> false, got {:?}",
            tuple_value(&cleared)
        );
    }

    /// `any_call_time_active()` tracks the `sessions_with_call_time` counter:
    /// false on a fresh VM, true after enabling, false again after clearing.
    #[test]
    fn call_time_active_probe_tracks_enable_disable() {
        let _vm = VmGuard::new();
        assert!(!any_call_time_active(), "fresh VM has no call_time session");
        let mfa = mfa_tuple("ct_probe", "f", 0);
        apply_trace_pattern_body(&mfa, &atom("true"), &call_time_list(), SESSION_DEFAULT).unwrap();
        assert!(any_call_time_active(), "enabled -> active");
        apply_trace_pattern_body(&mfa, &atom("false"), &call_time_list(), SESSION_DEFAULT).unwrap();
        assert!(!any_call_time_active(), "cleared -> inactive");
    }

    // ---------------------------------------------------------------------------
    // call_memory tests (tprof `call_memory` substrate, OTP 27+)
    // ---------------------------------------------------------------------------

    fn call_memory_list() -> Term {
        list1(atom("call_memory"))
    }

    /// `trace_info(Mfa, call_memory)` on an enabled-but-uncalled MFA is the
    /// empty list (`[]`), distinct from `false` (not enabled) -- mirroring the
    /// call_time / call_count enabled-vs-disabled contract. This is what closes
    /// the original divergence: while the `[call_memory]` pattern is armed,
    /// `trace_info` must NOT report `false` (the "not enabled" signal `tprof`'s
    /// `combine_trace` maps to `fail`).
    #[test]
    fn call_memory_enabled_uncalled_is_empty_list() {
        let _vm = VmGuard::new();
        let mfa = mfa_tuple("cm_mod_empty", "f", 1);
        apply_trace_pattern_body(&mfa, &atom("true"), &call_memory_list(), SESSION_DEFAULT)
            .unwrap();

        let info = trace_info_body(None, &mfa, &atom("call_memory"), SESSION_DEFAULT).unwrap();
        assert!(
            matches!(tuple_value(&info).view(), ReprView::Nil),
            "enabled-but-uncalled call_memory must be [], got {:?}",
            tuple_value(&info)
        );
    }

    /// `trace_info(Mfa, call_memory)` on a not-traced MFA is `false`.
    #[test]
    fn call_memory_not_enabled_is_false() {
        let _vm = VmGuard::new();
        let mfa = mfa_tuple("cm_mod_off", "f", 1);
        let info = trace_info_body(None, &mfa, &atom("call_memory"), SESSION_DEFAULT).unwrap();
        assert!(
            matches!(tuple_value(&info).view(), ReprView::Atom(a) if a.atom().as_str() == "false"),
            "not-enabled call_memory must be false, got {:?}",
            tuple_value(&info)
        );
    }

    /// The accumulator records the per-pid CALL COUNT exactly AND the heap WORDS
    /// allocated, charged by the per-pid memory cursor. A self-recursive MFA
    /// entered three times at cumulative word counts 0, 2, 4 (each call alloced
    /// 2 words before the next enter) accrues count=3 and the delta-summed words.
    ///
    /// Cursor model (mirrors `call_time`): enter@0 advances the cursor to
    /// (go, 0); enter@2 flushes the previous (go) frame's delta 2-0=2 then
    /// re-advances to (go, 2); enter@4 flushes 4-2=2 -> words=4. The third call's
    /// open interval is bounded by `call_memory_return` (here we close it with a
    /// final return@6, flushing 6-4=2 -> words=6, count=3).
    #[test]
    fn call_memory_records_count_and_words_per_pid() {
        let vm = VmGuard::new();
        let mfa = mfa_tuple("cm_mod_count", "go", 0);
        apply_trace_pattern_body(&mfa, &atom("true"), &call_memory_list(), SESSION_DEFAULT)
            .unwrap();

        let pid = vm.pid(10);
        // Cumulative allocated-word counts at each instrumented call-enter: each
        // call allocated 2 words before the next enter (a cons cell).
        for words in [0u64, 2, 4] {
            maybe_increment_call_memory(
                &pid,
                dreamvm_trace::flags::TRACE_CALLS,
                words,
                "cm_mod_count",
                "go",
                0,
            );
        }
        // Close the last open interval (the third enter's words are charged on
        // return), final cumulative count 6. No caller to re-arm onto here.
        call_memory_return(&pid, 6, None);

        let info = trace_info_body(None, &mfa, &atom("call_memory"), SESSION_DEFAULT).unwrap();
        let entries = list_to_vec(&tuple_value(&info));
        assert_eq!(entries.len(), 1, "exactly one pid bucket, got {entries:?}");
        if let ReprView::Tuple(t) = entries[0].view() {
            assert_eq!(t.len(), 3, "bucket must be a 3-tuple {{Pid, Count, Words}}");
            assert!(
                matches!(t[1].view(), ReprView::Int(3)),
                "count must be 3, got {:?}",
                t[1]
            );
            assert!(
                matches!(t[2].view(), ReprView::Int(6)),
                "Words must be 6 (three 2-word allocations charged by the cursor), got {:?}",
                t[2]
            );
        } else {
            panic!("bucket must be a tuple, got {:?}", entries[0]);
        }
    }

    /// `pause` (what `tprof` installs before collecting) stops counting but
    /// PRESERVES the per-pid counts as readable; `false` clears them. Mirrors
    /// the call_count / call_time pause contract.
    #[test]
    fn call_memory_pause_preserves_false_clears() {
        let vm = VmGuard::new();
        let mfa = mfa_tuple("cm_pause_mod", "fun_pause", 0);
        apply_trace_pattern_body(&mfa, &atom("true"), &call_memory_list(), SESSION_DEFAULT)
            .unwrap();

        let pid = vm.pid(7);
        for words in 0..4u64 {
            maybe_increment_call_memory(
                &pid,
                dreamvm_trace::flags::TRACE_CALLS,
                words,
                "cm_pause_mod",
                "fun_pause",
                0,
            );
        }

        // pause: counting stops, but the count of 4 stays readable.
        apply_trace_pattern_body(&mfa, &atom("pause"), &call_memory_list(), SESSION_DEFAULT)
            .unwrap();
        for words in 4..14u64 {
            maybe_increment_call_memory(
                &pid,
                dreamvm_trace::flags::TRACE_CALLS,
                words,
                "cm_pause_mod",
                "fun_pause",
                0,
            );
        }

        let paused = trace_info_body(None, &mfa, &atom("call_memory"), SESSION_DEFAULT).unwrap();
        let entries = list_to_vec(&tuple_value(&paused));
        assert_eq!(entries.len(), 1, "paused bucket must still be readable");
        if let ReprView::Tuple(t) = entries[0].view() {
            assert!(
                matches!(t[1].view(), ReprView::Int(4)),
                "paused counter must still read 4 (counting stopped, value preserved); got {:?}",
                t[1]
            );
        } else {
            panic!("bucket must be a tuple");
        }

        // false: now the breakpoint and counts are cleared -> false.
        apply_trace_pattern_body(&mfa, &atom("false"), &call_memory_list(), SESSION_DEFAULT)
            .unwrap();
        let cleared = trace_info_body(None, &mfa, &atom("call_memory"), SESSION_DEFAULT).unwrap();
        assert!(
            matches!(tuple_value(&cleared).view(), ReprView::Atom(a) if a.atom().as_str() == "false"),
            "false must clear the counts -> false; got {:?}",
            tuple_value(&cleared)
        );
    }

    // ---------------------------------------------------------------------------
    // Shared-breakpoint tests: OTP's one `GenericBp` per function and session
    // ---------------------------------------------------------------------------

    fn profile_info(mfa: &Term, class: &str) -> Term {
        tuple_value(&trace_info_body(None, mfa, &atom(class), SESSION_DEFAULT).unwrap())
    }

    fn is_false(term: &Term) -> bool {
        matches!(term.view(), ReprView::Atom(a) if a.atom().as_str() == "false")
    }

    /// `pause` and `restart` never install a breakpoint on a function that has
    /// none, but they DO materialize an absent profile class as ACTIVE when the
    /// function already carries any other local, meta, or profile breakpoint in
    /// the same session.
    ///
    /// OTP: `beam_bp.c::set_function_break` returns early on
    /// `ERTS_BREAK_PAUSE` / `ERTS_BREAK_RESTART` only when
    /// `get_staging_bp_session` finds no `GenericBp`; when one exists for
    /// another class it falls through to "Initialize the new breakpoint data"
    /// and ORs in `ERTS_BPF_COUNT|ERTS_BPF_COUNT_ACTIVE` (the flags
    /// `erts_set_count_break` always passes), so the materialized class counts.
    /// Verified on OTP 29.0.5: `true [call_count]`, `pause [call_time]`, three
    /// calls -> `{call_count,3}`, `{call_time,[]}` (one entry with the caller
    /// call-traced).
    #[test]
    fn pause_materializes_absent_class_active_when_another_class_is_installed() {
        let _vm = VmGuard::new();
        let mfa = mfa_tuple("shared_bp_mod", "fun_a", 1);

        // Fresh function: pause and restart install nothing.
        apply_trace_pattern_body(&mfa, &atom("pause"), &call_count_list(), SESSION_DEFAULT)
            .unwrap();
        apply_trace_pattern_body(&mfa, &atom("restart"), &call_time_list(), SESSION_DEFAULT)
            .unwrap();
        assert!(is_false(&profile_info(&mfa, "call_count")));
        assert!(is_false(&profile_info(&mfa, "call_time")));

        // call_time present: pause on the absent call_count materializes an
        // ACTIVE counter, and it counts.
        apply_trace_pattern_body(&mfa, &atom("true"), &call_time_list(), SESSION_DEFAULT).unwrap();
        apply_trace_pattern_body(&mfa, &atom("pause"), &call_count_list(), SESSION_DEFAULT)
            .unwrap();
        for _ in 0..3 {
            maybe_increment_call_count("shared_bp_mod", "fun_a", 1);
        }
        assert!(
            matches!(profile_info(&mfa, "call_count").view(), ReprView::Int(3)),
            "materialized call_count must be active: got {:?}",
            profile_info(&mfa, "call_count")
        );
        // The class that was present is untouched.
        assert!(matches!(
            profile_info(&mfa, "call_time").view(),
            ReprView::Nil
        ));

        // Clearing every class frees the shared breakpoint; pause is inert again.
        apply_trace_pattern_body(
            &mfa,
            &atom("false"),
            &list2(atom("call_count"), atom("call_time")),
            SESSION_DEFAULT,
        )
        .unwrap();
        apply_trace_pattern_body(&mfa, &atom("pause"), &call_memory_list(), SESSION_DEFAULT)
            .unwrap();
        assert!(is_false(&profile_info(&mfa, "call_memory")));

        // A local breakpoint counts as the shared breakpoint too, and within one
        // call OTP installs `local` (count_op 0) before it visits the profile
        // classes, so `pause [local, call_count]` on a fresh function yields an
        // active counter.
        let mfa_b = mfa_tuple("shared_bp_mod", "fun_b", 1);
        apply_trace_pattern_body(
            &mfa_b,
            &atom("pause"),
            &list2(atom("local"), atom("call_count")),
            SESSION_DEFAULT,
        )
        .unwrap();
        for _ in 0..2 {
            maybe_increment_call_count("shared_bp_mod", "fun_b", 1);
        }
        assert!(
            matches!(profile_info(&mfa_b, "call_count").view(), ReprView::Int(2)),
            "local + pause call_count in one call must count: got {:?}",
            profile_info(&mfa_b, "call_count")
        );
    }

    /// The shared breakpoint is per function, so a wildcard pause materializes
    /// a class only underneath the functions that already carry one.
    ///
    /// OTP 29.0.5: `local` on `t/1`, `pause [call_count]` on `{M,'_','_'}` ->
    /// `t/1` `{call_count,N}`, sibling `u/1` `{call_count,false}`; and
    /// `call_count` on `{M,'_','_'}`, `false [call_count]` on `t/1`,
    /// `pause [call_time]` on `{M,'_','_'}` -> `u/1` `{call_time,[]}`, `t/1`
    /// `{call_time,false}`.
    #[test]
    fn wildcard_pause_materializes_only_under_existing_breakpoints() {
        let _vm = VmGuard::new();
        let wildcard = Term::tuple(vec![atom("shared_bp_wild"), atom("_"), atom("_")]);
        let t = mfa_tuple("shared_bp_wild", "t", 1);
        let u = mfa_tuple("shared_bp_wild", "u", 1);

        apply_trace_pattern_body(&t, &atom("true"), &list1(atom("local")), SESSION_DEFAULT)
            .unwrap();
        apply_trace_pattern_body(
            &wildcard,
            &atom("pause"),
            &call_count_list(),
            SESSION_DEFAULT,
        )
        .unwrap();
        maybe_increment_call_count("shared_bp_wild", "t", 1);
        maybe_increment_call_count("shared_bp_wild", "u", 1);
        assert!(matches!(
            profile_info(&t, "call_count").view(),
            ReprView::Int(1)
        ));
        assert!(is_false(&profile_info(&u, "call_count")));

        apply_trace_pattern_body(
            &wildcard,
            &atom("false"),
            &list2(atom("local"), atom("call_count")),
            SESSION_DEFAULT,
        )
        .unwrap();
        apply_trace_pattern_body(
            &wildcard,
            &atom("true"),
            &call_count_list(),
            SESSION_DEFAULT,
        )
        .unwrap();
        apply_trace_pattern_body(&t, &atom("false"), &call_count_list(), SESSION_DEFAULT).unwrap();
        apply_trace_pattern_body(
            &wildcard,
            &atom("pause"),
            &call_time_list(),
            SESSION_DEFAULT,
        )
        .unwrap();
        assert!(matches!(
            profile_info(&u, "call_time").view(),
            ReprView::Nil
        ));
        assert!(is_false(&profile_info(&t, "call_time")));
        assert!(is_false(&profile_info(&t, "call_count")));
    }

    /// `any_call_memory_active` tracks the enable/disable transition, gating the
    /// interpreter's hot-path increment.
    #[test]
    fn call_memory_active_probe_tracks_enable_disable() {
        let _vm = VmGuard::new();
        assert!(
            !any_call_memory_active(),
            "fresh VM has no call_memory session"
        );
        let mfa = mfa_tuple("cm_probe", "f", 0);
        apply_trace_pattern_body(&mfa, &atom("true"), &call_memory_list(), SESSION_DEFAULT)
            .unwrap();
        assert!(any_call_memory_active(), "enabled -> active");
        apply_trace_pattern_body(&mfa, &atom("false"), &call_memory_list(), SESSION_DEFAULT)
            .unwrap();
        assert!(!any_call_memory_active(), "cleared -> inactive");
    }

    /// A `[call_memory]` breakpoint-only pattern does NOT install a call-MESSAGE
    /// trace pattern -- `trace_info(MFA, traced)` stays `false` (mirroring
    /// call_count / call_time). Otherwise a process with the `call` flag would
    /// spuriously emit `{trace, _, call, MFA}` for every call.
    #[test]
    fn call_memory_breakpoint_only_does_not_set_traced() {
        let _vm = VmGuard::new();
        let mfa = mfa_tuple("cm_bp_only", "f", 1);
        apply_trace_pattern_body(&mfa, &atom("true"), &call_memory_list(), SESSION_DEFAULT)
            .unwrap();
        let traced = trace_info_body(None, &mfa, &atom("traced"), SESSION_DEFAULT).unwrap();
        assert!(
            matches!(tuple_value(&traced).view(), ReprView::Atom(a) if a.atom().as_str() == "false"),
            "call_memory-only pattern must not set a call-message trace (traced=false); got {:?}",
            tuple_value(&traced)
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
        let session_a = trace_session_allocate(None, None);
        let sid_a = session_id_from_term(&session_a).expect("valid handle");
        apply_trace_pattern_body(
            &mfa_tuple("lists", "map_session_a", 2),
            &atom("true"),
            &nil(),
            sid_a,
        )
        .unwrap();

        // Session B: trace lists:filter/2
        let session_b = trace_session_allocate(None, None);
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
        let session = trace_session_allocate(None, None);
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
        let session = trace_session_allocate(None, None);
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
        assert!(
            !trace_session_free(&session),
            "destroying an inactive session returns false"
        );
        {
            let vm = trace_vm();
            let map = vm.trace.read().unwrap();
            assert!(map.get(sid).is_none(), "session must be gone after destroy");
        }
    }

    /// Destroying a custom session retires every VM-level fast-path count that
    /// the session contributed. The registry entry itself was already removed,
    /// but leaving these counters non-zero made a VM pay trace/profile gates
    /// forever after a short-lived `dbg`, `cprof`, `eprof`, or `tprof` session.
    #[test]
    fn session_destroy_releases_all_fast_path_counts() {
        let vm = VmGuard::new();
        let session = trace_session_allocate(None, None);
        let sid = session_id_from_term(&session).expect("valid handle");

        apply_trace_pattern_body(
            &mfa_tuple("destroy_gate", "message", 0),
            &atom("true"),
            &nil(),
            sid,
        )
        .unwrap();
        apply_trace_pattern_body(
            &mfa_tuple("destroy_gate", "count", 0),
            &atom("true"),
            &call_count_list(),
            sid,
        )
        .unwrap();
        apply_trace_pattern_body(
            &mfa_tuple("destroy_gate", "time", 0),
            &atom("true"),
            &call_time_list(),
            sid,
        )
        .unwrap();
        apply_trace_pattern_body(
            &mfa_tuple("destroy_gate", "memory", 0),
            &atom("true"),
            &call_memory_list(),
            sid,
        )
        .unwrap();

        assert_eq!(
            vm.registries()
                .sessions_with_patterns
                .load(Ordering::Relaxed),
            1
        );
        assert_eq!(
            vm.registries()
                .sessions_with_call_count
                .load(Ordering::Relaxed),
            1
        );
        assert_eq!(
            vm.registries()
                .sessions_with_call_time
                .load(Ordering::Relaxed),
            1
        );
        assert_eq!(
            vm.registries()
                .sessions_with_call_memory
                .load(Ordering::Relaxed),
            1
        );

        assert!(trace_session_free(&session));
        assert_eq!(
            vm.registries()
                .sessions_with_patterns
                .load(Ordering::Relaxed),
            0
        );
        assert_eq!(
            vm.registries()
                .sessions_with_call_count
                .load(Ordering::Relaxed),
            0
        );
        assert_eq!(
            vm.registries()
                .sessions_with_call_time
                .load(Ordering::Relaxed),
            0
        );
        assert_eq!(
            vm.registries()
                .sessions_with_call_memory
                .load(Ordering::Relaxed),
            0
        );
    }

    /// Session-scoped pattern writes reject a destroyed strong handle and
    /// leave its registry absent, so teardown cannot recreate the map entry.
    #[test]
    fn destroyed_session_pattern_write_does_not_recreate_registry() {
        let _vm = VmGuard::new();
        let mut table = _vm.process_table();
        let caller = table.spawn(SpawnOpts::default());
        let session = trace_session_allocate(None, Some("dead_write".into()));
        let sid = session_id_from_term(&session).expect("valid handle");
        assert!(trace_session_free(&session));

        assert!(
            bif_erts_internal_trace_pattern_4_impl_inner(
                &caller,
                session,
                mfa_tuple("dead_write", "target", 0),
                atom("false"),
                nil(),
                &mut dreamvm_process::ResidentOps::bind(&mut table, None),
            )
            .is_err()
        );

        let vm = trace_vm();
        assert!(
            vm.trace.read().unwrap().get(sid).is_none(),
            "a destroyed handle must not recreate its SessionMap entry"
        );
    }

    /// `trace_info_session_list` (the `trace:session_info/1` enumeration probe)
    /// reports each matching session as `{Name, Index}`, where `Index` is the
    /// 0-based rank of the session in the live custom-session list (not the
    /// allocation id, which the global allocator never resets). Pins the three
    /// target forms against the OTP 29.0.5 contract captured in
    /// `trace_session_smoke.erl::session_info_probe/0`.
    #[test]
    fn session_info_enumerates_matching_sessions() {
        use dreamvm_process::SpawnOpts;

        let _vm = VmGuard::new();
        let mut table = _vm.process_table();
        let worker = table.spawn(SpawnOpts::default());
        let other = table.spawn(SpawnOpts::default());
        let tracer = table.spawn(SpawnOpts::default());

        // Two named sessions; A traces `worker` + patterns compute/1, B is idle.
        let session_a = trace_session_allocate(Some(tracer.clone()), Some("sess_a".into()));
        let sid_a = session_id_from_term(&session_a).expect("handle A");
        let session_b = trace_session_allocate(Some(tracer.clone()), Some("sess_b".into()));
        let _sid_b = session_id_from_term(&session_b).expect("handle B");

        register_tracee_in_session(&mut table, &worker, sid_a, &tracer);
        apply_trace_pattern_body(&mfa_tuple("m", "compute", 1), &atom("true"), &nil(), sid_a)
            .unwrap();

        // Helper: pull the {session, List} body's element pairs as (name, idx).
        let pairs = |target: &Term| -> Vec<(String, i64)> {
            let body = trace_info_session_list(target);
            let elems = match body.view() {
                ReprView::Tuple(e) => e,
                other => panic!("expected {{session, List}}, got {other:?}"),
            };
            assert_eq!(elems.len(), 2);
            assert!(matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == "session"));
            list_to_vec(&elems[1])
                .iter()
                .map(|t| {
                    let p = match t.view() {
                        ReprView::Tuple(e) => e,
                        other => panic!("expected {{Name, Index}}, got {other:?}"),
                    };
                    let name = match p[0].view() {
                        ReprView::Atom(a) => a.atom().as_str().to_string(),
                        other => panic!("name atom, got {other:?}"),
                    };
                    let idx = match p[1].view() {
                        ReprView::Int(n) => n,
                        ReprView::Atom(a) if a.atom().as_str() == "default" => -1,
                        other => panic!("index int, got {other:?}"),
                    };
                    (name, idx)
                })
                .collect()
        };

        // by-pid: only session A traces the worker, at rank 0.
        assert_eq!(
            pairs(&pid_term(
                &dreamvm_process::ResidentOps::bind(&mut table, None),
                &worker
            )),
            vec![("sess_a".to_string(), 0)],
            "session_info(Worker)"
        );
        // by-MFA: only session A patterns compute/1.
        assert_eq!(
            pairs(&mfa_tuple("m", "compute", 1)),
            vec![("sess_a".to_string(), 0)],
            "session_info({{m, compute, 1}})"
        );
        // all: both custom sessions (ranks 0, 1) + the legacy default sentinel.
        assert_eq!(
            pairs(&atom("any")),
            vec![
                ("sess_a".to_string(), 0),
                ("sess_b".to_string(), 1),
                ("legacy".to_string(), -1),
            ],
            "session_info(all)"
        );
        // untraced: a process no session traces -> [].
        assert_eq!(
            pairs(&pid_term(
                &dreamvm_process::ResidentOps::bind(&mut table, None),
                &other
            )),
            Vec::<(String, i64)>::new(),
            "session_info(Untraced)"
        );

        trace_session_free(&session_a);
        trace_session_free(&session_b);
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
        tracee: &DreamPid,
        session_id: u64,
        tracer: &DreamPid,
    ) {
        let tracee = table
            .resident_pid(tracee)
            .expect("registered tracee remains resident in its exact VM domain");
        // Set TRACE_CALLS on the PCB (the union flag).
        if let Some(proc) = table.get_mut(&tracee) {
            proc.flags.trace_flags |= TRACE_CALLS;
            proc.flags.tracer = Some(tracer.clone());
        }
        // Record membership in the session registry.
        let vm = trace_vm();
        let mut map = vm.trace.write().unwrap();
        let reg = map.get_or_default_mut(session_id);
        reg.tracees.insert(tracee, (TRACE_CALLS, tracer.clone()));
    }

    struct IsolatedTraceOutcome {
        vm: std::sync::Arc<crate::vm_registries::VmRegistries>,
        live_sessions: usize,
        own_event: bool,
        foreign_event: bool,
    }

    fn run_isolated_trace_case(
        barrier: std::sync::Arc<std::sync::Barrier>,
        own_function: &'static str,
        foreign_function: &'static str,
    ) -> IsolatedTraceOutcome {
        let vm = VmGuard::new();
        let installed = crate::vm_registries::current_vm().expect("test VM must be installed");
        assert!(
            std::sync::Arc::ptr_eq(&installed, vm.registries()),
            "the trace test must execute against the VM it owns"
        );

        let mut table = vm.process_table();
        let tracee = table.spawn(SpawnOpts::default());
        let tracer_identity = table.spawn(SpawnOpts::default());
        let session = trace_session_allocate(None, None);
        let sid = session_id_from_term(&session).expect("valid session handle");
        apply_trace_pattern_body(
            &mfa_tuple("parallel_trace", own_function, 0),
            &atom("true"),
            &nil(),
            sid,
        )
        .unwrap();
        register_tracee_in_session(&mut table, &tracee, sid, &tracer_identity);

        // Both threads deliberately use colliding local pid numbers. If they
        // share the fallback registry, each sees both sessions and the peer's
        // pattern can route into its own same-numbered tracer mailbox.
        barrier.wait();
        let live_sessions = vm.registries().trace.read().unwrap().0.len();

        emit_call_event(
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
            &tracee,
            &tracer_identity,
            "parallel_trace",
            own_function,
            nil(),
        );
        let own_event = pop_tracer_msg(&mut table, &tracer_identity).is_some();
        emit_call_event(
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
            &tracee,
            &tracer_identity,
            "parallel_trace",
            foreign_function,
            nil(),
        );
        let foreign_event = pop_tracer_msg(&mut table, &tracer_identity).is_some();

        // Keep both sessions live until both observations are complete.
        barrier.wait();
        assert!(trace_session_free(&session));
        IsolatedTraceOutcome {
            vm: std::sync::Arc::clone(vm.registries()),
            live_sessions,
            own_event,
            foreign_event,
        }
    }

    /// Two trace tests running concurrently own distinct VM registries even
    /// when their local process tables allocate identical pid numbers.
    ///
    /// This deterministically fails under the old shared-fallback shape: each
    /// thread observes two sessions, and the other thread's pattern matches its
    /// colliding local tracee/tracer identities.
    #[test]
    fn parallel_trace_tests_do_not_share_vm_registries() {
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
        let (a, b) = std::thread::scope(|scope| {
            let a_barrier = std::sync::Arc::clone(&barrier);
            let b_barrier = std::sync::Arc::clone(&barrier);
            let a = scope.spawn(move || run_isolated_trace_case(a_barrier, "only_a", "only_b"));
            let b = scope.spawn(move || run_isolated_trace_case(b_barrier, "only_b", "only_a"));
            (
                a.join().expect("trace test A must not panic"),
                b.join().expect("trace test B must not panic"),
            )
        });

        assert!(
            !std::sync::Arc::ptr_eq(&a.vm, &b.vm),
            "parallel trace tests must own different VmRegistries"
        );
        for (name, outcome) in [("A", a), ("B", b)] {
            assert_eq!(
                outcome.live_sessions, 1,
                "trace test {name} must see only its own session"
            );
            assert!(outcome.own_event, "trace test {name} missed its own event");
            assert!(
                !outcome.foreign_event,
                "trace test {name} received the other VM's event"
            );
        }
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
        use dreamvm_process::SpawnOpts;

        let mut table = _vm.process_table();
        let tracee = table.spawn(SpawnOpts::default());
        let tracer_a = table.spawn(SpawnOpts::default());
        let tracer_b = table.spawn(SpawnOpts::default());

        let session_a = trace_session_allocate(None, None);
        let sid_a = session_id_from_term(&session_a).expect("valid handle A");
        let session_b = trace_session_allocate(None, None);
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
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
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
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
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
        use dreamvm_process::SpawnOpts;

        let mut table = _vm.process_table();
        let tracee = table.spawn(SpawnOpts::default());
        let tracer_default = table.spawn(SpawnOpts::default());
        let tracer_custom = table.spawn(SpawnOpts::default());

        let session_custom = trace_session_allocate(None, None);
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
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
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
        let session = trace_session_allocate(None, None);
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
        use dreamvm_process::SpawnOpts;

        let mut table = _vm.process_table();
        let tracee = table.spawn(SpawnOpts::default());
        let tracer = table.spawn(SpawnOpts::default());

        // Allocate a custom session and register the tracee with TRACE_CALLS.
        let session = trace_session_allocate(None, None);
        let sid = session_id_from_term(&session).expect("valid handle");
        register_tracee_in_session(&mut table, &tracee, sid, &tracer);

        let target = pid_term(
            &dreamvm_process::ResidentOps::bind(&mut table, None),
            &tracee,
        );
        let result = trace_info_body(
            Some(&mut dreamvm_process::ResidentOps::bind(&mut table, None)),
            &target,
            &atom("flags"),
            sid,
        )
        .unwrap();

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
        let session_b = trace_session_allocate(None, None);
        let sid_b = session_id_from_term(&session_b).expect("valid handle B");
        let result_b = trace_info_body(
            Some(&mut dreamvm_process::ResidentOps::bind(&mut table, None)),
            &target,
            &atom("flags"),
            sid_b,
        )
        .unwrap();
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
        let session = trace_session_allocate(None, None);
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
        use dreamvm_process::SpawnOpts;

        let mut table = _vm.process_table();
        let tracee = table.spawn(SpawnOpts::default());

        let session = trace_session_allocate(None, None);
        let sid = session_id_from_term(&session).expect("valid handle");

        // Destroy the session.
        assert!(trace_session_free(&session), "destroy must succeed");

        // After destruction the registry entry is gone; trace_info_body must
        // return {flags, undefined} rather than panicking or returning stale data.
        let target = pid_term(
            &dreamvm_process::ResidentOps::bind(&mut table, None),
            &tracee,
        );
        let result = trace_info_body(
            Some(&mut dreamvm_process::ResidentOps::bind(&mut table, None)),
            &target,
            &atom("flags"),
            sid,
        )
        .unwrap();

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

    // -----------------------------------------------------------------------
    // system_monitor / system_profile canonicalisation (vs OTP 29.0.5)
    // -----------------------------------------------------------------------

    /// Render a canonicalised option list as the `~p`-style atom/tuple tokens so
    /// the assertions read like the OTP read-back.
    fn render_opts(t: &Term) -> Vec<String> {
        list_to_vec(t)
            .iter()
            .map(|e| match e.view() {
                ReprView::Atom(a) => a.atom().as_str().to_string(),
                ReprView::Tuple(elems) if elems.len() == 2 => {
                    let tag = match elems[0].view() {
                        ReprView::Atom(a) => a.atom().as_str().to_string(),
                        other => format!("{other:?}"),
                    };
                    format!("{{{tag},{}}}", render_val(&elems[1]))
                }
                other => format!("{other:?}"),
            })
            .collect()
    }

    fn render_val(t: &Term) -> String {
        match t.view() {
            ReprView::Int(n) => n.to_string(),
            ReprView::Tuple(elems) => {
                let inner: Vec<String> = elems.iter().map(render_val).collect();
                format!("{{{}}}", inner.join(","))
            }
            ReprView::Atom(a) => a.atom().as_str().to_string(),
            other => format!("{other:?}"),
        }
    }

    /// `system_monitor` settings come back in OTP's FIXED order (not the
    /// caller's), with `large_heap` clamped to a minimum of `16384` and
    /// `long_gc` / `long_schedule` to `1`. Proved against OTP 29.0.5
    /// (`system_monitor(Self, [{long_gc,100},{large_heap,1000},busy_port,
    /// busy_dist_port])` reads back
    /// `[busy_dist_port,busy_port,{large_heap,16384},{long_gc,100}]`).
    #[test]
    fn system_monitor_canonical_order_and_clamps() {
        // [{long_gc,100},{large_heap,1000},busy_port,busy_dist_port]
        let input = Term::cons(
            Term::tuple(vec![atom("long_gc"), Term::int(100)]),
            Term::cons(
                Term::tuple(vec![atom("large_heap"), Term::int(1000)]),
                Term::cons(atom("busy_port"), Term::cons(atom("busy_dist_port"), nil())),
            ),
        );
        let canon = canonicalize_system_monitor_opts(&input).unwrap();
        assert_eq!(
            render_opts(&canon),
            vec![
                "busy_dist_port",
                "busy_port",
                "{large_heap,16384}",
                "{long_gc,100}",
            ],
            "fixed order + large_heap clamped to 16384"
        );
    }

    /// A `false` threshold value removes the option; `{long_gc, 0}` clamps to
    /// `1`. Proved against OTP 29.0.5 (`{large_heap, false}` -> `[]`,
    /// `{long_gc, 0}` -> `[{long_gc, 1}]`).
    #[test]
    fn system_monitor_false_removes_and_zero_clamps() {
        let lh_false = Term::cons(Term::tuple(vec![atom("large_heap"), atom("false")]), nil());
        assert!(
            render_opts(&canonicalize_system_monitor_opts(&lh_false).unwrap()).is_empty(),
            "{{large_heap, false}} removes the option"
        );

        let gc_zero = Term::cons(Term::tuple(vec![atom("long_gc"), Term::int(0)]), nil());
        assert_eq!(
            render_opts(&canonicalize_system_monitor_opts(&gc_zero).unwrap()),
            vec!["{long_gc,1}"],
            "{{long_gc, 0}} clamps to 1"
        );
    }

    /// An unrecognised `system_monitor` option is `badarg`. Proved against OTP
    /// 29.0.5 (`system_monitor(Self, [bogus])` -> `error:badarg`).
    #[test]
    fn system_monitor_unknown_option_is_badarg() {
        let bad = Term::cons(atom("bogus"), nil());
        assert!(canonicalize_system_monitor_opts(&bad).is_err());
        // A non-boolean busy flag value is also badarg.
        let bad_bool = Term::cons(Term::tuple(vec![atom("busy_port"), Term::int(1)]), nil());
        assert!(canonicalize_system_monitor_opts(&bad_bool).is_err());
    }

    #[test]
    fn system_monitor_feature_bits_follow_canonical_options() {
        let guard = VmGuard::new();
        let pid = guard.pid(42);

        let busy_only = canonicalize_system_monitor_opts(&Term::cons(atom("busy_port"), nil()))
            .expect("busy_port canonicalizes");
        set_system_monitor(Some(pid.clone()), busy_only);

        let vm = trace_vm();
        assert!(system_monitor_busy_port_on(&vm));
        assert!(!system_monitor_busy_dist_port_on(&vm));
        assert!(!system_monitor_long_schedule_on(&vm));
        assert!(!system_monitor_long_msgq_on(&vm));
        assert!(!system_monitor_gc_on(&vm));

        let long_opts = Term::cons(
            Term::tuple(vec![atom("long_schedule"), Term::int(5)]),
            Term::cons(
                Term::tuple(vec![
                    atom("long_message_queue"),
                    Term::tuple(vec![Term::int(2), Term::int(5)]),
                ]),
                nil(),
            ),
        );
        let long_canon =
            canonicalize_system_monitor_opts(&long_opts).expect("long options canonicalize");
        set_system_monitor(Some(pid), long_canon);

        assert!(!system_monitor_busy_port_on(&vm));
        assert!(system_monitor_long_schedule_on(&vm));
        assert!(system_monitor_long_msgq_on(&vm));
        assert!(!system_monitor_gc_on(&vm));

        set_system_monitor(None, nil());
        assert!(!system_monitor_busy_port_on(&vm));
        assert!(!system_monitor_long_schedule_on(&vm));
        assert!(!system_monitor_long_msgq_on(&vm));
        assert!(!system_monitor_gc_on(&vm));
    }

    /// `system_profile` settings come back in OTP's FIXED order
    /// `[exclusive, scheduler, runnable_procs, runnable_ports]` and DROP the
    /// timestamp options from the read-back. Proved against OTP 29.0.5.
    #[test]
    fn system_profile_canonical_order_drops_timestamp() {
        // [runnable_procs, scheduler, runnable_ports, exclusive, timestamp]
        let input = Term::cons(
            atom("runnable_procs"),
            Term::cons(
                atom("scheduler"),
                Term::cons(
                    atom("runnable_ports"),
                    Term::cons(atom("exclusive"), Term::cons(atom("timestamp"), nil())),
                ),
            ),
        );
        let canon = canonicalize_system_profile_opts(&input).unwrap();
        assert_eq!(
            render_opts(&canon),
            vec!["exclusive", "scheduler", "runnable_procs", "runnable_ports"],
            "fixed order, timestamp dropped"
        );
    }

    /// An unrecognised `system_profile` option is `badarg`. Proved against OTP
    /// 29.0.5 (`system_profile(Self, [bogus])` -> `error:badarg`).
    #[test]
    fn system_profile_unknown_option_is_badarg() {
        let bad = Term::cons(atom("bogus_opt"), nil());
        assert!(canonicalize_system_profile_opts(&bad).is_err());
    }

    // ---------------------------------------------------------------------------
    // trace_pattern(send | 'receive', ...) + trace_info(send | 'receive',
    // match_spec)
    //
    // `send` and `'receive'` address the session's single message-event slot.
    // Setting or clearing it always matches exactly one entity, so the return
    // value is always 1 (`erl_bif_trace.c::stage_trace_event_pattern` returns a
    // literal `1`), and both slots start on with no match-spec
    // (`erl_bif_trace.c:139`), so a session that never set a pattern reads back
    // `{match_spec, true}`.
    //
    // Measured on the pinned OTP 29.0.5, fresh session:
    //   trace:info(S, send, match_spec)              -> {match_spec,true}
    //   trace:send(S, false, [])                     -> 1
    //   trace:info(S, send, match_spec)              -> {match_spec,false}
    //   trace:send(S, true, [])                      -> 1
    //   trace:info(S, send, match_spec)              -> {match_spec,true}
    //   trace:send(S, [{['_','_'],[],[]}], [])       -> 1
    //   trace:info(S, send, match_spec)
    //                                  -> {match_spec,[{['_','_'],[],[]}]}
    //   erlang:trace_pattern(send, restart, [])      -> badarg
    //   erlang:trace_pattern(send, pause, [])        -> badarg
    //   trace:send(S, false, [local | global | call_count]) -> badarg
    // ---------------------------------------------------------------------------

    /// The `match_spec` value out of `trace_info(send | 'receive',
    /// match_spec)`, panicking on any other shape.
    fn event_match_spec(event: &str) -> Term {
        let result = trace_info_body(None, &atom(event), &atom("match_spec"), SESSION_DEFAULT)
            .unwrap_or_else(|_| panic!("trace_info({event}, match_spec) must not error"));
        match result.view() {
            ReprView::Tuple(elems) if elems.len() == 2 => {
                assert!(
                    matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == "match_spec"),
                    "key must be match_spec, got {:?}",
                    elems[0]
                );
                elems[1].clone()
            }
            _ => panic!("expected a 2-tuple, got {result:?}"),
        }
    }

    /// Assert the `match_spec` read-back is the given atom.
    fn assert_event_match_spec_atom(event: &str, expected: &str) {
        let value = event_match_spec(event);
        assert!(
            matches!(value.view(), ReprView::Atom(a) if a.atom().as_str() == expected),
            "trace_info({event}, match_spec) must be {expected}, got {value:?}"
        );
    }

    /// Set an event pattern through the real BIF body, answering the count.
    fn set_event_pattern(event: &str, match_spec: Term) -> Result<i64, Exception> {
        let count = apply_trace_pattern_body(&atom(event), &match_spec, &nil(), SESSION_DEFAULT)?;
        match count.view() {
            ReprView::Int(n) => Ok(n),
            _ => panic!("trace_pattern({event}, _, []) must answer an integer, got {count:?}"),
        }
    }

    /// A session starts with both message-event slots on and unconditional, so
    /// the read-back is `{match_spec, true}` before any pattern is set.
    #[test]
    fn trace_info_event_match_spec_starts_true() {
        let _g = VmGuard::new();
        assert_event_match_spec_atom("send", "true");
        assert_event_match_spec_atom("receive", "true");
    }

    /// `trace_pattern(send, false, [])` answers 1 and turns the slot off.
    ///
    /// This is the exact call `trace_sessions:init_group/2` asserts on
    /// (`1 = trace:send(S, false, [])`) before every OTP trace-suite group.
    #[test]
    fn trace_pattern_send_false_answers_one_and_disables() {
        let _g = VmGuard::new();
        let count = set_event_pattern("send", atom("false")).expect("send pattern must not error");
        assert_eq!(count, 1, "trace_pattern(send, false, []) must answer 1");
        assert_event_match_spec_atom("send", "false");
        // Disabling `send` must not touch the `'receive'` slot.
        assert_event_match_spec_atom("receive", "true");
    }

    /// `trace_pattern('receive', false, [])` answers 1 and turns the slot off.
    #[test]
    fn trace_pattern_receive_false_answers_one_and_disables() {
        let _g = VmGuard::new();
        let count =
            set_event_pattern("receive", atom("false")).expect("receive pattern must not error");
        assert_eq!(
            count, 1,
            "trace_pattern('receive', false, []) must answer 1"
        );
        assert_event_match_spec_atom("receive", "false");
        assert_event_match_spec_atom("send", "true");
    }

    /// Re-enabling with `true` answers 1 and restores the unconditional slot.
    #[test]
    fn trace_pattern_event_true_answers_one_and_reenables() {
        let _g = VmGuard::new();
        for event in ["send", "receive"] {
            set_event_pattern(event, atom("false")).expect("disable must not error");
            assert_event_match_spec_atom(event, "false");
            let count = set_event_pattern(event, atom("true")).expect("enable must not error");
            assert_eq!(count, 1, "trace_pattern({event}, true, []) must answer 1");
            assert_event_match_spec_atom(event, "true");
        }
    }

    /// A match-spec list answers 1 and reads back verbatim, not as `true`.
    #[test]
    fn trace_pattern_event_match_spec_reads_back_verbatim() {
        let _g = VmGuard::new();
        // `[{['_','_'],[],[]}]` -- the send match-spec shape (`[To, Msg]`).
        let clause = Term::tuple(vec![list2(atom("_"), atom("_")), nil(), nil()]);
        let count =
            set_event_pattern("send", list1(clause)).expect("match-spec pattern must not error");
        assert_eq!(count, 1, "a match-spec send pattern must answer 1");
        let value = event_match_spec("send");
        match value.view() {
            ReprView::Cons(head, tail) => {
                assert!(
                    matches!(tail.view(), ReprView::Nil),
                    "read-back must be a one-clause list, got {value:?}"
                );
                assert!(
                    matches!(head.view(), ReprView::Tuple(e) if e.len() == 3),
                    "the clause must survive as a 3-tuple, got {head:?}"
                );
            }
            _ => panic!("read-back must be the match-spec list, got {value:?}"),
        }
    }

    /// `restart` and `pause` are call-breakpoint operations; the event slot
    /// rejects them (`on > ERTS_BREAK_SET` in OTP's `is_atom(MFA)` arm).
    #[test]
    fn trace_pattern_event_rejects_restart_and_pause() {
        let _g = VmGuard::new();
        for event in ["send", "receive"] {
            for op in ["restart", "pause"] {
                assert!(
                    set_event_pattern(event, atom(op)).is_err(),
                    "trace_pattern({event}, {op}, []) must be badarg"
                );
            }
        }
    }

    /// The scope and breakpoint options are rejected for the event slot.
    #[test]
    fn trace_pattern_event_rejects_scope_and_breakpoint_flags() {
        let _g = VmGuard::new();
        for flag in ["global", "local", "call_count", "call_time", "call_memory"] {
            let flags = list1(atom(flag));
            assert!(
                apply_trace_pattern_body(&atom("send"), &atom("false"), &flags, SESSION_DEFAULT)
                    .is_err(),
                "trace_pattern(send, false, [{flag}]) must be badarg"
            );
        }
    }
}
