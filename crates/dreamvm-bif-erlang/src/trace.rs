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
//! Runtime events capture heap-independent timestamps through
//! [`dreamvm_trace::message`]. The receiving process constructs each message
//! under its complete root inventory; port destinations receive ETF bytes.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::vm_registries::{
    SelectedSystemProfileConfig, SelectedSystemProfileTarget, SelectedSystemProfileTimestamp,
};

use dreamvm_bif_traits::{BifArgs, ExceptionSpec, NativeCall, NativeOutcome, TermRef};

use dreamvm_error::{
    YieldingBifContinuation, YieldingBifSeed, YieldingBifStart, YieldingBifStep, YieldingListCell,
    YieldingResumeContext, YieldingResumeFailure, YieldingRootId, YieldingRootSeed,
    YieldingTrace4Request, YieldingTrace4Settlement, YieldingTraceDestination,
};

use dreamvm_process::ProcessBifContext;

use dreamvm_process::{
    ResidentCallTraceRecipe, ResidentSendTraceOperation, ResidentSendTraceRecipe,
    ResidentSendTraceTarget, SelectedTraceDeliveredTarget,
};

use dreamvm_term::MagicPayload;
use dreamvm_term::Pid as DreamPid;

use dreamvm_term::RegionSetTermRef;

use dreamvm_trace::flags as trace_flags;
use dreamvm_trace::message::SystemMonitorSnapshot;

use dreamvm_trace::registry::{
    CallMemoryFrame, CallTimeFrame, MatchSpecValue, MetaPattern, MetaTracer, MfaKey, OnLoadPattern,
    ProfilePatternState, SESSION_DEFAULT, SessionMap, TraceRegistry, monotonic_micros,
};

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

/// Retire one selected session after its final magic-reference owner drops or
/// an explicit destroy succeeds. The registry entry is the only authority for
/// trace patterns, monitor limits, and the derived fast-path counters.
///
/// # Panics
///
/// Panics if its publication generation is exhausted.
pub fn retire_selected_trace_session_on(vm: &crate::vm_registries::VmRegistries, id: u64) -> bool {
    let mut sessions = trace_sessions_write(vm);
    let Some(registry) = retire_selected_trace_session_locked(vm, &mut sessions, id) else {
        return false;
    };
    drop(sessions);
    if let Err(incident) = registry.retire_selected_sources() {
        std::panic::resume_unwind(incident);
    }
    true
}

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
    if ordinary_patterns_active(&registry) {
        decrement_session_counter(&vm.sessions_with_patterns);
    }
    if meta_patterns_active(&registry) {
        decrement_session_counter(&vm.sessions_with_meta_patterns);
    }
    if profile_patterns_have_active(&registry.call_count_patterns) {
        decrement_session_counter(&vm.sessions_with_call_count);
    }
    if profile_patterns_have_installed(&registry.call_time_patterns) {
        decrement_session_counter(&vm.sessions_with_call_time);
    }
    if profile_patterns_have_installed(&registry.call_memory_patterns) {
        decrement_session_counter(&vm.sessions_with_call_memory);
    }
    if registry.on_load.is_on {
        decrement_session_counter(&vm.sessions_with_on_load);
    }
    vm.system_monitor_features.store(
        sessions.sessions.values().fold(0, |mask, session| {
            mask | system_monitor_snapshot_mask(&session.system_monitor)
        }),
        Ordering::Relaxed,
    );
    Some(registry)
}

/// Drain final-handle cleanup after leaving any term destructor or trace lock.
/// Each invocation is bounded so a process cannot monopolize a scheduler slot.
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

fn decrement_session_counter(counter: &AtomicU64) {
    let _ = counter.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |value| {
        Some(value.saturating_sub(1))
    });
}

#[derive(Clone)]
enum SelectedSessionArgument {
    Strong { id: u64, name: Atom, weak_id: u64 },
    Weak { name: Atom, weak_id: u64 },
}

enum SelectedMonitorSessionSpecifier {
    Legacy,
    Custom(SelectedSessionArgument),
}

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

fn selected_monitor_session_candidate(
    sessions: &SessionMap,
    specifier: &SelectedMonitorSessionSpecifier,
) -> Option<u64> {
    match specifier {
        SelectedMonitorSessionSpecifier::Legacy => Some(SESSION_DEFAULT),
        SelectedMonitorSessionSpecifier::Custom(SelectedSessionArgument::Strong {
            id,
            name,
            weak_id,
        }) => {
            let row = sessions.get(*id)?;
            (row.selected_weak_id == Some(*weak_id)
                && row.name.as_deref() == Some(name.as_str())
                && row.selected_session_handle.is_some())
            .then_some(*id)
        }
        SelectedMonitorSessionSpecifier::Custom(SelectedSessionArgument::Weak {
            name,
            weak_id,
        }) => sessions.selected_weak_session_candidate(name, *weak_id),
    }
}

type SelectedResolvedMonitorSession = (u64, Option<Arc<SelectedTraceSessionHandle>>);

fn selected_live_monitor_session(
    sessions: &SessionMap,
    specifier: SelectedMonitorSessionSpecifier,
) -> Option<SelectedResolvedMonitorSession> {
    let id = selected_monitor_session_candidate(sessions, &specifier)?;
    if matches!(specifier, SelectedMonitorSessionSpecifier::Legacy) {
        Some((id, None))
    } else {
        // Identity rejection is scalar and precedes acquisition. A successful
        // upgrade transfers the exact owner to the caller without a local drop.
        Some((id, Some(sessions.selected_session_handle(id)?)))
    }
}

fn selected_retained_monitor_session(
    call: &mut NativeCall<'_>,
    sessions: &SessionMap,
    specifier: SelectedMonitorSessionSpecifier,
) -> Result<Option<SelectedResolvedMonitorSession>, dreamvm_bif_traits::NativeCallBackendRejection>
{
    let Some(id) = selected_monitor_session_candidate(sessions, &specifier) else {
        return Ok(None);
    };
    if matches!(specifier, SelectedMonitorSessionSpecifier::Legacy) {
        return Ok(Some((id, None)));
    }
    call.prepare_trace_session_retirement()?;
    let mut resolved = None;
    call.retain_trace_session_handle_with(|| {
        let handle = sessions.selected_session_handle(id)?;
        resolved = Some((id, Some(Arc::clone(&handle))));
        Some(handle)
    })?;
    Ok(resolved)
}

fn selected_monitor_custody_error(
    error: dreamvm_bif_traits::NativeCallBackendRejection,
) -> ExceptionSpec {
    match error {
        dreamvm_bif_traits::NativeCallBackendRejection::Allocation => ExceptionSpec::SystemLimit,
        dreamvm_bif_traits::NativeCallBackendRejection::Invariant => ExceptionSpec::RustPanic,
    }
}

/// Resolve the exact live custom session named by either OTP handle form.
///
/// The returned strong owner freezes its lifetime until the selected caller
/// has reserved and published the operation, while the registry retains only
/// a weak association after the call releases it.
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

enum SelectedTraceSessionTracerSeed {
    Undefined,
    Pid(DreamPid),
    Port(dreamvm_term::Port),
    Module(Atom),
}

struct SelectedTraceSessionCreateSeed {
    vm: Arc<crate::vm_registries::VmRegistries>,
    identity: SelectedTraceSessionIdentity,
    reference: dreamvm_term::Ref,
    name: String,
    tracer: SelectedTraceSessionTracerSeed,
}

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
            transaction_admitted: false,
            module_qualified: false,
        }))
    }
}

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
    transaction_admitted: bool,
    module_qualified: bool,
}

impl YieldingBifContinuation for SelectedTraceSessionCreate {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        if !self.transaction_admitted {
            match context.admit_trace_transaction()? {
                dreamvm_error::YieldingTracerModuleQualification::Pending => {
                    return Ok(YieldingBifStep::Yielded { reductions: 1 });
                }
                dreamvm_error::YieldingTracerModuleQualification::Rejected => {
                    return selected_trace4_raise(context, SelectedTrace4Error::Badarg, 1);
                }
                dreamvm_error::YieldingTracerModuleQualification::Qualified => {
                    self.transaction_admitted = true
                }
            }
        }
        if !self.module_qualified {
            if let Some(module) = self.module.as_ref() {
                match context.qualify_tracer_module(module)? {
                    dreamvm_error::YieldingTracerModuleQualification::Pending => {
                        return Ok(YieldingBifStep::Yielded { reductions: 1 });
                    }
                    dreamvm_error::YieldingTracerModuleQualification::Rejected => {
                        return selected_trace4_raise(context, SelectedTrace4Error::Badarg, 1);
                    }
                    dreamvm_error::YieldingTracerModuleQualification::Qualified => {}
                }
            }
            self.module_qualified = true;
        }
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
        let publication = context.settle_trace_session_create(plan, &mut |publish_return| {
            let mut sessions = self
                .vm
                .trace
                .write()
                .map_err(|_| YieldingResumeFailure::BackendInvariant)?;
            if sessions.sessions.try_reserve(1).is_err() {
                return Err(YieldingResumeFailure::Allocation);
            }
            publish_return()?;
            let mut registry = TraceRegistry {
                name: self.name.take(),
                selected_session_handle: Some(Arc::downgrade(handle)),
                selected_weak_id: Some(self.identity.weak_id()),
                ..TraceRegistry::default()
            };
            if let SelectedSessionTracer::Pid(pid) = handle.tracer() {
                registry.session_tracer = Some(pid.clone());
            }
            sessions.sessions.insert(self.identity.id(), registry);
            handle.arm_after_publish();
            Ok(())
        });
        match publication {
            Ok(()) => {}
            Err(
                YieldingResumeFailure::Allocation
                | YieldingResumeFailure::Build
                | YieldingResumeFailure::RootInventory,
            ) => return Ok(YieldingBifStep::Yielded { reductions: 1 }),
            Err(error) => return Err(error),
        }
        self.handle.take();
        Ok(YieldingBifStep::Complete { reductions: 1 })
    }
}

/// Selected strong trace-session producer. The custom session is invisible
/// until the destination owns its OTP-shaped magic-reference return.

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
        // The rooted continuation qualifies module NIFs under the transaction
        // permission before detaching State or publishing a session.
        SelectedTraceSessionTracerSeed::Module(_) => true,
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
    let mut sessions = trace_sessions_write(&vm);
    let (id, name, weak_id, weak) = match argument {
        SelectedSessionArgument::Strong { id, name, weak_id } => (id, name, weak_id, false),
        SelectedSessionArgument::Weak { name, weak_id } => {
            let Some(id) = sessions.selected_weak_session_candidate(&name, weak_id) else {
                drop(sessions);
                return selected_monitor_raise(call, ExceptionSpec::BadOption);
            };
            (id, name, weak_id, true)
        }
    };
    let has_candidate_owner = sessions
        .sessions
        .get(&id)
        .is_some_and(|row| row.selected_session_handle.is_some());
    let mut active = false;
    let mut matching = true;
    if has_candidate_owner {
        if let Err(error) = call.prepare_trace_session_retirement() {
            drop(sessions);
            return selected_monitor_raise(
                call,
                match error {
                    dreamvm_bif_traits::NativeCallBackendRejection::Allocation => {
                        ExceptionSpec::SystemLimit
                    }
                    dreamvm_bif_traits::NativeCallBackendRejection::Invariant => {
                        ExceptionSpec::RustPanic
                    }
                },
            );
        }
        call.retain_trace_session_handle_with(|| {
            let handle = sessions.selected_session_handle(id);
            if let Some(handle) = handle.as_ref() {
                active = true;
                matching =
                    handle.identity().name() == &name && handle.identity().weak_id() == weak_id;
            }
            handle
        })
        .expect("prepared trace handle source seat unavailable");
    }
    if !matching || (weak && !active) {
        drop(sessions);
        return selected_monitor_raise(call, ExceptionSpec::BadOption);
    }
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
    if active {
        // Validate the original prepared source seat before the closure may
        // remove the row. Transfer then consumes that same row allocation-free.
        call.retain_trace_session_retirement_with(|| {
            retire_selected_trace_session_locked(&vm, &mut sessions, id)
        })
        .expect("prepared trace retirement source seat unavailable");
    }
    drop(sessions);
    outcome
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

fn trace_sessions_write(
    vm: &crate::vm_registries::VmRegistries,
) -> crate::vm_registries::TraceSessionWriteGuard<'_> {
    vm.trace_write()
}

fn trace_sessions_read(
    vm: &crate::vm_registries::VmRegistries,
) -> std::sync::RwLockReadGuard<'_, SessionMap> {
    vm.trace_read()
}

// ---------------------------------------------------------------------------
// Atom helpers
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Flag list parsing
// ---------------------------------------------------------------------------

/// One selected trace-pattern publication value.
#[doc(hidden)]
pub enum SelectedTracePatternPublication {
    /// Install an unconditional breakpoint.
    Enable,
    /// Install the exact immutable program compiled from the caller's source.
    Program(SelectedTraceMatchProgramRef),
    /// Install a narrow exclusion tombstone.
    Disable,
}

/// The requested operation on one existing call-count breakpoint class.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum SelectedCallCountOperation {
    /// Enable counting and reset covered accumulators.
    Enable,
    /// Remove covered counters without changing sibling functions.
    Disable,
    /// Keep installed counts readable without incrementing them.
    Pause,
    /// Resume installed counting with zeroed accumulators.
    Restart,
}

/// Ordinary call scope and optional profiling selected by one flag list.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)]
pub struct SelectedTraceCallPatternOptions {
    /// An explicit global flag, incompatible with breakpoint classes.
    pub global: bool,
    /// Install the ordinary local call surface alongside profiling.
    pub local: bool,
    /// Operate on the independent meta-call breakpoint class.
    pub meta: bool,
    /// Operate on the independent call-count breakpoint class.
    pub call_count: Option<SelectedCallCountOperation>,
    /// Operate on the independent call-time breakpoint class.
    pub call_time: Option<SelectedCallCountOperation>,
    /// Operate on the independent call-memory breakpoint class.
    pub call_memory: Option<SelectedCallCountOperation>,
}

/// A selected trace publication raced a newer registry generation.
#[doc(hidden)]
pub struct SelectedTracePatternPublicationConflict {
    /// Unpublished value returned intact to the caller.
    pub publication: SelectedTracePatternPublication,
    /// Current provider generation for an explicit retry.
    pub current_generation: u64,
    /// The custom session was destroyed before this publication.
    pub missing_session: bool,
    /// Required publication storage was refused before any mutation.
    pub storage_refused: bool,
}

/// Observe the current selected trace-pattern generation.
#[doc(hidden)]
#[inline]
#[must_use]
pub fn selected_trace_pattern_generation(vm: &crate::vm_registries::VmRegistries) -> u64 {
    vm.selected_trace_pattern_generation.load(Ordering::Acquire)
}

/// Failure before an original scalar silent action publishes its session row.
#[doc(hidden)]
pub enum SelectedSilentTraceFailure<E> {
    Storage,
    Generation,
    Publication,
    Caller(E),
}

/// Apply the original scalar silent action to its exact session association.
/// The caller commits its already-admitted result and PCB aggregate before
/// the same write guard publishes the prepared session row. No callback runs
/// on storage or generation refusal.
///
/// # Errors
/// Returns refusal before publication, or the original caller's commit error.
#[doc(hidden)]
pub fn apply_selected_silent<R, E>(
    vm: &crate::vm_registries::VmRegistries,
    session_id: u64,
    expected_generation: u64,
    pid: &DreamPid,
    value: bool,
    commit: impl FnOnce(Option<u32>) -> Result<R, E>,
) -> Result<(R, Option<u32>), SelectedSilentTraceFailure<E>> {
    use SelectedSilentTraceFailure as Failure;
    let mut sessions = trace_sessions_write(vm);
    if selected_trace_pattern_generation(vm) != expected_generation {
        return Err(Failure::Generation);
    }
    let reservation = sessions
        .reserve_selected_tracee(session_id, 0)
        .map_err(|failure| match failure {
            dreamvm_trace::registry::SelectedTraceePublicationRejection::Allocation => {
                Failure::Storage
            }
            _ => Failure::Generation,
        })?;
    let association = sessions
        .get(session_id)
        .and_then(|row| row.selected_tracees.get(pid))
        .map(|(_, association, _)| association);
    let Some(association) = association else {
        drop(sessions);
        return commit(None)
            .map(|result| (result, None))
            .map_err(Failure::Caller);
    };
    let prepared = sessions
        .prepare_selected_tracee_change(
            session_id,
            pid,
            value,
            dreamvm_trace::flags::TRACE_SILENT,
            Some(association),
            // Both names borrow this same immutable stored association.
            |old, proposed| Ok::<bool, ()>(std::ptr::eq(old, proposed)),
            |_, _| Err(()),
        )
        .map_err(|_| Failure::Publication)?;
    let aggregate = prepared.aggregate_process_flags;
    let result = match commit(Some(aggregate)) {
        Ok(result) => result,
        Err(failure) => {
            drop(sessions);
            drop(prepared);
            return Err(Failure::Caller(failure));
        }
    };
    let displaced = sessions
        .publish_selected_tracee(&reservation, pid.clone(), prepared.publication)
        .expect("the same write guard retains the reserved silent session");
    drop(sessions);
    drop(displaced);
    Ok((result, Some(aggregate)))
}

/// Read flags for the exact call program's session and current process.
#[doc(hidden)]
pub fn selected_session_process_flags(
    vm: &crate::vm_registries::VmRegistries,
    session_id: u64,
    pid: &DreamPid,
) -> Option<u32> {
    vm.trace
        .read()
        .unwrap()
        .get(session_id)
        .and_then(|registry| registry.selected_tracees.get(pid))
        .map(|(flags, _, _)| *flags)
}

/// Publish one selected call pattern against an explicit VM.
///
/// The caller must have decoded the subject and compiled any source under its
/// lexical scheduler authority. This lower provider retains only the exact
/// immutable program owner and portable MFA identity.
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

type SelectedTracePreparedKeys = (MfaKey, MfaKey, MfaKey, MfaKey, [MfaKey; 4]);

/// Call-local publication scratch retained across selected semantic-service turns.
///
/// Only canonical function rows from the caller's generation-qualified snapshot
/// are accepted. No registry lock or borrowed reader survives a preparation turn.
#[doc(hidden)]
#[derive(Default)]
pub struct SelectedTraceCallPatternPreparation {
    keys: Vec<SelectedTracePreparedKeys>,
}

/// Storage admission refusal during unpublished call-pattern preparation.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectedTracePatternPreparationRejection {
    /// Scratch storage could not be admitted; completed rows remain retained.
    Allocation,
}

impl SelectedTraceCallPatternPreparation {
    /// Prepare one charged work slice, preserving completed rows on refusal.
    ///
    /// One complete canonical row is the minimum progress unit. A slice stops
    /// after that row consumes its work budget, before starting another row.
    ///
    /// Returns whether all rows are ready. Allocation refusal leaves the next
    /// row unpublished and retryable; work is debited before each row admission.
    ///
    /// # Errors
    ///
    /// Returns [`SelectedTracePatternPreparationRejection::Allocation`] when
    /// row scratch cannot be reserved. Completed rows remain retained for retry.
    pub fn resume(
        &mut self,
        functions: &[(Atom, Atom, u32)],
        work_budget: usize,
        mut charge: impl FnMut(usize),
    ) -> Result<bool, SelectedTracePatternPreparationRejection> {
        fn key_for(module: &str, function: &str, arity: u32) -> Option<MfaKey> {
            let mut m = String::new();
            let mut f = String::new();
            m.try_reserve_exact(module.len()).ok()?;
            f.try_reserve_exact(function.len()).ok()?;
            m.push_str(module);
            f.push_str(function);
            Some(MfaKey {
                module: m,
                function: f,
                arity,
            })
        }
        let mut charged = 0usize;
        while self.keys.len() < functions.len() && charged < work_budget {
            let (m, f, a) = &functions[self.keys.len()];
            let storage = if self.keys.len() == self.keys.capacity() {
                self.keys
                    .len()
                    .saturating_add(1)
                    .saturating_mul(core::mem::size_of::<SelectedTracePreparedKeys>())
            } else {
                core::mem::size_of::<SelectedTracePreparedKeys>()
            };
            let work = storage.saturating_add(
                m.as_str()
                    .len()
                    .saturating_add(f.as_str().len())
                    .saturating_mul(8)
                    .saturating_add(32),
            );
            charge(work);
            charged = charged.saturating_add(work);
            self.keys
                .try_reserve(1)
                .map_err(|_| SelectedTracePatternPreparationRejection::Allocation)?;
            let (
                Some(count),
                Some(global),
                Some(local),
                Some(meta),
                Some(exact),
                Some(any_arity),
                Some(any_function),
                Some(any_module),
            ) = (
                key_for(m.as_str(), f.as_str(), *a),
                key_for(m.as_str(), f.as_str(), *a),
                key_for(m.as_str(), f.as_str(), *a),
                key_for(m.as_str(), f.as_str(), *a),
                key_for(m.as_str(), f.as_str(), *a),
                key_for(m.as_str(), f.as_str(), u32::MAX),
                key_for(m.as_str(), "$all$", u32::MAX),
                key_for("$all$", "$all$", u32::MAX),
            )
            else {
                return Err(SelectedTracePatternPreparationRejection::Allocation);
            };
            self.keys.push((
                count,
                global,
                local,
                meta,
                [exact, any_arity, any_function, any_module],
            ));
        }
        Ok(self.keys.len() == functions.len())
    }
}

/// Publish the deferred call pattern for modules that become current later.
/// OTP's breakpoint/global merge leaves existing sibling classes intact.
#[doc(hidden)]
pub fn publish_selected_on_load_pattern_if_generation(
    vm: &crate::vm_registries::VmRegistries,
    expected_generation: u64,
    session_id: u64,
    selection: (SelectedTraceCallPatternOptions, Option<&MetaTracer>),
    publication: SelectedTracePatternPublication,
) -> Result<(u64, SelectedOnLoadTraceRetirement), SelectedTracePatternPublicationConflict> {
    let (options, meta_tracer) = selection;
    assert!(
        !options.meta || meta_tracer.is_some(),
        "meta publication retains its selected tracer"
    );
    let mut sessions = vm.trace_write();
    let generation = vm.selected_trace_pattern_generation.load(Ordering::Relaxed);
    let missing_session = session_id != SESSION_DEFAULT && sessions.get(session_id).is_none();
    if missing_session || generation != expected_generation {
        return Err(SelectedTracePatternPublicationConflict {
            publication,
            current_generation: generation,
            missing_session,
            storage_refused: false,
        });
    }
    if !sessions.sessions.contains_key(&session_id) && sessions.sessions.try_reserve(1).is_err() {
        return Err(SelectedTracePatternPublicationConflict {
            publication,
            current_generation: generation,
            missing_session: false,
            storage_refused: true,
        });
    }
    let registry = sessions.get_or_default_mut(session_id);
    let previous = registry.on_load.is_on;
    let breakpoint = options.local
        || options.meta
        || options.call_count.is_some()
        || options.call_time.is_some()
        || options.call_memory.is_some();
    let on = !matches!(publication, SelectedTracePatternPublication::Disable);
    let enable_count = matches!(options.call_count, Some(SelectedCallCountOperation::Enable));
    let enable_time = matches!(options.call_time, Some(SelectedCallCountOperation::Enable));
    let enable_memory = matches!(
        options.call_memory,
        Some(SelectedCallCountOperation::Enable)
    );
    let mut retired_match = None;
    let mut retired_meta = None;
    let mut retired_tracer = None;
    if options.local || !breakpoint {
        retired_match = registry.on_load.match_spec.take();
        if let SelectedTracePatternPublication::Program(program) = &publication {
            registry.on_load.match_spec = Some(program.clone());
        }
    }
    if options.meta {
        retired_meta = registry.on_load.meta_match_spec.take();
        retired_tracer = registry.on_load.meta_tracer.take();
        if let SelectedTracePatternPublication::Program(program) = &publication {
            registry.on_load.meta_match_spec = Some(program.clone());
        }
        registry.on_load.meta_tracer = meta_tracer.cloned();
    } else if !breakpoint {
        retired_meta = registry.on_load.meta_match_spec.take();
        retired_tracer = registry.on_load.meta_tracer.take();
    }
    let pattern = &mut registry.on_load;
    match (pattern.breakpoint, breakpoint) {
        (true, true) if on => {
            pattern.local |= options.local;
            pattern.meta |= options.meta;
            pattern.call_count |= enable_count;
            pattern.call_time |= enable_time;
            pattern.call_memory |= enable_memory;
        }
        (true, true) => {
            pattern.local &= !options.local;
            pattern.meta &= !options.meta;
            pattern.call_count &= options.call_count.is_none();
            pattern.call_time &= options.call_time.is_none();
            pattern.call_memory &= options.call_memory.is_none();
            pattern.breakpoint = pattern.local
                || pattern.meta
                || pattern.call_count
                || pattern.call_time
                || pattern.call_memory;
            if !pattern.breakpoint {
                pattern.is_on = false;
            }
        }
        (false, false) => pattern.is_on = on,
        (true, false) if on => {
            pattern.breakpoint = false;
            pattern.local = false;
            pattern.meta = false;
            pattern.call_count = false;
            pattern.call_time = false;
            pattern.call_memory = false;
            pattern.is_on = true;
        }
        (false, true) if on => {
            pattern.local = options.local;
            pattern.call_count = enable_count;
            pattern.meta = options.meta;
            pattern.call_time = enable_time;
            pattern.call_memory = enable_memory;
            pattern.breakpoint = pattern.local
                || pattern.meta
                || pattern.call_count
                || pattern.call_time
                || pattern.call_memory;
            pattern.is_on = pattern.breakpoint;
        }
        _ => {}
    }
    match (previous, pattern.is_on) {
        (false, true) => {
            vm.sessions_with_on_load.fetch_add(1, Ordering::Relaxed);
        }
        (true, false) => decrement_session_counter(&vm.sessions_with_on_load),
        _ => {}
    }
    let next = generation
        .checked_add(1)
        .expect("selected trace-pattern generation exhausted");
    vm.selected_trace_pattern_generation
        .store(next, Ordering::Release);
    drop(sessions);
    // The interpreter moves displaced source owners to its existing slot's
    // guard-free retirement phase before executing another instruction.
    let accepted_program = match publication {
        SelectedTracePatternPublication::Program(program) => Some(program),
        SelectedTracePatternPublication::Enable | SelectedTracePatternPublication::Disable => None,
    };
    Ok((
        next,
        SelectedOnLoadTraceRetirement {
            retired_match,
            retired_meta,
            retired_tracer,
            accepted_program,
            accepted_tracer: meta_tracer.cloned(),
            retired_patterns: Vec::new(),
            retired_meta_patterns: Vec::new(),
        },
    ))
}

/// Detached sources displaced by one committed deferred-pattern update.
/// This owner contains no resident execution words.
#[doc(hidden)]
pub struct SelectedOnLoadTraceRetirement {
    retired_match: Option<SelectedTraceMatchProgramRef>,
    retired_meta: Option<SelectedTraceMatchProgramRef>,
    retired_tracer: Option<MetaTracer>,
    accepted_program: Option<SelectedTraceMatchProgramRef>,
    accepted_tracer: Option<MetaTracer>,
    retired_patterns: Vec<MatchSpecValue>,
    retired_meta_patterns: Vec<MetaPattern>,
}

impl SelectedOnLoadTraceRetirement {
    /// Withdraw an unpublished program to the existing guard-free cleanup phase.
    pub fn unpublished(publication: SelectedTracePatternPublication) -> Option<Self> {
        let SelectedTracePatternPublication::Program(program) = publication else {
            return None;
        };
        Some(Self {
            retired_match: None,
            retired_meta: None,
            retired_tracer: None,
            accepted_program: Some(program),
            accepted_tracer: None,
            retired_patterns: Vec::new(),
            retired_meta_patterns: Vec::new(),
        })
    }
    /// Whether the publication displaced any source owner.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.retired_match.is_none()
            && self.retired_meta.is_none()
            && self.retired_tracer.is_none()
            && self.accepted_program.is_none()
            && self.accepted_tracer.is_none()
            && self.retired_patterns.is_empty()
            && self.retired_meta_patterns.is_empty()
    }

    /// Retire each source outside the running lease, retaining the first panic.
    ///
    /// # Errors
    /// Returns the first cleanup panic after attempting every retained owner.
    pub fn retire(self) -> std::thread::Result<()> {
        fn fold(
            first: &mut Option<Box<dyn std::any::Any + Send>>,
            result: std::thread::Result<()>,
        ) {
            if let Err(incident) = result {
                if first.is_none() {
                    *first = Some(incident);
                } else if let Err(replacement) =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(incident)))
                {
                    std::mem::forget(replacement);
                }
            }
        }
        let mut first = None;
        fold(
            &mut first,
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(self.retired_match))),
        );
        fold(
            &mut first,
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(self.retired_meta))),
        );
        fold(
            &mut first,
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(self.retired_tracer))),
        );
        fold(
            &mut first,
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(self.accepted_program))),
        );
        fold(
            &mut first,
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(self.accepted_tracer))),
        );
        for value in self.retired_patterns {
            fold(
                &mut first,
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(value))),
            );
        }
        for pattern in self.retired_meta_patterns {
            fold(
                &mut first,
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(pattern.match_spec))),
            );
            fold(
                &mut first,
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(pattern.tracer))),
            );
        }
        first.map_or(Ok(()), Err)
    }
}

struct SelectedModuleReplay {
    module: Atom,
    meta: Vec<(MfaKey, MetaPattern)>,
    global: Vec<(MfaKey, MatchSpecValue)>,
    local: Vec<(MfaKey, MatchSpecValue)>,
    count: Vec<(MfaKey, ProfilePatternState)>,
    time: Vec<(MfaKey, ProfilePatternState)>,
    memory: Vec<(MfaKey, ProfilePatternState)>,
}

/// Allocation-complete breakpoint retirement and deferred code-publication replay.
///
/// An on-load admission supplies empty callable snapshots to retire the prior
/// generation without replaying deferred patterns before the hook succeeds.
#[doc(hidden)]
pub struct PreparedSelectedModuleTracePublication<'a> {
    vm: &'a crate::vm_registries::VmRegistries,
    next_generation: u64,
    replays: Vec<(u64, Vec<SelectedModuleReplay>)>,
    retired: Vec<MatchSpecValue>,
    retired_meta: Vec<MetaPattern>,
    // Field order keeps the canonical deferred source locked while aborted
    // replay clones drop. No clone can become its program's final owner.
    sessions: crate::vm_registries::TraceSessionWriteGuard<'a>,
}

/// Displaced source owners, retired after code and trace publication guards.
#[doc(hidden)]
pub struct SelectedModuleTraceRetirement {
    programs: Vec<MatchSpecValue>,
    meta: Vec<MetaPattern>,
}

impl PreparedSelectedModuleTracePublication<'_> {
    /// Commit admitted rows without allocation, then release the trace guard.
    ///
    /// # Panics
    /// Panics if an admitted session disappears while its write guard is held,
    /// or if the supplied dispatch publication callback panics.
    pub fn commit(mut self, publish_dispatch: impl FnOnce()) -> SelectedModuleTraceRetirement {
        for (id, modules) in self.replays.drain(..) {
            let registry = self
                .sessions
                .sessions
                .get_mut(&id)
                .expect("prepared session remains locked");
            let before = ordinary_patterns_active(registry);
            let meta_before = meta_patterns_active(registry);
            let count_before = profile_patterns_have_active(&registry.call_count_patterns);
            let time_before = profile_patterns_have_installed(&registry.call_time_patterns);
            let memory_before = profile_patterns_have_installed(&registry.call_memory_patterns);
            for replay in modules {
                let name = replay.module.as_str();
                let retired = &mut self.retired;
                registry.patterns.retain(|key, value| {
                    if key.module != name {
                        return true;
                    }
                    retired.push(std::mem::replace(value, MatchSpecValue::Disable));
                    false
                });
                registry.local_patterns.retain(|key, value| {
                    if key.module != name {
                        return true;
                    }
                    retired.push(std::mem::replace(value, MatchSpecValue::Disable));
                    false
                });
                registry.meta_patterns.retain(|key, value| {
                    if key.module != name {
                        return true;
                    }
                    self.retired_meta.push(std::mem::replace(
                        value,
                        MetaPattern {
                            revision: self.next_generation,
                            match_spec: MatchSpecValue::Disable,
                            tracer: MetaTracer::Removed,
                        },
                    ));
                    false
                });
                registry.meta_patterns.extend(replay.meta);
                registry.call_count_patterns.retain(|k, _| k.module != name);
                registry.call_counts.retain(|k, _| k.module != name);
                registry.call_time_patterns.retain(|k, _| k.module != name);
                registry.call_times.retain(|k, _| k.module != name);
                registry
                    .call_time_cursors
                    .retain(|_, frame| frame.mfa.module != name);
                registry.patterns.extend(replay.global);
                registry.local_patterns.extend(replay.local);
                registry.call_count_patterns.extend(replay.count);
                registry.call_time_patterns.extend(replay.time);
                registry
                    .call_memory_patterns
                    .retain(|k, _| k.module != name);
                registry.call_memories.retain(|k, _| k.module != name);
                registry
                    .call_memory_cursors
                    .retain(|_, frame| frame.mfa.module != name);
                registry.call_memory_patterns.extend(replay.memory);
            }
            for (before, after, gate) in [
                (
                    before,
                    ordinary_patterns_active(registry),
                    &self.vm.sessions_with_patterns,
                ),
                (
                    meta_before,
                    meta_patterns_active(registry),
                    &self.vm.sessions_with_meta_patterns,
                ),
                (
                    count_before,
                    profile_patterns_have_active(&registry.call_count_patterns),
                    &self.vm.sessions_with_call_count,
                ),
                (
                    time_before,
                    profile_patterns_have_installed(&registry.call_time_patterns),
                    &self.vm.sessions_with_call_time,
                ),
                (
                    memory_before,
                    profile_patterns_have_installed(&registry.call_memory_patterns),
                    &self.vm.sessions_with_call_memory,
                ),
            ] {
                match (before, after) {
                    (false, true) => {
                        gate.fetch_add(1, Ordering::Relaxed);
                    }
                    (true, false) => decrement_session_counter(gate),
                    _ => {}
                }
            }
        }
        self.vm
            .selected_trace_pattern_generation
            .store(self.next_generation, Ordering::Release);
        // Keep readers excluded until the already-prepared dispatch snapshot
        // is visible, including readers that first observe a new fast gate.
        publish_dispatch();
        let programs = std::mem::take(&mut self.retired);
        let meta = std::mem::take(&mut self.retired_meta);
        drop(self);
        SelectedModuleTraceRetirement { programs, meta }
    }
}

impl SelectedModuleTraceRetirement {
    /// Retire each displaced program independently, retaining the first panic.
    ///
    /// # Errors
    /// Returns the first cleanup panic after attempting every displaced owner.
    pub fn retire(self) -> std::thread::Result<()> {
        let mut first = None;
        for value in self.programs {
            if let Err(incident) =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(value)))
            {
                if first.is_none() {
                    first = Some(incident);
                } else if let Err(replacement) =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(incident)))
                {
                    std::mem::forget(replacement);
                }
            }
        }
        for pattern in self.meta {
            // The source and tracer may each be their final resource owner.
            // Retire them independently after both publication guards leave.
            for result in [
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(pattern.match_spec))),
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(pattern.tracer))),
            ] {
                if let Err(incident) = result {
                    if first.is_none() {
                        first = Some(incident);
                    } else if let Err(replacement) =
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(incident)))
                    {
                        std::mem::forget(replacement);
                    }
                }
            }
        }
        first.map_or(Ok(()), Err)
    }
}

/// Reserve exact deferred rows before the joined callable publication.
/// Only successful current owners enter this cohort, including successful hooks.
#[doc(hidden)]
#[allow(clippy::type_complexity)] // One callable snapshot carries names, functions, and exports.
pub fn prepare_selected_module_trace_publication<'a>(
    vm: &'a crate::vm_registries::VmRegistries,
    modules: &[(Atom, Vec<(Atom, u32)>, Vec<(Atom, u32)>)],
) -> Result<PreparedSelectedModuleTracePublication<'a>, std::collections::TryReserveError> {
    fn key(
        module: &str,
        function: &str,
        arity: u32,
    ) -> Result<MfaKey, std::collections::TryReserveError> {
        let mut m = String::new();
        m.try_reserve_exact(module.len())?;
        m.push_str(module);
        let mut f = String::new();
        f.try_reserve_exact(function.len())?;
        f.push_str(function);
        Ok(MfaKey {
            module: m,
            function: f,
            arity,
        })
    }
    let mut sessions = vm.trace_write();
    // Admit generation space before any row can be displaced. The retained
    // trace guard keeps this exact successor current through commit.
    let next_generation = vm
        .selected_trace_pattern_generation
        .load(Ordering::Relaxed)
        .checked_add(1)
        .expect("selected trace-pattern generation exhausted");
    let mut replays = Vec::new();
    replays.try_reserve_exact(sessions.sessions.len())?;
    let retired_capacity = sessions.sessions.values().fold(0usize, |total, registry| {
        total
            .saturating_add(registry.patterns.len())
            .saturating_add(registry.local_patterns.len())
    });
    let mut retired_meta = Vec::new();
    retired_meta.try_reserve_exact(
        sessions.sessions.values().fold(0usize, |total, registry| {
            total.saturating_add(registry.meta_patterns.len())
        }),
    )?;
    let mut retired = Vec::new();
    let mut retired_capacity = retired_capacity;
    retired.try_reserve_exact(retired_capacity)?;
    for (id, registry) in &mut sessions.sessions {
        let mut rows = Vec::new();
        rows.try_reserve_exact(modules.len())?;
        let mut global_capacity = 0usize;
        let mut local_capacity = 0usize;
        let mut count_capacity = 0usize;
        let mut time_capacity = 0usize;
        let mut memory_capacity = 0usize;
        let mut meta_capacity = 0usize;
        for (module, functions, exports) in modules {
            let m = module.as_str();
            let pattern = &registry.on_load;
            let mut meta = Vec::new();
            meta.try_reserve_exact(if pattern.is_on && pattern.meta {
                functions.len()
            } else {
                0
            })?;
            let mut global = Vec::new();
            global.try_reserve_exact(if pattern.is_on {
                functions.len().saturating_add(1)
            } else {
                1
            })?;
            let mut local = Vec::new();
            local.try_reserve_exact(if pattern.is_on && pattern.local {
                functions.len().saturating_add(1)
            } else {
                1
            })?;
            let mut count = Vec::new();
            count.try_reserve_exact(if pattern.is_on && pattern.call_count {
                functions.len()
            } else {
                0
            })?;
            let mut time = Vec::new();
            time.try_reserve_exact(if pattern.is_on && pattern.call_time {
                functions.len()
            } else {
                0
            })?;
            let mut memory = Vec::new();
            memory.try_reserve_exact(if pattern.is_on && pattern.call_memory {
                functions.len()
            } else {
                0
            })?;
            if registry
                .patterns
                .iter()
                .any(|(k, v)| k.module == "$all$" && !matches!(v, MatchSpecValue::Disable))
            {
                global.push((key(m, "$all$", u32::MAX)?, MatchSpecValue::Disable));
            }
            if registry
                .local_patterns
                .iter()
                .any(|(k, v)| k.module == "$all$" && !matches!(v, MatchSpecValue::Disable))
            {
                local.push((key(m, "$all$", u32::MAX)?, MatchSpecValue::Disable));
            }
            if pattern.is_on {
                for (f, a) in functions {
                    if pattern.local
                        || (!pattern.breakpoint
                            && exports
                                .iter()
                                .any(|(export, arity)| export == f && arity == a))
                    {
                        let value = pattern
                            .match_spec
                            .as_ref()
                            .map_or(MatchSpecValue::Enable, |p| {
                                MatchSpecValue::MatchSpec(p.clone())
                            });
                        if pattern.local {
                            local.push((key(m, f.as_str(), *a)?, value));
                        } else {
                            global.push((key(m, f.as_str(), *a)?, value));
                        }
                    }
                    if pattern.breakpoint {
                        global.push((key(m, f.as_str(), *a)?, MatchSpecValue::Disable));
                    }
                    if pattern.meta
                        && let Some(tracer) = &pattern.meta_tracer
                    {
                        let key = key(m, f.as_str(), *a)?;
                        meta.push((
                            key,
                            MetaPattern {
                                revision: next_generation,
                                match_spec: pattern
                                    .meta_match_spec
                                    .as_ref()
                                    .map_or(MatchSpecValue::Enable, |program| {
                                        MatchSpecValue::MatchSpec(program.clone())
                                    }),
                                tracer: tracer.clone(),
                            },
                        ));
                    }
                    if pattern.call_count {
                        count.push((key(m, f.as_str(), *a)?, ProfilePatternState::Active));
                    }
                    if pattern.call_time {
                        time.push((key(m, f.as_str(), *a)?, ProfilePatternState::Active));
                    }
                    if pattern.call_memory {
                        memory.push((key(m, f.as_str(), *a)?, ProfilePatternState::Active));
                    }
                }
            }
            meta_capacity = meta_capacity.saturating_add(meta.len());
            global_capacity = global_capacity.saturating_add(global.len());
            local_capacity = local_capacity.saturating_add(local.len());
            count_capacity = count_capacity.saturating_add(count.len());
            time_capacity = time_capacity.saturating_add(time.len());
            memory_capacity = memory_capacity.saturating_add(memory.len());
            rows.push(SelectedModuleReplay {
                module: module.clone(),
                meta,
                global,
                local,
                count,
                time,
                memory,
            });
        }
        retired_capacity = retired_capacity
            .saturating_add(global_capacity)
            .saturating_add(local_capacity);
        retired.try_reserve_exact(retired_capacity)?;
        registry.meta_patterns.try_reserve(meta_capacity)?;
        registry.patterns.try_reserve(global_capacity)?;
        registry.local_patterns.try_reserve(local_capacity)?;
        registry.call_count_patterns.try_reserve(count_capacity)?;
        registry.call_time_patterns.try_reserve(time_capacity)?;
        registry.call_memory_patterns.try_reserve(memory_capacity)?;
        replays.push((*id, rows));
    }
    Ok(PreparedSelectedModuleTracePublication {
        vm,
        next_generation,
        replays,
        retired,
        retired_meta,
        sessions,
    })
}

/// Publish ordinary call and count state for one qualified function snapshot.
///
/// The caller retains the canonical rows selected at `expected_generation`.
/// All storage admission precedes mutation; the registry, derived call gates,
/// and generation become visible under the same write lock.
#[doc(hidden)]
pub fn publish_selected_call_pattern_options_if_generation(
    vm: &crate::vm_registries::VmRegistries,
    expected_generation: u64,
    session_id: u64,
    selection: (MfaKey, SelectedTraceCallPatternOptions, Option<&MetaTracer>),
    preparation: &mut SelectedTraceCallPatternPreparation,
    publication: SelectedTracePatternPublication,
    mut charge: impl FnMut(usize),
) -> Result<(u64, SelectedOnLoadTraceRetirement), SelectedTracePatternPublicationConflict> {
    let (key, options, meta_tracer) = selection;
    assert!(
        !options.meta || meta_tracer.is_some(),
        "meta publication retains its selected tracer"
    );
    charge(
        preparation
            .keys
            .len()
            .saturating_mul(5)
            .saturating_add(1)
            .saturating_mul(core::mem::size_of::<MatchSpecValue>())
            .saturating_add(
                preparation
                    .keys
                    .len()
                    .saturating_mul(core::mem::size_of::<MetaPattern>()),
            ),
    );
    let mut retired_patterns = Vec::new();
    let mut retired_meta_patterns = Vec::new();
    if retired_patterns
        .try_reserve_exact(preparation.keys.len().saturating_mul(5).saturating_add(1))
        .is_err()
        || retired_meta_patterns
            .try_reserve_exact(preparation.keys.len())
            .is_err()
    {
        return Err(SelectedTracePatternPublicationConflict {
            publication,
            current_generation: expected_generation,
            missing_session: false,
            storage_refused: true,
        });
    }
    let function_count = preparation.keys.len();
    fn state<'patterns, T>(
        patterns: &'patterns std::collections::HashMap<MfaKey, T>,
        covering: &[MfaKey; 4],
    ) -> Option<&'patterns T> {
        covering.iter().find_map(|key| patterns.get(key))
    }
    let mut sessions = vm.trace_write();
    let current_generation = vm.selected_trace_pattern_generation.load(Ordering::Relaxed);
    let missing_session = session_id != SESSION_DEFAULT && sessions.get(session_id).is_none();
    if missing_session || current_generation != expected_generation {
        return Err(SelectedTracePatternPublicationConflict {
            publication,
            current_generation,
            missing_session,
            storage_refused: false,
        });
    }
    let next = current_generation
        .checked_add(1)
        .expect("selected trace-pattern generation exhausted");
    let registry = sessions.get_or_default_mut(session_id);
    charge(function_count.saturating_mul(2));
    if registry.meta_patterns.try_reserve(function_count).is_err()
        || registry.patterns.try_reserve(function_count + 1).is_err()
        || registry
            .local_patterns
            .try_reserve(function_count + 1)
            .is_err()
        || registry
            .call_count_patterns
            .try_reserve(function_count)
            .is_err()
        || registry
            .call_time_patterns
            .try_reserve(function_count)
            .is_err()
        || registry
            .call_memory_patterns
            .try_reserve(function_count)
            .is_err()
    {
        return Err(SelectedTracePatternPublicationConflict {
            publication,
            current_generation,
            missing_session: false,
            storage_refused: true,
        });
    }
    let was_calls = ordinary_patterns_active(registry);
    let was_meta = meta_patterns_active(registry);
    let was_count = profile_patterns_have_active(&registry.call_count_patterns);
    let was_time = profile_patterns_have_installed(&registry.call_time_patterns);
    let was_memory = profile_patterns_have_installed(&registry.call_memory_patterns);
    let enabling = !matches!(&publication, SelectedTracePatternPublication::Disable);
    let ordinary = options.local
        || (!options.meta
            && options.call_count.is_none()
            && options.call_time.is_none()
            && options.call_memory.is_none());
    let value = match &publication {
        SelectedTracePatternPublication::Enable => MatchSpecValue::Enable,
        SelectedTracePatternPublication::Disable => MatchSpecValue::Disable,
        SelectedTracePatternPublication::Program(program) => {
            MatchSpecValue::MatchSpec(program.clone())
        }
    };
    if ordinary {
        let previous = if options.local {
            registry.local_patterns.insert(key, value.clone())
        } else {
            registry.patterns.insert(key, value.clone())
        };
        retired_patterns.extend(previous);
    }
    for (count_key, global_key, local_key, meta_key, covering) in
        core::mem::take(&mut preparation.keys)
    {
        // OTP updates every matched function, including exact rows beneath a
        // wildcard. A broad row alone cannot replace earlier exact overrides.
        if ordinary {
            let patterns = if options.local {
                &mut registry.local_patterns
            } else {
                &mut registry.patterns
            };
            let exact = if options.local {
                &local_key
            } else {
                &global_key
            };
            retired_patterns.extend(patterns.insert(exact.clone(), value.clone()));
        }
        // Every nonzero breakpoint operation clears export tracing, even
        // pause/restart of a class with no existing function breakpoint.
        if enabling
            && (options.local
                || options.meta
                || options.call_count.is_some()
                || options.call_time.is_some()
                || options.call_memory.is_some())
        {
            retired_patterns.extend(
                registry
                    .patterns
                    .insert(global_key.clone(), MatchSpecValue::Disable),
            );
        }
        if !options.local
            && !options.meta
            && options.call_count.is_none()
            && options.call_time.is_none()
            && options.call_memory.is_none()
            && enabling
        {
            retired_patterns.extend(
                registry
                    .local_patterns
                    .insert(local_key, MatchSpecValue::Disable),
            );
            retired_meta_patterns.extend(registry.meta_patterns.remove(&meta_key));
            registry.call_times.remove(&count_key);
            registry
                .call_time_cursors
                .retain(|_, frame| frame.mfa != count_key);
            registry
                .call_time_patterns
                .insert(count_key.clone(), ProfilePatternState::Disabled);
            registry.call_counts.remove(&count_key);
            registry
                .call_count_patterns
                .insert(count_key.clone(), ProfilePatternState::Disabled);
            registry.call_memories.remove(&count_key);
            registry
                .call_memory_cursors
                .retain(|_, frame| frame.mfa != count_key);
            registry
                .call_memory_patterns
                .insert(count_key, ProfilePatternState::Disabled);
            continue;
        }
        if options.meta {
            if enabling {
                retired_meta_patterns.extend(registry.meta_patterns.insert(
                    meta_key,
                    MetaPattern {
                        revision: next,
                        match_spec: value.clone(),
                        tracer: meta_tracer.expect("selected meta tracer").clone(),
                    },
                ));
                retired_patterns
                    .extend(registry.patterns.insert(local_key, MatchSpecValue::Disable));
            } else {
                retired_meta_patterns.extend(registry.meta_patterns.remove(&meta_key));
            }
        }
        if let Some(operation) = options.call_count {
            let previous = state(&registry.call_count_patterns, &covering).copied();
            let installed = matches!(
                previous,
                Some(ProfilePatternState::Active | ProfilePatternState::Paused)
            );
            let shared_breakpoint = installed
                || state(&registry.local_patterns, &covering)
                    .is_some_and(|value| !matches!(value, MatchSpecValue::Disable))
                || state(&registry.meta_patterns, &covering)
                    .is_some_and(|value| !matches!(value.match_spec, MatchSpecValue::Disable))
                || state(&registry.call_time_patterns, &covering)
                    .is_some_and(|value| !matches!(value, ProfilePatternState::Disabled))
                || state(&registry.call_memory_patterns, &covering)
                    .is_some_and(|value| !matches!(value, ProfilePatternState::Disabled));
            let next = match operation {
                SelectedCallCountOperation::Disable => ProfilePatternState::Disabled,
                SelectedCallCountOperation::Pause if installed => ProfilePatternState::Paused,
                SelectedCallCountOperation::Pause | SelectedCallCountOperation::Restart
                    if !shared_breakpoint =>
                {
                    continue;
                }
                _ => ProfilePatternState::Active,
            };
            if !matches!(operation, SelectedCallCountOperation::Pause) || !installed {
                registry.call_counts.remove(&count_key);
            }
            registry.call_count_patterns.insert(count_key.clone(), next);
        }
        if let Some(operation) = options.call_time {
            let previous = state(&registry.call_time_patterns, &covering).copied();
            let installed = matches!(
                previous,
                Some(ProfilePatternState::Active | ProfilePatternState::Paused)
            );
            let shared_breakpoint = installed
                || state(&registry.local_patterns, &covering)
                    .is_some_and(|v| !matches!(v, MatchSpecValue::Disable))
                || state(&registry.call_count_patterns, &covering)
                    .is_some_and(|v| !matches!(v, ProfilePatternState::Disabled))
                || state(&registry.meta_patterns, &covering)
                    .is_some_and(|v| !matches!(v.match_spec, MatchSpecValue::Disable))
                || state(&registry.call_memory_patterns, &covering)
                    .is_some_and(|v| !matches!(v, ProfilePatternState::Disabled));
            let next = match operation {
                SelectedCallCountOperation::Disable => ProfilePatternState::Disabled,
                SelectedCallCountOperation::Pause if installed => ProfilePatternState::Paused,
                SelectedCallCountOperation::Pause | SelectedCallCountOperation::Restart
                    if !shared_breakpoint =>
                {
                    continue;
                }
                _ => ProfilePatternState::Active,
            };
            if !matches!(operation, SelectedCallCountOperation::Pause) || !installed {
                registry.call_times.remove(&count_key);
                registry
                    .call_time_cursors
                    .retain(|_, frame| frame.mfa != count_key);
            }
            registry.call_time_patterns.insert(count_key.clone(), next);
        }
        if let Some(operation) = options.call_memory {
            let previous = state(&registry.call_memory_patterns, &covering).copied();
            let installed = matches!(
                previous,
                Some(ProfilePatternState::Active | ProfilePatternState::Paused)
            );
            let shared_breakpoint = installed
                || state(&registry.local_patterns, &covering)
                    .is_some_and(|v| !matches!(v, MatchSpecValue::Disable))
                || state(&registry.call_count_patterns, &covering)
                    .is_some_and(|v| !matches!(v, ProfilePatternState::Disabled))
                || state(&registry.meta_patterns, &covering)
                    .is_some_and(|v| !matches!(v.match_spec, MatchSpecValue::Disable))
                || state(&registry.call_time_patterns, &covering)
                    .is_some_and(|v| !matches!(v, ProfilePatternState::Disabled));
            let next = match operation {
                SelectedCallCountOperation::Disable => ProfilePatternState::Disabled,
                SelectedCallCountOperation::Pause if installed => ProfilePatternState::Paused,
                SelectedCallCountOperation::Pause | SelectedCallCountOperation::Restart
                    if !shared_breakpoint =>
                {
                    continue;
                }
                _ => ProfilePatternState::Active,
            };
            if !matches!(operation, SelectedCallCountOperation::Pause) || !installed {
                registry.call_memories.remove(&count_key);
                registry
                    .call_memory_cursors
                    .retain(|_, frame| frame.mfa != count_key);
            }
            registry.call_memory_patterns.insert(count_key, next);
        }
    }
    let is_calls = if ordinary && enabling && function_count > 0 {
        true
    } else {
        ordinary_patterns_active(registry)
    };
    let is_meta = if options.meta && enabling && function_count > 0 {
        true
    } else {
        meta_patterns_active(registry)
    };
    let is_count = profile_patterns_have_active(&registry.call_count_patterns);
    for (before, after, counter) in [
        (was_calls, is_calls, &vm.sessions_with_patterns),
        (was_meta, is_meta, &vm.sessions_with_meta_patterns),
        (was_count, is_count, &vm.sessions_with_call_count),
        (
            was_time,
            profile_patterns_have_installed(&registry.call_time_patterns),
            &vm.sessions_with_call_time,
        ),
        (
            was_memory,
            profile_patterns_have_installed(&registry.call_memory_patterns),
            &vm.sessions_with_call_memory,
        ),
    ] {
        match (before, after) {
            (false, true) => {
                counter.fetch_add(1, Ordering::Relaxed);
            }
            (true, false) => decrement_session_counter(counter),
            _ => {}
        }
    }
    vm.selected_trace_pattern_generation
        .store(next, Ordering::Release);
    drop(sessions);
    // Keep the supplied program and State pinned through caller plan disposal.
    let accepted_program = match publication {
        SelectedTracePatternPublication::Program(program) => Some(program),
        _ => None,
    };
    Ok((
        next,
        SelectedOnLoadTraceRetirement {
            retired_match: None,
            retired_meta: None,
            retired_tracer: None,
            accepted_program,
            accepted_tracer: meta_tracer.cloned(),
            retired_patterns,
            retired_meta_patterns,
        },
    ))
}

/// Replace one selected call pattern at an exact VM generation.
///
/// A conflict returns the unpublished value intact. Registry mutation, the
/// derived fast-path transition, and the generation advance share the write
/// lock, so a reader cannot pair a new pattern with old derived authority.
#[doc(hidden)]
pub fn publish_selected_call_pattern_if_generation(
    vm: &crate::vm_registries::VmRegistries,
    expected_generation: u64,
    session_id: u64,
    key: MfaKey,
    local: bool,
    publication: SelectedTracePatternPublication,
) -> Result<u64, SelectedTracePatternPublicationConflict> {
    let mut sessions = vm.trace_write();
    let current_generation = vm.selected_trace_pattern_generation.load(Ordering::Relaxed);
    if session_id != SESSION_DEFAULT && sessions.get(session_id).is_none() {
        return Err(SelectedTracePatternPublicationConflict {
            publication,
            current_generation,
            missing_session: true,
            storage_refused: false,
        });
    }
    if current_generation != expected_generation {
        return Err(SelectedTracePatternPublicationConflict {
            publication,
            current_generation,
            missing_session: false,
            storage_refused: false,
        });
    }
    let registry = sessions.get_or_default_mut(session_id);
    let was_active = ordinary_patterns_active(registry);
    let is_disabling = matches!(publication, SelectedTracePatternPublication::Disable);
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
    let is_active = if is_disabling {
        ordinary_patterns_active(registry)
    } else {
        true
    };
    match (was_active, is_active) {
        (false, true) => {
            vm.sessions_with_patterns.fetch_add(1, Ordering::Relaxed);
        }
        (true, false) => {
            decrement_session_counter(&vm.sessions_with_patterns);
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
#[doc(hidden)]
pub fn publish_selected_message_pattern_if_generation(
    vm: &crate::vm_registries::VmRegistries,
    expected_generation: u64,
    session_id: u64,
    class: SelectedMessageTraceClass,
    publication: SelectedTracePatternPublication,
) -> Result<u64, SelectedTracePatternPublicationConflict> {
    let mut sessions = vm.trace_write();
    let current_generation = vm.selected_trace_pattern_generation.load(Ordering::Relaxed);
    if session_id != SESSION_DEFAULT && sessions.get(session_id).is_none() {
        return Err(SelectedTracePatternPublicationConflict {
            publication,
            current_generation,
            missing_session: true,
            storage_refused: false,
        });
    }
    if current_generation != expected_generation {
        return Err(SelectedTracePatternPublicationConflict {
            publication,
            current_generation,
            missing_session: false,
            storage_refused: false,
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

/// Clear only the exact meta tracer whose status probe observed this row.
/// Its breakpoint and match source remain installed. The displaced tracer
/// remains owned until post-lease retirement.
#[doc(hidden)]
pub fn remove_selected_meta_pattern_if_generation(
    vm: &crate::vm_registries::VmRegistries,
    expected_revision: u64,
    session_id: u64,
    key: &MfaKey,
) -> Option<(u64, MetaTracer)> {
    let mut sessions = vm.trace_write();
    let current = vm.selected_trace_pattern_generation.load(Ordering::Relaxed);
    let registry = sessions.sessions.get_mut(&session_id)?;
    if registry.meta_patterns.get(key)?.revision != expected_revision {
        return None;
    }
    let next = current
        .checked_add(1)
        .expect("selected trace-pattern generation exhausted");
    let pattern = registry
        .meta_patterns
        .get_mut(key)
        .expect("qualified meta row remains locked");
    let retired = std::mem::replace(&mut pattern.tracer, MetaTracer::Removed);
    pattern.revision = next;
    vm.selected_trace_pattern_generation
        .store(next, Ordering::Release);
    drop(sessions);
    Some((next, retired))
}

/// Qualify the current canonical meta row before its first status callback.
#[doc(hidden)]
#[must_use]
pub fn selected_meta_pattern_is_current(
    vm: &crate::vm_registries::VmRegistries,
    session_id: u64,
    key: &MfaKey,
    revision: u64,
) -> bool {
    vm.trace
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(session_id)
        .and_then(|registry| registry.meta_patterns.get(key))
        .is_some_and(|pattern| pattern.revision == revision)
}

/// Snapshot selected call routes without retaining the VM registry lock.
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

/// Count sessions that have active spawn tracing, new-process defaults, or link/spawn inheritance.
#[inline]
pub fn count_active_spawn_trace_sessions(sessions: &dreamvm_trace::registry::SessionMap) -> usize {
    use dreamvm_trace::flags::{TRACE_PROCS, TRACE_SOL, TRACE_SOL1, TRACE_SOS, TRACE_SOS1};
    let mut count = 0usize;
    for session in sessions.sessions.values() {
        if session.selected_new_process_trace.is_some()
            || session.selected_tracees.values().any(|(flags, assoc, _)| {
                ((*flags & TRACE_PROCS != 0) && assoc.destination().is_some())
                    || (*flags & (TRACE_SOS | TRACE_SOS1 | TRACE_SOL | TRACE_SOL1) != 0)
            })
        {
            count += 1;
        }
    }
    count
}

/// Snapshot selected message-event routes without retaining the VM lock.
#[doc(hidden)]
pub fn snapshot_selected_message_routes(
    vm: &crate::vm_registries::VmRegistries,
    tracee: &DreamPid,
    class: SelectedMessageTraceClass,
) -> Result<Vec<SelectedMessageTraceRoute>, std::collections::TryReserveError> {
    if vm.active_message_trace_sessions.load(Ordering::Acquire) == 0 {
        return Ok(Vec::new());
    }
    let sessions = vm
        .trace
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let generation = selected_trace_pattern_generation(vm);
    let mut routes = sessions.selected_message_routes(tracee, class)?;
    for route in &mut routes {
        route.generation = generation;
    }
    Ok(routes)
}

/// Snapshot every process-event session in the tracee's registration order.
/// The returned destinations remain owned after the VM trace guard is dropped.
#[doc(hidden)]
pub fn snapshot_selected_proc_routes(
    vm: &crate::vm_registries::VmRegistries,
    tracee: &DreamPid,
) -> Result<Vec<SelectedProcTraceRoute>, SelectedProcTraceSnapshotRejection> {
    if vm.active_proc_trace_sessions.load(Ordering::Acquire) == 0 {
        return Ok(Vec::new());
    }
    vm.trace
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .selected_proc_routes(tracee)
}

/// Freeze one selected send event and its original compiled route.
/// A filtered route observes its timestamp only after evaluation completes.
#[doc(hidden)]
pub fn prepare_selected_send_event(
    route: SelectedMessageTraceRoute,
    message: dreamvm_term::OwnedTerm,
    tracee: &DreamPid,
    target: ResidentSendTraceTarget,
    operation: ResidentSendTraceOperation,
) -> (SelectedMessageTraceRoute, ResidentSendTraceRecipe) {
    let timestamp = if route.program.is_some() {
        dreamvm_trace::message::TraceTimestampSnapshot::None
    } else {
        dreamvm_trace::message::snapshot_timestamp(trace_flags::ts_type(route.flags))
    };
    (
        route,
        ResidentSendTraceRecipe::new(message, tracee.clone(), target, operation, timestamp),
    )
}

/// Freeze the same event with its exact detached authored target.
#[doc(hidden)]
pub fn prepare_selected_send_event_with_owned_target(
    route: SelectedMessageTraceRoute,
    message: dreamvm_term::OwnedTerm,
    tracee: &DreamPid,
    target: dreamvm_term::OwnedTerm,
    operation: ResidentSendTraceOperation,
) -> (SelectedMessageTraceRoute, ResidentSendTraceRecipe) {
    let timestamp = if route.program.is_some() {
        dreamvm_trace::message::TraceTimestampSnapshot::None
    } else {
        dreamvm_trace::message::snapshot_timestamp(trace_flags::ts_type(route.flags))
    };
    (
        route,
        ResidentSendTraceRecipe::with_owned_target(
            message,
            tracee.clone(),
            target,
            operation,
            timestamp,
        ),
    )
}

/// Call-entry snapshot required to emit one later selected `exception_from`.
///
/// The mark is rootless and move-only. It freezes the exact provider
/// generation, tracer route, MFA, and timestamp mode before the body starts,
/// matching OTP's return-trace continuation semantics without retaining the
/// VM registry or a process-local word.
#[doc(hidden)]
pub struct SelectedExceptionFromTraceMark {
    expected_generation: u64,
    session_id: u64,
    purpose: dreamvm_trace::registry::SelectedCallTraceRoutePurpose,
    flags: u32,
    destination: SelectedTraceDestination,
    module: Atom,
    function: Atom,
    arity: u32,
}

impl std::fmt::Debug for SelectedExceptionFromTraceMark {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SelectedExceptionFromTraceMark")
            .field("expected_generation", &self.expected_generation)
            .field("destination", &self.destination)
            .field("module", &self.module)
            .field("function", &self.function)
            .field("arity", &self.arity)
            .finish()
    }
}

impl SelectedExceptionFromTraceMark {
    /// Distinguish an admitted meta tracer from ordinary process flag tracing.
    #[doc(hidden)]
    pub fn purpose(&self) -> dreamvm_trace::registry::SelectedCallTraceRoutePurpose {
        self.purpose
    }

    /// Read the exact provider generation retained by this frame.
    #[doc(hidden)]
    pub fn provider_generation(&self) -> u64 {
        self.expected_generation
    }

    /// Read the exact session retained by this call frame.
    #[doc(hidden)]
    pub fn session_id(&self) -> u64 {
        self.session_id
    }

    /// Read the exact option flags frozen with the call-entry mark.
    #[doc(hidden)]
    pub fn flags(&self) -> u32 {
        self.flags
    }

    /// Read the callee identity retained before entry.
    #[doc(hidden)]
    pub fn callee_mfa(&self) -> (Atom, Atom, u32) {
        (self.module.clone(), self.function.clone(), self.arity)
    }

    /// Prepare a normal return through the same immutable route snapshot.
    #[doc(hidden)]
    pub fn return_from_event(
        &self,
        tracee: DreamPid,
        value: dreamvm_term::OwnedTerm,
    ) -> (
        SelectedTraceDestination,
        dreamvm_process::ResidentCallTraceRecipe,
    ) {
        (
            self.destination.clone(),
            dreamvm_process::ResidentCallTraceRecipe::return_from(
                tracee,
                self.module.clone(),
                self.function.clone(),
                self.arity,
                value,
                dreamvm_trace::message::snapshot_timestamp(trace_flags::ts_type(self.flags)),
            ),
        )
    }

    /// Prepare the actual caller identity through this frozen session route.
    #[doc(hidden)]
    pub fn return_to_event(
        &self,
        tracee: DreamPid,
        caller: &(Atom, Atom, u32),
    ) -> (
        SelectedTraceDestination,
        dreamvm_process::ResidentCallTraceRecipe,
    ) {
        (
            self.destination.clone(),
            dreamvm_process::ResidentCallTraceRecipe::return_to(
                tracee,
                caller.0.clone(),
                caller.1.clone(),
                caller.2,
                dreamvm_trace::message::snapshot_timestamp(trace_flags::ts_type(self.flags)),
            ),
        )
    }

    /// Freeze one exact call-route mark before the callee body becomes live.
    #[doc(hidden)]
    pub fn new(
        expected_generation: u64,
        session_id: u64,
        purpose: dreamvm_trace::registry::SelectedCallTraceRoutePurpose,
        destination: SelectedTraceDestination,
        callee: (Atom, Atom, u32),
        flags: u32,
    ) -> Self {
        Self {
            expected_generation,
            session_id,
            purpose,
            flags,
            destination,
            module: callee.0,
            function: callee.1,
            arity: callee.2,
        }
    }
}

/// Prepared selected exception event plus its exact publication generation.
#[doc(hidden)]
#[must_use = "an exception-from event must publish, retry, or retire"]
pub struct SelectedExceptionFromEvent {
    expected_generation: Option<u64>,
    flags: u32,
    destination: SelectedTraceDestination,
    recipe: ResidentCallTraceRecipe,
}

impl SelectedExceptionFromEvent {
    /// Split the ordinary generation guard, tracer route, and destination recipe.
    #[doc(hidden)]
    pub fn into_parts(
        self,
    ) -> (
        Option<u64>,
        SelectedTraceDestination,
        ResidentCallTraceRecipe,
        u32,
    ) {
        (
            self.expected_generation,
            self.destination,
            self.recipe,
            self.flags,
        )
    }
}

/// Convert one armed call mark into an exception event against an explicit VM.
///
/// An ordinary generation race returns the exact mark and immutable exception
/// owner. The scheduler compares its returned generation before publication.
/// Meta frames retain the accepted explicit tracer and fixed flags independently
/// of subsequent breakpoint publication, as in `erts_trace_exception`.
#[doc(hidden)]
#[allow(
    clippy::result_large_err,
    reason = "a generation race returns the exact mark and exception owner without allocating"
)]
pub fn prepare_selected_exception_from_event(
    vm: &crate::vm_registries::VmRegistries,
    tracee: DreamPid,
    class: dreamvm_error::Class,
    value: dreamvm_term::OwnedTerm,
    mark: SelectedExceptionFromTraceMark,
) -> Result<SelectedExceptionFromEvent, (SelectedExceptionFromTraceMark, dreamvm_term::OwnedTerm)> {
    let ordinary = mark.purpose == dreamvm_trace::registry::SelectedCallTraceRoutePurpose::Ordinary;
    if ordinary && selected_trace_pattern_generation(vm) != mark.expected_generation {
        return Err((mark, value));
    }
    let SelectedExceptionFromTraceMark {
        expected_generation,
        session_id: _,
        purpose: _,
        flags,
        destination,
        module,
        function,
        arity,
    } = mark;
    let timestamp = dreamvm_trace::message::snapshot_timestamp(trace_flags::ts_type(flags));
    let recipe = ResidentCallTraceRecipe::exception_from(
        tracee, module, function, arity, class, value, timestamp,
    );
    Ok(SelectedExceptionFromEvent {
        // OTP meta terminal frames retain their explicit tracer independently
        // of later breakpoint publication (erl_trace.c::erts_trace_exception).
        expected_generation: ordinary.then_some(expected_generation),
        flags,
        destination,
        recipe,
    })
}

// ---------------------------------------------------------------------------
// Port-tracer association (IP-tracer port path)
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Module-tracer association (custom erl_tracer module path)
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// IP-tracer emit routing: the deliver-site fork (process tracer vs port tracer)
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Module-tracer emit routing: decompose the process-tuple, queue for the drain
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Per-process flag application
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// erts_internal:trace/3 -- session-less legacy
// ---------------------------------------------------------------------------

enum SelectedTrace4RootItem {
    Flag(u32),
    CpuTimestamp,
    Tracer(dreamvm_trace::registry::SelectedTraceDestination),
    Module(Atom),
    BadOption,
}

/// Lend one tuple child from the canonical yielding root slab and release its
/// temporary slot on every result, including a rejected projection.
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
        return with_selected_trace4_tuple_child(context, head, 1, |context, module| {
            Ok(context.atom_identity(module)?.map_or(
                SelectedTrace4RootItem::BadOption,
                SelectedTrace4RootItem::Module,
            ))
        });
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

struct SelectedTrace4ParsedFlags {
    flags: u32,
    cpu_timestamp: bool,
    explicit_tracer: Option<dreamvm_trace::registry::SelectedTraceDestination>,
}

enum SelectedTrace4ParseStep {
    Pending { elements: u32 },
    BadOption,
    Ready(SelectedTrace4ParsedFlags),
}

/// Same-IP process-owned parser for the private trace/4 flag list. The list
/// cursor and any unfinished module State stay in yielding root slots across
/// GC and scheduler slices. Only canonical identity and detached `OwnedTerm`
/// state can leave this holder after a complete proper list is observed.
struct SelectedTrace4FlagParser {
    list_root: dreamvm_error::YieldingRootId,
    pending_head: Option<dreamvm_error::YieldingRootId>,
    pending_module_state: Option<(Atom, dreamvm_error::YieldingRootId)>,
    session_has_tracer: bool,
    flags: u32,
    cpu_timestamp: bool,
    explicit_tracer: Option<dreamvm_trace::registry::SelectedTraceDestination>,
    terminal: bool,
    transaction_admitted: bool,
}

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
            transaction_admitted: false,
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
        if !self.transaction_admitted {
            match context.admit_trace_transaction()? {
                dreamvm_error::YieldingTracerModuleQualification::Pending => {
                    return Ok(SelectedTrace4ParseStep::Pending { elements: 0 });
                }
                dreamvm_error::YieldingTracerModuleQualification::Rejected => {
                    self.terminal = true;
                    return Ok(SelectedTrace4ParseStep::BadOption);
                }
                dreamvm_error::YieldingTracerModuleQualification::Qualified => {
                    self.transaction_admitted = true
                }
            }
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
                    match context.qualify_tracer_module(&module)? {
                        dreamvm_error::YieldingTracerModuleQualification::Pending => {
                            return Ok(SelectedTrace4ParseStep::Pending { elements });
                        }
                        dreamvm_error::YieldingTracerModuleQualification::Rejected => {
                            self.terminal = true;
                            return Ok(SelectedTrace4ParseStep::BadOption);
                        }
                        dreamvm_error::YieldingTracerModuleQualification::Qualified => {}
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

struct SelectedTrace4Seed {
    handle: Option<Arc<SelectedTraceSessionHandle>>,
    session_id: u64,
    caller: DreamPid,
    target: Option<dreamvm_error::YieldingTraceTarget>,
    enable: Option<bool>,
    flags_argument: usize,
}

impl YieldingBifSeed for SelectedTrace4Seed {
    fn root_seed_count(&self) -> usize {
        1
    }

    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        (index == 0).then_some(YieldingRootSeed::Argument(self.flags_argument))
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
        let session_has_tracer = self
            .handle
            .as_ref()
            .is_some_and(|handle| !matches!(handle.tracer(), SelectedSessionTracer::Undefined));
        Ok(Box::new(SelectedTrace4Continuation {
            handle: self.handle,
            session_id: self.session_id,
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

#[derive(Clone, Copy)]
enum SelectedTrace4Error {
    Badarg,
    Badopt,
}

struct SelectedTrace4Continuation {
    /// Pins a custom session's magic-reference owner through every yielding
    /// slice and publication retry. The permanent legacy session needs no pin.
    handle: Option<Arc<SelectedTraceSessionHandle>>,
    session_id: u64,
    caller: DreamPid,
    target: Option<dreamvm_error::YieldingTraceTarget>,
    enable: Option<bool>,
    parser: Option<SelectedTrace4FlagParser>,
    request: Option<YieldingTrace4Request>,
    error: Option<SelectedTrace4Error>,
}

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
                    // Only the exact implemented bulk disable contract enters
                    // global exclusion. Other existing bulk enable forms remain
                    // unsupported; target Port versus tracer Port is distinct.
                    if matches!(target, dreamvm_error::YieldingTraceTarget::DisableAll)
                        && (enable || parsed.flags != dreamvm_trace::flags::TRACEE_FLAGS)
                    {
                        self.error = Some(SelectedTrace4Error::Badarg);
                        return selected_trace4_raise(
                            context,
                            SelectedTrace4Error::Badarg,
                            reductions,
                        );
                    }
                    // Validate port tracee flags for port-only targets.
                    if matches!(
                        target,
                        dreamvm_error::YieldingTraceTarget::Ports { .. }
                            | dreamvm_error::YieldingTraceTarget::NewPorts
                    ) && parsed.flags & !dreamvm_trace::flags::PORT_TRACEE_FLAGS != 0
                    {
                        self.error = Some(SelectedTrace4Error::Badarg);
                        return selected_trace4_raise(
                            context,
                            SelectedTrace4Error::Badarg,
                            reductions,
                        );
                    }
                    // Clearing a recognized mask enables no event producer.
                    // OTP start_trace applies the full mask on false requests.
                    if enable
                        && matches!(target, dreamvm_error::YieldingTraceTarget::Port(_))
                        && parsed.flags
                            & (dreamvm_trace::flags::TRACE_RECEIVE
                                | dreamvm_trace::flags::TRACE_SCHED_PORTS)
                            != 0
                    {
                        self.error = Some(SelectedTrace4Error::Badarg);
                        return selected_trace4_raise(
                            context,
                            SelectedTrace4Error::Badarg,
                            reductions,
                        );
                    }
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
                    // Future-default disable still replaces its tracer in OTP.
                    // Preserve an explicit tracer, but never supply the caller or
                    // session tracer for a false request with no tracer option.
                    let destination = if enable
                        || matches!(
                            target,
                            dreamvm_error::YieldingTraceTarget::Processes {
                                include_future: true
                            } | dreamvm_error::YieldingTraceTarget::Ports {
                                include_future: true
                            } | dreamvm_error::YieldingTraceTarget::All {
                                include_future: true
                            } | dreamvm_error::YieldingTraceTarget::NewProcesses { .. }
                                | dreamvm_error::YieldingTraceTarget::NewPorts
                                | dreamvm_error::YieldingTraceTarget::Port(_)
                        ) {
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
                            None if !enable => None,
                            None if self.handle.as_ref().is_none_or(|handle| {
                                matches!(handle.tracer(), SelectedSessionTracer::Undefined)
                            }) =>
                            {
                                Some(YieldingTraceDestination::Process(self.caller.clone()))
                            }
                            None => None,
                        }
                    } else {
                        None
                    };
                    self.request = Some(YieldingTrace4Request {
                        purpose: dreamvm_error::YieldingTrace4Purpose::Ordinary,
                        session_id: self.session_id,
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
            Ok(YieldingTrace4Settlement::Pending) => Ok(YieldingBifStep::Yielded {
                reductions: reductions.max(1),
            }),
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

/// Closed semantic operations admitted by the existing trace match catalog.
#[doc(hidden)]
#[derive(Clone, Copy)]
pub enum SelectedMatchTraceAction {
    /// Enable one flag on the calling process.
    Enable,
    /// Enable one flag on a named target process.
    EnableFor,
    /// Disable one flag on the calling process.
    Disable,
    /// Disable one flag on a named target process.
    DisableFor,
    /// Apply two flag lists to the calling process.
    Trace,
    /// Apply two flag lists to a named target process.
    TraceFor,
}

impl SelectedMatchTraceAction {
    fn has_target(self) -> bool {
        matches!(self, Self::EnableFor | Self::DisableFor | Self::TraceFor)
    }

    fn single_flag(self) -> Option<bool> {
        match self {
            Self::Enable | Self::EnableFor => Some(true),
            Self::Disable | Self::DisableFor => Some(false),
            Self::Trace | Self::TraceFor => None,
        }
    }
}

/// Admit a trace body action under the calling VM and exact program session.
/// The seed binds its actual flag-list operands to the existing yielding slab.
#[doc(hidden)]
pub fn selected_match_trace_start(
    vm: &crate::vm_registries::VmRegistries,
    session_id: u64,
    expected_generation: u64,
    caller: &DreamPid,
    action: SelectedMatchTraceAction,
    args: BifArgs<'_>,
) -> Result<YieldingBifStart, ExceptionSpec> {
    let target = if action.has_target() {
        match args.with_term_ref(0, |term| {
            if let Some(pid) = term.with_pid(Clone::clone)? {
                Ok(Some(dreamvm_error::YieldingTraceTarget::Process(pid)))
            } else {
                term.as_atom()
                    .map(|atom| atom.map(dreamvm_error::YieldingTraceTarget::Registered))
            }
        }) {
            Ok(Ok(Some(target))) => target,
            Ok(Ok(None)) => return Err(ExceptionSpec::Badarg),
            Ok(Err(error)) => return Err(selected_monitor_projection(error)),
            Err(_) => return Err(ExceptionSpec::RustPanic),
        }
    } else {
        dreamvm_error::YieldingTraceTarget::Process(caller.clone())
    };
    let operand = usize::from(action.has_target());
    let single = match action.single_flag() {
        Some(enable) => {
            let flag = match args.with_term_ref(operand, |term| term.as_atom()) {
                Ok(Ok(Some(atom))) => dreamvm_trace::flags::flag_from_atom(atom.as_str())
                    .ok_or(ExceptionSpec::Badarg)?,
                Ok(Ok(None)) => return Err(ExceptionSpec::Badarg),
                Ok(Err(error)) => return Err(selected_monitor_projection(error)),
                Err(_) => return Err(ExceptionSpec::RustPanic),
            };
            Some(if enable { (0, flag) } else { (flag, 0) })
        }
        None => None,
    };
    let (session_pin, destination, session_has_tracer) = {
        let sessions = trace_sessions_read(vm);
        if selected_trace_pattern_generation(vm) != expected_generation {
            // The source service treats this framework refusal as typed
            // publication failure, never as a semantic body EXIT.
            return Err(ExceptionSpec::RustPanic);
        }
        let row = sessions.get(session_id);
        if row.is_none() && session_id != SESSION_DEFAULT {
            return Err(ExceptionSpec::RustPanic);
        }
        let pin = sessions.selected_session_handle(session_id);
        let configured = pin
            .as_ref()
            .and_then(|handle| {
                dreamvm_trace::registry::SelectedTraceeAssociation::Session(Arc::downgrade(handle))
                    .destination()
            })
            .or_else(|| {
                row.and_then(|row| {
                    row.session_tracer
                        .as_ref()
                        .map(|pid| SelectedTraceDestination::Process(pid.clone()))
                })
            });
        let has_tracer = configured.is_some();
        let destination = configured.or_else(|| {
            row.and_then(|row| {
                row.selected_tracees
                    .get(caller)
                    .and_then(|(_, association, _)| association.destination())
            })
        });
        (pin, destination, has_tracer)
    };
    Ok(YieldingBifStart::new(SelectedMatchTraceSeed {
        session_id,
        expected_generation,
        session_pin,
        target,
        destination,
        session_has_tracer,
        operand,
        single,
    }))
}

struct SelectedMatchTraceSeed {
    session_id: u64,
    expected_generation: u64,
    session_pin: Option<Arc<SelectedTraceSessionHandle>>,
    target: dreamvm_error::YieldingTraceTarget,
    destination: Option<SelectedTraceDestination>,
    session_has_tracer: bool,
    operand: usize,
    single: Option<(u32, u32)>,
}

impl YieldingBifSeed for SelectedMatchTraceSeed {
    fn root_seed_count(&self) -> usize {
        if self.single.is_some() { 0 } else { 2 }
    }
    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        (self.single.is_none() && index < 2)
            .then_some(YieldingRootSeed::Argument(self.operand + index))
    }
    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        snapshots: &[dreamvm_error::YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        if !snapshots.is_empty() || roots.len() != self.root_seed_count() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        let parser = roots
            .first()
            .map(|root| SelectedTrace4FlagParser::new(*root, self.session_has_tracer));
        let second = roots.get(1).copied();
        let (disable, enable) = self.single.unwrap_or((0, 0));
        Ok(Box::new(SelectedMatchTraceContinuation {
            session_id: self.session_id,
            expected_generation: self.expected_generation,
            _session_pin: self.session_pin,
            target: self.target,
            destination: self.destination,
            session_has_tracer: self.session_has_tracer,
            parser,
            second,
            disable,
            enable,
            return_changed: self.single.is_none(),
            error: false,
            request: None,
        }))
    }
}

struct SelectedMatchTraceContinuation {
    session_id: u64,
    expected_generation: u64,
    _session_pin: Option<Arc<SelectedTraceSessionHandle>>,
    target: dreamvm_error::YieldingTraceTarget,
    destination: Option<SelectedTraceDestination>,
    session_has_tracer: bool,
    parser: Option<SelectedTrace4FlagParser>,
    second: Option<YieldingRootId>,
    disable: u32,
    enable: u32,
    return_changed: bool,
    error: bool,
    request: Option<YieldingTrace4Request>,
}

impl YieldingBifContinuation for SelectedMatchTraceContinuation {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        if self.error {
            return selected_trace4_raise(context, SelectedTrace4Error::Badarg, 1);
        }
        if let Some(parser) = self.parser.as_mut() {
            match parser.advance(context, 64)? {
                SelectedTrace4ParseStep::Pending { elements } => {
                    return Ok(YieldingBifStep::Yielded {
                        reductions: elements.max(1),
                    });
                }
                SelectedTrace4ParseStep::BadOption => {
                    self.error = true;
                    return selected_trace4_raise(context, SelectedTrace4Error::Badarg, 1);
                }
                SelectedTrace4ParseStep::Ready(parsed) => {
                    self.parser = None;
                    if parsed.cpu_timestamp {
                        self.error = true;
                        return selected_trace4_raise(context, SelectedTrace4Error::Badarg, 1);
                    }
                    if let Some(tracer) = parsed.explicit_tracer {
                        self.destination = Some(tracer);
                    }
                    if let Some(second) = self.second.take() {
                        self.disable = parsed.flags;
                        self.parser = Some(SelectedTrace4FlagParser::new(
                            second,
                            self.session_has_tracer,
                        ));
                        return Ok(YieldingBifStep::Yielded { reductions: 1 });
                    }
                    self.enable = parsed.flags;
                }
            }
        }
        if self.request.is_none() {
            let destination = self
                .destination
                .take()
                .map(|destination| match destination {
                    SelectedTraceDestination::Process(pid) => {
                        YieldingTraceDestination::Process(pid)
                    }
                    SelectedTraceDestination::Port(port) => YieldingTraceDestination::Port(port),
                    SelectedTraceDestination::Module { module, state } => {
                        YieldingTraceDestination::Module { module, state }
                    }
                });
            self.request = Some(YieldingTrace4Request {
                purpose: dreamvm_error::YieldingTrace4Purpose::MatchAction {
                    disable: self.disable,
                    expected_generation: self.expected_generation,
                    return_changed: self.return_changed,
                },
                session_id: self.session_id,
                target: self.target.clone(),
                enable: true,
                flags: self.enable,
                destination,
            });
        }
        let request = self
            .request
            .as_ref()
            .ok_or(YieldingResumeFailure::BackendInvariant)?;
        match context.settle_trace4(request) {
            Ok(YieldingTrace4Settlement::Pending) => Ok(YieldingBifStep::Yielded { reductions: 1 }),
            Ok(YieldingTrace4Settlement::Returned | YieldingTrace4Settlement::Raised) => {
                Ok(YieldingBifStep::Complete { reductions: 1 })
            }
            Err(error) if SelectedTrace4FlagParser::retryable(error) => {
                Ok(YieldingBifStep::Yielded { reductions: 1 })
            }
            Err(error) => Err(error),
        }
    }
}

/// Parse a legacy trace request under the same rooted continuation as a
/// session request. The permanent default session needs no magic-reference pin.
/// `trace(all, false, [all])` clears current process tracing and future-process
/// defaults, returning the current process and canonical live-port count.
#[dreamvm_bif_macro::bif(
    module = "erts_internal",
    name = "trace",
    arity = 3,
    cost = 4,
    wants_process = true
)]
pub fn bif_erts_internal_trace_3_selected<'call>(
    caller: &dreamvm_term::Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    _process: &mut ProcessBifContext<'_>,
) -> NativeOutcome<'call> {
    let target = match args.with_term_ref(0, |term| {
        if let Some(pid) = term.with_pid(Clone::clone)? {
            Ok(Some(dreamvm_error::YieldingTraceTarget::Process(pid)))
        } else if let Some(port) = term.as_port()? {
            Ok(Some(dreamvm_error::YieldingTraceTarget::Port(port)))
        } else {
            term.as_atom().map(|atom| {
                atom.and_then(|atom| match atom.as_str() {
                    "processes" => Some(dreamvm_error::YieldingTraceTarget::Processes {
                        include_future: true,
                    }),
                    "existing_processes" => Some(dreamvm_error::YieldingTraceTarget::Processes {
                        include_future: false,
                    }),
                    "ports" => Some(dreamvm_error::YieldingTraceTarget::Ports {
                        include_future: true,
                    }),
                    "existing_ports" => Some(dreamvm_error::YieldingTraceTarget::Ports {
                        include_future: false,
                    }),
                    "all" => Some(dreamvm_error::YieldingTraceTarget::All {
                        include_future: true,
                    }),
                    "existing" => Some(dreamvm_error::YieldingTraceTarget::All {
                        include_future: false,
                    }),
                    "new" => Some(dreamvm_error::YieldingTraceTarget::NewProcesses {
                        include_ports: true,
                    }),
                    "new_ports" => Some(dreamvm_error::YieldingTraceTarget::NewPorts),
                    "new_processes" => Some(dreamvm_error::YieldingTraceTarget::NewProcesses {
                        include_ports: false,
                    }),
                    _ => None,
                })
            })
        }
    }) {
        Ok(Ok(target)) => target,
        Ok(Err(error)) => return selected_monitor_raise(call, selected_monitor_projection(error)),
        Err(_) => return selected_monitor_raise(call, ExceptionSpec::RustPanic),
    };
    let enable = match args.with_term_ref(1, |term| term.as_atom()) {
        Ok(Ok(Some(atom))) if atom.as_str() == "true" => Some(true),
        Ok(Ok(Some(atom))) if atom.as_str() == "false" => Some(false),
        Ok(Ok(_)) => None,
        Ok(Err(error)) => return selected_monitor_raise(call, selected_monitor_projection(error)),
        Err(_) => return selected_monitor_raise(call, ExceptionSpec::RustPanic),
    };
    NativeOutcome::YieldingBifStart(YieldingBifStart::new(SelectedTrace4Seed {
        handle: None,
        session_id: dreamvm_trace::registry::SESSION_DEFAULT,
        caller: caller.clone(),
        target,
        enable,
        flags_argument: 2,
    }))
}

/// Selected private trace session producer. The flag list is parsed under a
/// rooted, bounded continuation before scheduler-owned trace publication.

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
        match selected_retained_monitor_session(
            call,
            &sessions,
            SelectedMonitorSessionSpecifier::Custom(argument),
        ) {
            Ok(Some((_, handle))) => handle,
            Ok(None) => None,
            Err(error) => {
                drop(sessions);
                return selected_monitor_raise(call, selected_monitor_custody_error(error));
            }
        }
    };
    let Some(handle) = handle else {
        return selected_monitor_raise(call, ExceptionSpec::Session);
    };
    // These scalar classifications are retained until after the complete
    // flag-list parse, preserving OTP's badopt-before-How/target order.
    let target = match args.with_term_ref(1, |term| {
        if let Some(pid) = term.with_pid(Clone::clone)? {
            Ok(Some(dreamvm_error::YieldingTraceTarget::Process(pid)))
        } else if let Some(port) = term.as_port()? {
            Ok(Some(dreamvm_error::YieldingTraceTarget::Port(port)))
        } else {
            term.as_atom().map(|atom| {
                atom.and_then(|atom| match atom.as_str() {
                    "processes" => Some(dreamvm_error::YieldingTraceTarget::Processes {
                        include_future: true,
                    }),
                    "existing_processes" => Some(dreamvm_error::YieldingTraceTarget::Processes {
                        include_future: false,
                    }),
                    "ports" => Some(dreamvm_error::YieldingTraceTarget::Ports {
                        include_future: true,
                    }),
                    "existing_ports" => Some(dreamvm_error::YieldingTraceTarget::Ports {
                        include_future: false,
                    }),
                    "all" => Some(dreamvm_error::YieldingTraceTarget::All {
                        include_future: true,
                    }),
                    "existing" => Some(dreamvm_error::YieldingTraceTarget::All {
                        include_future: false,
                    }),
                    "new" => Some(dreamvm_error::YieldingTraceTarget::NewProcesses {
                        include_ports: true,
                    }),
                    "new_ports" => Some(dreamvm_error::YieldingTraceTarget::NewPorts),
                    "new_processes" => Some(dreamvm_error::YieldingTraceTarget::NewProcesses {
                        include_ports: false,
                    }),
                    _ => None,
                })
            })
        }
    }) {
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
        session_id: handle.identity().id(),
        handle: Some(handle),
        flags_argument: 3,
        caller: caller.clone(),
        target,
        enable,
    }))
}

// ---------------------------------------------------------------------------
// Match-spec parsing
// ---------------------------------------------------------------------------

/// Resolve the most specific call-profile pattern covering `key`.
///
/// A `Disabled` entry is authoritative for its coverage and shadows broader
/// active or paused wildcards.
fn profile_pattern_state(
    patterns: &std::collections::HashMap<MfaKey, ProfilePatternState>,
    key: &MfaKey,
) -> Option<ProfilePatternState> {
    if let Some(state) = patterns.get(key).copied() {
        return Some(state);
    }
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

fn profile_patterns_have_installed(
    patterns: &std::collections::HashMap<MfaKey, ProfilePatternState>,
) -> bool {
    patterns.values().any(|state| {
        matches!(
            state,
            ProfilePatternState::Active | ProfilePatternState::Paused
        )
    })
}

/// The module-scope pattern key `{M,'_','_'}`.
fn module_scope_key(module: &str) -> MfaKey {
    MfaKey {
        module: module.to_string(),
        function: "$all$".to_string(),
        arity: u32::MAX,
    }
}

/// Retire selected call breakpoints when a module's code generation changes.
/// The selected pattern table is the only source of call routes, so a module
/// tombstone also prevents an earlier wildcard from tracing the new code.
pub fn forget_module_breakpoints(module: &str) {
    forget_module_breakpoints_on(&trace_vm(), module);
}

/// Retire one code generation's breakpoints against its explicit VM owner.
/// Module publication also runs outside a scheduler dispatch slot.
///
/// # Panics
///
/// Panics if the selected trace-pattern publication generation is exhausted.
pub fn forget_module_breakpoints_on(vm: &crate::vm_registries::VmRegistries, module: &str) {
    let mut sessions = vm.trace_write();
    for registry in sessions.sessions.values_mut() {
        let before = ordinary_patterns_active(registry);
        let count_before = profile_patterns_have_active(&registry.call_count_patterns);
        forget_module_in_ordinary_surface(&mut registry.patterns, module);
        forget_module_in_ordinary_surface(&mut registry.local_patterns, module);
        registry
            .call_count_patterns
            .retain(|key, _| key.module != module);
        registry.call_counts.retain(|key, _| key.module != module);
        if count_before && !profile_patterns_have_active(&registry.call_count_patterns) {
            decrement_session_counter(&vm.sessions_with_call_count);
        }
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
    reg.local_patterns
        .values()
        .chain(reg.patterns.values())
        .any(|value| !matches!(value, MatchSpecValue::Disable))
}

/// Whether `reg` holds an active meta call pattern.
fn meta_patterns_active(reg: &TraceRegistry) -> bool {
    reg.meta_patterns
        .values()
        .any(|value| !matches!(value.match_spec, MatchSpecValue::Disable))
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

// ---------------------------------------------------------------------------
// erts_internal:trace_pattern/3 -- session-less legacy
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// erts_internal:trace_pattern/4 -- session-scoped (OTP 27+)
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// trace_info read-back
// ---------------------------------------------------------------------------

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

#[derive(Clone)]
struct SelectedFunctionTraceInfo {
    traced: &'static str,
    source: Option<Option<dreamvm_term::OwnedTerm>>,
    meta: Option<dreamvm_resources::ResidentTraceInfoTracer>,
    meta_removed: bool,
    meta_source: Option<Option<dreamvm_term::OwnedTerm>>,
    count: Option<u64>,
    times: Option<Vec<(DreamPid, u64, u64)>>,
    memories: Option<Vec<(DreamPid, u64, u64)>>,
    on_load: bool,
    on_load_flags: [bool; 3],
    off: bool,
}

#[derive(Clone)]
enum SelectedTraceInfoAnswer {
    Undefined,
    UndefinedItem(Atom),
    System(SystemMonitorSnapshot),
    Process {
        item: Atom,
        snapshot: dreamvm_resources::ResidentTraceInfoSnapshot,
    },
    Sessions(Vec<(Atom, Option<u64>)>),
    Event {
        on: bool,
        source: Option<dreamvm_term::OwnedTerm>,
    },
    Function {
        item: Atom,
        snapshot: SelectedFunctionTraceInfo,
    },
}

fn selected_trace_info_destination(
    destination: dreamvm_trace::registry::SelectedTraceDestination,
) -> dreamvm_resources::ResidentTraceInfoTracer {
    use dreamvm_resources::ResidentTraceInfoTracer;
    use dreamvm_trace::registry::SelectedTraceDestination;
    match destination {
        SelectedTraceDestination::Process(pid) => ResidentTraceInfoTracer::Process(pid),
        SelectedTraceDestination::Port(port) => ResidentTraceInfoTracer::Port(port),
        SelectedTraceDestination::Module { module, state } => {
            ResidentTraceInfoTracer::Module { module, state }
        }
    }
}

fn selected_trace_info_pin_sessions(
    call: &mut NativeCall<'_>,
    map: &SessionMap,
) -> Result<(), ExceptionSpec> {
    call.prepare_trace_session_retirements(map.sessions.len())
        .map_err(|error| match error {
            dreamvm_bif_traits::NativeCallBackendRejection::Allocation => {
                ExceptionSpec::SystemLimit
            }
            dreamvm_bif_traits::NativeCallBackendRejection::Invariant => ExceptionSpec::RustPanic,
        })?;
    for &id in map.sessions.keys() {
        if id != SESSION_DEFAULT {
            call.retain_trace_session_handle_with(|| map.selected_session_handle(id))
                .map_err(|_| ExceptionSpec::RustPanic)?;
        }
    }
    Ok(())
}

fn selected_trace_info_valid_item(
    target: &SelectedTraceInfoTarget,
    item: &str,
    session: bool,
) -> bool {
    match target {
        SelectedTraceInfoTarget::Pid(_) | SelectedTraceInfoTarget::Port(_) => {
            if session {
                matches!(item, "flags" | "tracer")
            } else {
                item == "session"
            }
        }
        SelectedTraceInfoTarget::Mfa { .. } => {
            if session {
                MFA_TRACE_INFO_ITEMS.contains(&item)
            } else {
                item == "session"
            }
        }
        SelectedTraceInfoTarget::Atom(atom) => match atom.as_str() {
            "new" | "new_processes" | "new_ports" => {
                if session {
                    matches!(item, "flags" | "tracer")
                } else {
                    item == "session"
                }
            }
            "send" | "receive" => {
                if session {
                    item == "match_spec"
                } else {
                    item == "session"
                }
            }
            // A disabled on_load pattern returns undefined for any atom key.
            // The guarded original pattern performs the enabled-item check.
            "on_load" => session || item == "session",
            "system" => session && item == "all",
            "any" => !session && item == "session",
            _ => false,
        },
    }
}

fn selected_trace_info_sessions(
    map: &SessionMap,
    include: impl Fn(u64, &TraceRegistry) -> bool,
) -> Result<Vec<(Atom, Option<u64>)>, ExceptionSpec> {
    let mut sessions = Vec::new();
    sessions
        .try_reserve_exact(map.sessions.len() + 1)
        .map_err(|_| ExceptionSpec::SystemLimit)?;
    for (&id, registry) in &map.sessions {
        if !include(id, registry) {
            continue;
        }
        let name = if id == SESSION_DEFAULT {
            Atom::known("legacy")
        } else {
            Atom::from_utf8(registry.name.as_deref().unwrap_or("session").as_bytes())
                .map_err(|_| ExceptionSpec::RustPanic)?
        };
        sessions.push((name, (id != SESSION_DEFAULT).then_some(id)));
    }
    sessions.sort_unstable_by_key(|(_, id)| (id.is_none(), id.unwrap_or_default()));
    // A row whose last strong handle was dropped awaits retirement by the run
    // loop; like OTP, which unlists a session at destruction, report it absent.
    sessions.retain_mut(|(_, id)| {
        let Some(canonical_id) = *id else {
            return true;
        };
        let Some(handle) = map.selected_session_handle(canonical_id) else {
            return false;
        };
        *id = Some(handle.identity().weak_id());
        true
    });
    Ok(sessions)
}

/// Clone only canonical trace state at the target owner's ordered serve point.
#[doc(hidden)]
pub fn selected_process_trace_info_snapshot(
    vm: &crate::vm_registries::VmRegistries,
    pid: &DreamPid,
    session: Option<u64>,
) -> Result<dreamvm_resources::ResidentTraceInfoSnapshot, dreamvm_resources::ResidentTraceInfoFailure>
{
    let map = vm
        .trace
        .read()
        .map_err(|_| dreamvm_resources::ResidentTraceInfoFailure::Unavailable)?;
    selected_process_trace_info_snapshot_map(&map, pid, session).map_err(|error| match error {
        ExceptionSpec::Badarg => dreamvm_resources::ResidentTraceInfoFailure::Badarg,
        ExceptionSpec::SystemLimit => dreamvm_resources::ResidentTraceInfoFailure::SystemLimit,
        _ => dreamvm_resources::ResidentTraceInfoFailure::Unavailable,
    })
}

fn selected_process_trace_info_snapshot_map(
    map: &SessionMap,
    pid: &DreamPid,
    session: Option<u64>,
) -> Result<dreamvm_resources::ResidentTraceInfoSnapshot, ExceptionSpec> {
    let mut snapshot = dreamvm_resources::ResidentTraceInfoSnapshot {
        flags: 0,
        tracer: None,
        sessions: Vec::new(),
    };
    if let Some(id) = session {
        let empty = TraceRegistry::default();
        let registry = map
            .get(id)
            .or_else(|| (id == SESSION_DEFAULT).then_some(&empty))
            .ok_or(ExceptionSpec::Badarg)?;
        if let Some((flags, association, _)) = registry.selected_tracees.get(pid) {
            snapshot.flags = *flags;
            snapshot.tracer = association
                .destination()
                .map(selected_trace_info_destination);
        }
    } else {
        snapshot.sessions = selected_trace_info_sessions(map, |_, registry| {
            registry.selected_tracees.contains_key(pid)
        })?;
    }
    Ok(snapshot)
}

fn selected_trace_info_source(value: &MatchSpecValue) -> Option<Option<dreamvm_term::OwnedTerm>> {
    match value {
        MatchSpecValue::Enable => Some(None),
        MatchSpecValue::Disable => None,
        MatchSpecValue::MatchSpec(program) => Some(Some(program.source_for_trace_info())),
    }
}

fn selected_trace_info_pattern<'a>(
    registry: &'a TraceRegistry,
    key: &MfaKey,
) -> Option<(&'a MatchSpecValue, bool)> {
    for (surface, local) in [
        (&registry.local_patterns, true),
        (&registry.patterns, false),
    ] {
        if let Some((_, value)) = selected_trace_info_surface(surface, key)
            && !matches!(value, MatchSpecValue::Disable)
        {
            return Some((value, local));
        }
    }
    None
}

fn selected_trace_info_surface<'a>(
    surface: &'a std::collections::HashMap<MfaKey, MatchSpecValue>,
    key: &MfaKey,
) -> Option<(MfaKey, &'a MatchSpecValue)> {
    for candidate in [
        key.clone(),
        MfaKey {
            module: key.module.clone(),
            function: key.function.clone(),
            arity: u32::MAX,
        },
        MfaKey {
            module: key.module.clone(),
            function: "$all$".into(),
            arity: u32::MAX,
        },
        MfaKey {
            module: "$all$".into(),
            function: "$all$".into(),
            arity: u32::MAX,
        },
    ] {
        if let Some(value) = surface.get(&candidate) {
            return Some((candidate, value));
        }
    }
    None
}

fn selected_function_trace_info(
    registry: &TraceRegistry,
    key: &MfaKey,
    item: &str,
) -> Result<SelectedFunctionTraceInfo, ExceptionSpec> {
    let need_source = matches!(item, "match_spec" | "all");
    let need_meta_source = matches!(item, "meta_match_spec" | "all");
    let need_meta = matches!(item, "meta" | "all");
    let need_times = matches!(item, "call_time" | "all");
    let need_memories = matches!(item, "call_memory" | "all");

    let pattern = selected_trace_info_pattern(registry, key);
    let meta_pattern = registry
        .meta_patterns
        .get(key)
        .filter(|pattern| !matches!(pattern.match_spec, MatchSpecValue::Disable));
    let meta = if need_meta {
        meta_pattern.and_then(|pattern| selected_meta_trace_info_tracer(&pattern.tracer))
    } else {
        None
    };
    let count = profile_pattern_is_installed(&registry.call_count_patterns, key)
        .then(|| registry.call_counts.get(key).copied().unwrap_or(0));
    let times = if need_times && profile_pattern_is_installed(&registry.call_time_patterns, key) {
        let mut rows = Vec::new();
        if let Some(values) = registry.call_times.get(key) {
            rows.try_reserve_exact(values.len())
                .map_err(|_| ExceptionSpec::SystemLimit)?;
            rows.extend(
                values
                    .iter()
                    .map(|(pid, value)| (pid.clone(), value.count, value.time_us)),
            );
        }
        Some(rows)
    } else {
        None
    };
    let memories =
        if need_memories && profile_pattern_is_installed(&registry.call_memory_patterns, key) {
            let mut rows = Vec::new();
            if let Some(values) = registry.call_memories.get(key) {
                rows.try_reserve_exact(values.len())
                    .map_err(|_| ExceptionSpec::SystemLimit)?;
                rows.extend(
                    values
                        .iter()
                        .map(|(pid, value)| (pid.clone(), value.count, value.words)),
                );
            }
            Some(rows)
        } else {
            None
        };
    Ok(SelectedFunctionTraceInfo {
        traced: match pattern {
            Some((_, true)) => "local",
            Some((_, false)) => "global",
            None => "false",
        },
        source: if need_source {
            pattern.and_then(|(value, _)| selected_trace_info_source(value))
        } else {
            None
        },
        meta,
        meta_removed: meta_pattern
            .is_some_and(|pattern| matches!(pattern.tracer, MetaTracer::Removed)),
        meta_source: if need_meta_source {
            meta_pattern.and_then(|pattern| selected_trace_info_source(&pattern.match_spec))
        } else {
            None
        },
        count,
        times,
        memories,
        on_load: false,
        on_load_flags: [false; 3],
        off: pattern.is_none()
            && meta_pattern.is_none()
            && count.is_none()
            && !profile_pattern_is_installed(&registry.call_time_patterns, key)
            && !profile_pattern_is_installed(&registry.call_memory_patterns, key),
    })
}

fn selected_meta_trace_info_tracer(
    tracer: &MetaTracer,
) -> Option<dreamvm_resources::ResidentTraceInfoTracer> {
    use dreamvm_resources::ResidentTraceInfoTracer;
    match tracer {
        MetaTracer::Process(pid) => Some(ResidentTraceInfoTracer::Process(pid.clone())),
        MetaTracer::Port(port) => Some(ResidentTraceInfoTracer::Port(port.clone())),
        MetaTracer::Module { module, state } => Some(ResidentTraceInfoTracer::Module {
            module: module.clone(),
            state: state.clone(),
        }),
        MetaTracer::Removed | MetaTracer::Default => None,
    }
}

fn selected_on_load_trace_info(on_load: &OnLoadPattern, item: &str) -> SelectedFunctionTraceInfo {
    let need_source = matches!(item, "match_spec" | "all");
    let need_meta_source = matches!(item, "meta_match_spec" | "all");
    let need_meta = matches!(item, "meta" | "all");

    let meta = if need_meta {
        on_load
            .meta
            .then_some(on_load.meta_tracer.as_ref())
            .flatten()
            .and_then(selected_meta_trace_info_tracer)
    } else {
        None
    };
    SelectedFunctionTraceInfo {
        traced: if !on_load.breakpoint {
            "global"
        } else if on_load.local {
            "local"
        } else {
            "false"
        },
        source: if need_source {
            (!on_load.breakpoint || on_load.local).then(|| {
                on_load
                    .match_spec
                    .as_ref()
                    .map(|program| program.source_for_trace_info())
            })
        } else {
            None
        },
        meta,
        meta_removed: on_load.meta && matches!(on_load.meta_tracer, Some(MetaTracer::Removed)),
        meta_source: if need_meta_source {
            on_load.meta.then(|| {
                on_load
                    .meta_match_spec
                    .as_ref()
                    .map(|program| program.source_for_trace_info())
            })
        } else {
            None
        },
        count: None,
        times: None,
        memories: None,
        on_load: true,
        on_load_flags: [on_load.call_count, on_load.call_time, on_load.call_memory],
        off: !on_load.is_on,
    }
}

fn selected_trace_info_sources(
    answer: &SelectedTraceInfoAnswer,
) -> Result<Vec<dreamvm_term::OwnedTerm>, YieldingResumeFailure> {
    let mut sources = Vec::new();
    match answer {
        SelectedTraceInfoAnswer::Process { snapshot, .. } => {
            if let Some(dreamvm_resources::ResidentTraceInfoTracer::Module { state, .. }) =
                &snapshot.tracer
            {
                sources
                    .try_reserve_exact(1)
                    .map_err(|_| YieldingResumeFailure::Allocation)?;
                sources.push(state.clone());
            }
        }
        SelectedTraceInfoAnswer::Event {
            source: Some(source),
            ..
        } => {
            sources
                .try_reserve_exact(1)
                .map_err(|_| YieldingResumeFailure::Allocation)?;
            sources.push(source.clone());
        }
        SelectedTraceInfoAnswer::Function { snapshot, .. } => {
            let count = usize::from(matches!(&snapshot.source, Some(Some(_))))
                + usize::from(matches!(&snapshot.meta_source, Some(Some(_))))
                + usize::from(matches!(
                    &snapshot.meta,
                    Some(dreamvm_resources::ResidentTraceInfoTracer::Module { .. })
                ));
            if count > 0 {
                sources
                    .try_reserve_exact(count)
                    .map_err(|_| YieldingResumeFailure::Allocation)?;
                if let Some(Some(source)) = &snapshot.source {
                    sources.push(source.clone());
                }
                if let Some(Some(source)) = &snapshot.meta_source {
                    sources.push(source.clone());
                }
                if let Some(dreamvm_resources::ResidentTraceInfoTracer::Module { state, .. }) =
                    &snapshot.meta
                {
                    sources.push(state.clone());
                }
            }
        }
        _ => {}
    }
    Ok(sources)
}

fn selected_trace_info_tracer<'build>(
    builder: &mut dreamvm_term::TermBuilder<'build>,
    roots: &dreamvm_term::TermBuildRootCohort<'build>,
    tracer: &Option<dreamvm_resources::ResidentTraceInfoTracer>,
    source_index: usize,
    absent: &'static str,
) -> Result<dreamvm_term::BuiltTerm<'build>, dreamvm_term::RegionSetTermBuildRejection> {
    use dreamvm_resources::ResidentTraceInfoTracer;
    match tracer {
        Some(ResidentTraceInfoTracer::Process(pid)) => builder.pid(pid.clone()),
        Some(ResidentTraceInfoTracer::Port(port)) => builder.port(port.clone()),
        Some(ResidentTraceInfoTracer::Module { module, .. }) => {
            // OTP's erts_tracer_to_term exposes builtin State directly while
            // custom tracer modules retain the {Module, State} public form.
            if module.as_str() == "erl_tracer" {
                return builder.existing(
                    roots
                        .get(source_index)
                        .ok_or(dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                );
            }
            let module = builder.atom(module.clone())?;
            let state = builder.existing(
                roots
                    .get(source_index)
                    .ok_or(dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            )?;
            builder.tuple(&[module, state])
        }
        None if absent == "nil" => builder.nil(),
        None => builder.atom(Atom::known(absent)),
    }
}

fn selected_trace_info_sessions_build<'build>(
    builder: &mut dreamvm_term::TermBuilder<'build>,
    sessions: &[(Atom, Option<u64>)],
) -> Result<dreamvm_term::BuiltTerm<'build>, dreamvm_term::RegionSetTermBuildRejection> {
    let mut list = builder.nil()?;
    for (name, id) in sessions.iter().rev() {
        let name = builder.atom(name.clone())?;
        let index = match id {
            None => builder.atom(Atom::known("default"))?,
            Some(id) => builder.unsigned_integer(*id)?,
        };
        let pair = builder.tuple(&[name, index])?;
        list = builder.cons(pair, list)?;
    }
    Ok(list)
}

fn selected_trace_info_function_value<'build>(
    builder: &mut dreamvm_term::TermBuilder<'build>,
    roots: &dreamvm_term::TermBuildRootCohort<'build>,
    snapshot: &SelectedFunctionTraceInfo,
    item: &str,
) -> Result<dreamvm_term::BuiltTerm<'build>, dreamvm_term::RegionSetTermBuildRejection> {
    let false_value =
        |builder: &mut dreamvm_term::TermBuilder<'build>| builder.atom(Atom::known("false"));
    if snapshot.on_load && snapshot.off {
        return false_value(builder);
    }
    let ordinary_sources = usize::from(matches!(&snapshot.source, Some(Some(_))));
    let meta_sources = usize::from(matches!(&snapshot.meta_source, Some(Some(_))));
    let source = |builder: &mut dreamvm_term::TermBuilder<'build>,
                  value: &Option<Option<dreamvm_term::OwnedTerm>>,
                  index| {
        match value {
            None => builder.atom(Atom::known("false")),
            Some(None) => builder.nil(),
            Some(Some(_)) => builder.existing(
                roots
                    .get(index)
                    .ok_or(dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            ),
        }
    };
    match item {
        "traced" => builder.atom(Atom::known(snapshot.traced)),
        "match_spec" => source(builder, &snapshot.source, 0),
        "meta_match_spec" => source(builder, &snapshot.meta_source, ordinary_sources),
        "meta" => selected_trace_info_tracer(
            builder,
            roots,
            &snapshot.meta,
            ordinary_sources + meta_sources,
            if snapshot.meta_removed {
                "nil"
            } else {
                "false"
            },
        ),
        "call_count" if snapshot.on_load => {
            builder.atom(Atom::known(if snapshot.on_load_flags[0] {
                "true"
            } else {
                "false"
            }))
        }
        "call_time" | "call_memory" if snapshot.on_load => builder.atom(Atom::known(
            if snapshot.on_load_flags[if item == "call_time" { 1 } else { 2 }] {
                "true"
            } else {
                "false"
            },
        )),
        "call_count" => match snapshot.count {
            Some(count) => builder.unsigned_integer(count),
            None => false_value(builder),
        },
        "call_time" | "call_memory" => {
            let rows = if item == "call_time" {
                &snapshot.times
            } else {
                &snapshot.memories
            };
            let Some(rows) = rows else {
                return false_value(builder);
            };
            let mut list = builder.nil()?;
            for (pid, count, amount) in rows.iter().rev() {
                let pid = builder.pid(pid.clone())?;
                let count = builder.unsigned_integer(*count)?;
                let amount = if item == "call_time" {
                    let sec = builder.unsigned_integer(*amount / 1_000_000)?;
                    let usec = builder.unsigned_integer(*amount % 1_000_000)?;
                    builder.tuple(&[pid, count, sec, usec])?
                } else {
                    let amount = builder.unsigned_integer(*amount)?;
                    builder.tuple(&[pid, count, amount])?
                };
                list = builder.cons(amount, list)?;
            }
            Ok(list)
        }
        "all" => {
            if snapshot.off {
                return false_value(builder);
            }
            let items: &[&str] = if snapshot.on_load {
                &[
                    "traced",
                    "match_spec",
                    "meta",
                    "meta_match_spec",
                    "call_count",
                ]
            } else {
                &[
                    "traced",
                    "match_spec",
                    "meta",
                    "meta_match_spec",
                    "call_memory",
                    "call_time",
                    "call_count",
                ]
            };
            let mut list = builder.nil()?;
            for item in items.iter().rev() {
                let value = selected_trace_info_function_value(builder, roots, snapshot, item)?;
                let key = builder.atom(Atom::known(item))?;
                let pair = builder.tuple(&[key, value])?;
                list = builder.cons(pair, list)?;
            }
            Ok(list)
        }
        _ => Err(dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm),
    }
}

fn selected_trace_info_build<'build>(
    builder: &mut dreamvm_term::TermBuilder<'build>,
    roots: dreamvm_term::TermBuildRootCohort<'build>,
    answer: &SelectedTraceInfoAnswer,
) -> Result<(), dreamvm_term::RegionSetTermBuildRejection> {
    let (item, value) = match answer {
        SelectedTraceInfoAnswer::Undefined => {
            let value = builder.atom(Atom::known("undefined"))?;
            return builder.select_result(value);
        }
        SelectedTraceInfoAnswer::UndefinedItem(item) => {
            (item.clone(), builder.atom(Atom::known("undefined"))?)
        }
        SelectedTraceInfoAnswer::System(snapshot) => (
            Atom::known("system"),
            selected_build_monitor_options_list(builder, snapshot)?,
        ),
        SelectedTraceInfoAnswer::Sessions(sessions) => (
            Atom::known("session"),
            selected_trace_info_sessions_build(builder, sessions)?,
        ),
        SelectedTraceInfoAnswer::Process { item, snapshot } => {
            let value = match item.as_str() {
                "flags" => {
                    let mut list = builder.nil()?;
                    for name in trace_flags::flag_atoms(snapshot.flags).rev() {
                        let name = builder.atom(Atom::known(name))?;
                        list = builder.cons(name, list)?;
                    }
                    list
                }
                "tracer" => {
                    selected_trace_info_tracer(builder, &roots, &snapshot.tracer, 0, "nil")?
                }
                "session" => selected_trace_info_sessions_build(builder, &snapshot.sessions)?,
                _ => return Err(dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm),
            };
            (item.clone(), value)
        }
        SelectedTraceInfoAnswer::Event { on, source } => {
            let value = if !on {
                builder.atom(Atom::known("false"))?
            } else if source.is_some() {
                builder.existing(
                    roots
                        .get(0)
                        .ok_or(dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                )?
            } else {
                builder.atom(Atom::known("true"))?
            };
            (Atom::known("match_spec"), value)
        }
        SelectedTraceInfoAnswer::Function { item, snapshot } => (
            item.clone(),
            selected_trace_info_function_value(builder, &roots, snapshot, item.as_str())?,
        ),
    };
    let item = builder.atom(item)?;
    let pair = builder.tuple(&[item, value])?;
    builder.select_result(pair)
}

struct SelectedTraceInfoSeed {
    answer: Option<SelectedTraceInfoAnswer>,
    wait: Option<dreamvm_resources::ResidentIntrospectReplyWait>,
    item: Atom,
}

impl YieldingBifSeed for SelectedTraceInfoSeed {
    fn root_seed_count(&self) -> usize {
        0
    }
    fn root_seed(&self, _index: usize) -> Option<YieldingRootSeed> {
        None
    }
    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        snapshots: &[dreamvm_error::YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        if !roots.is_empty() || !snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        Ok(self)
    }
}

impl YieldingBifContinuation for SelectedTraceInfoSeed {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        if self.answer.is_none() {
            use std::future::Future;
            let wait = self
                .wait
                .as_mut()
                .ok_or(YieldingResumeFailure::BackendInvariant)?;
            let mut task = std::task::Context::from_waker(std::task::Waker::noop());
            let result = match std::pin::Pin::new(wait).poll(&mut task) {
                std::task::Poll::Pending => return Ok(YieldingBifStep::Yielded { reductions: 1 }),
                std::task::Poll::Ready(result) => result,
            };
            self.wait = None;
            self.answer = Some(match result {
                dreamvm_resources::ResidentIntrospectResult::Undefined => {
                    SelectedTraceInfoAnswer::Undefined
                }
                dreamvm_resources::ResidentIntrospectResult::TraceInfo(Ok(snapshot)) => {
                    SelectedTraceInfoAnswer::Process {
                        item: self.item.clone(),
                        snapshot,
                    }
                }
                dreamvm_resources::ResidentIntrospectResult::TraceInfo(Err(error)) => {
                    match error {
                        dreamvm_resources::ResidentTraceInfoFailure::Badarg => {
                            context.raise_badarg()?
                        }
                        dreamvm_resources::ResidentTraceInfoFailure::SystemLimit => {
                            context.raise_system_limit()?
                        }
                        dreamvm_resources::ResidentTraceInfoFailure::Unavailable => {
                            return Err(YieldingResumeFailure::BackendInvariant);
                        }
                    }
                    return Ok(YieldingBifStep::Complete { reductions: 1 });
                }
                dreamvm_resources::ResidentIntrospectResult::DebuggerContextUnavailable
                | dreamvm_resources::ResidentIntrospectResult::Term(_) => {
                    return Err(YieldingResumeFailure::BackendInvariant);
                }
            });
        }
        let answer = self
            .answer
            .as_ref()
            .ok_or(YieldingResumeFailure::BackendInvariant)?;
        let sources = match selected_trace_info_sources(answer) {
            Ok(sources) => sources,
            Err(YieldingResumeFailure::Allocation) => {
                return Ok(YieldingBifStep::Yielded { reductions: 1 });
            }
            Err(error) => return Err(error),
        };
        let installed = if sources.is_empty() {
            context.return_term(&[], |builder, roots| {
                selected_trace_info_build(builder, roots, answer)
            })
        } else {
            context.return_owned_terms_build(sources, |builder, roots| {
                selected_trace_info_build(builder, roots, answer)
            })
        };
        match installed {
            Ok(()) => {}
            Err(YieldingResumeFailure::Allocation | YieldingResumeFailure::Build) => {
                return Ok(YieldingBifStep::Yielded { reductions: 1 });
            }
            Err(error) => return Err(error),
        }
        Ok(YieldingBifStep::Complete { reductions: 1 })
    }
}

enum SelectedTraceInfoTarget {
    Pid(DreamPid),
    Port(dreamvm_term::Port),
    Atom(Atom),
    Mfa {
        key: MfaKey,
        module: Atom,
        function: Atom,
        arity: Option<u32>,
    },
}

fn selected_trace_info_target(
    value: TermRef<'_>,
    has_session: bool,
) -> Result<SelectedTraceInfoTarget, ExceptionSpec> {
    if let Some(pid) = value
        .with_pid(Clone::clone)
        .map_err(selected_monitor_projection)?
    {
        return Ok(SelectedTraceInfoTarget::Pid(pid));
    }
    if let Some(port) = value.as_port().map_err(selected_monitor_projection)? {
        return Ok(SelectedTraceInfoTarget::Port(port));
    }
    if let Some(atom) = value.as_atom().map_err(selected_monitor_projection)? {
        if has_session {
            if !matches!(
                atom.as_str(),
                "new" | "new_processes" | "new_ports" | "on_load" | "send" | "receive" | "system"
            ) {
                return Err(ExceptionSpec::BadOption);
            }
        } else if !matches!(
            atom.as_str(),
            "any" | "new" | "new_processes" | "new_ports" | "on_load" | "send" | "receive"
        ) {
            return Err(ExceptionSpec::BadOption);
        }
        return Ok(SelectedTraceInfoTarget::Atom(atom));
    }
    match value.tuple_arity().map_err(selected_monitor_projection)? {
        Some(3) => {}
        None => return Err(ExceptionSpec::BadOption),
        _ => return Err(ExceptionSpec::Badarg),
    }
    let module = value
        .with_tuple_element(0, |child| child.as_atom())
        .map_err(selected_monitor_projection)?
        .ok_or(ExceptionSpec::Badarg)?
        .map_err(selected_monitor_projection)?
        .ok_or(ExceptionSpec::Badarg)?;
    let function = value
        .with_tuple_element(1, |child| child.as_atom())
        .map_err(selected_monitor_projection)?
        .ok_or(ExceptionSpec::Badarg)?
        .map_err(selected_monitor_projection)?
        .ok_or(ExceptionSpec::Badarg)?;
    let arity = value
        .with_tuple_element(2, |child| child.as_small())
        .map_err(selected_monitor_projection)?
        .flatten()
        .ok_or(ExceptionSpec::Badarg)?;
    let arity = u32::try_from(arity).ok();
    Ok(SelectedTraceInfoTarget::Mfa {
        key: MfaKey {
            module: module.as_str().into(),
            function: function.as_str().into(),
            arity: arity.unwrap_or(u32::MAX),
        },
        module,
        function,
        arity,
    })
}

fn selected_trace_info_query<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
    scoped: bool,
) -> NativeOutcome<'call> {
    let offset = usize::from(scoped);
    let session = if scoped {
        let session_res = args
            .with_term_ref(0, |value| {
                if value
                    .as_atom()
                    .map_err(selected_monitor_projection)?
                    .is_some_and(|atom| atom.as_str() == "any")
                {
                    return Ok(None);
                }
                let specifier = if value
                    .as_atom()
                    .map_err(selected_monitor_projection)?
                    .is_some_and(|atom| atom.as_str() == "legacy")
                {
                    SelectedMonitorSessionSpecifier::Legacy
                } else {
                    let argument = value
                        .with_joined(selected_session_argument)
                        .map_err(selected_monitor_projection)?
                        .ok_or(ExceptionSpec::Session)?;
                    SelectedMonitorSessionSpecifier::Custom(argument)
                };
                process
                    .with_trace_info_snapshot(|sessions| {
                        selected_trace_info_pin_sessions(call, sessions)?;
                        selected_live_monitor_session(sessions, specifier)
                            .map(|(id, _)| Some(id))
                            .ok_or(ExceptionSpec::Session)
                    })
                    .ok_or(ExceptionSpec::SystemLimit)?
            })
            .map_err(|_| ExceptionSpec::RustPanic)
            .and_then(|result| result);
        match session_res {
            Ok(session) => session,
            Err(error) => return selected_monitor_raise(call, error),
        }
    } else {
        Some(SESSION_DEFAULT)
    };

    let target = match args.with_term_ref(offset, |value| {
        selected_trace_info_target(value, session.is_some())
    }) {
        Ok(Ok(target)) => target,
        Ok(Err(error)) => return selected_monitor_raise(call, error),
        Err(_) => return selected_monitor_raise(call, ExceptionSpec::RustPanic),
    };

    if let SelectedTraceInfoTarget::Atom(atom) = &target
        && atom.as_str() == "system"
        && session.is_some()
    {
        let is_all = args
            .with_term_ref(offset + 1, |value| {
                value
                    .as_atom()
                    .map(|atom| atom.is_some_and(|atom| atom.as_str() == "all"))
            })
            .unwrap_or(Ok(false))
            .unwrap_or(false);
        if !is_all {
            return selected_monitor_raise(call, ExceptionSpec::BadOption);
        }
    }

    let item = match args.with_term_ref(offset + 1, |value| value.as_atom()) {
        Ok(Ok(Some(item))) => item,
        Ok(Ok(None)) => return selected_monitor_raise(call, ExceptionSpec::Badarg),
        _ => return selected_monitor_raise(call, ExceptionSpec::RustPanic),
    };

    if session.is_none() && item.as_str() != "session" {
        return selected_monitor_raise(call, ExceptionSpec::Badarg);
    }
    if !selected_trace_info_valid_item(&target, item.as_str(), session.is_some()) {
        return selected_monitor_raise(call, ExceptionSpec::Badarg);
    }
    if let SelectedTraceInfoTarget::Pid(pid) = &target {
        if !matches!(
            (session, item.as_str()),
            (Some(_), "flags" | "tracer") | (None, "session")
        ) {
            return selected_monitor_raise(call, ExceptionSpec::Badarg);
        }
        if !process.is_local_pid(pid) {
            if !process.is_local_node(&pid.node_atom()) {
                return selected_monitor_raise(call, ExceptionSpec::BadOption);
            }
            return NativeOutcome::YieldingBifStart(YieldingBifStart::new(SelectedTraceInfoSeed {
                answer: Some(SelectedTraceInfoAnswer::Undefined),
                wait: None,
                item,
            }));
        }
        let wait = match process.select_introspection(
            pid.clone(),
            dreamvm_process::SelectedIntrospectRequest::TraceInfo { session },
        ) {
            Ok(wait) => wait,
            Err(()) => return selected_monitor_raise(call, ExceptionSpec::RustPanic),
        };
        return NativeOutcome::YieldingBifStart(YieldingBifStart::new(SelectedTraceInfoSeed {
            answer: None,
            wait: Some(wait),
            item,
        }));
    }
    let exists = match &target {
        SelectedTraceInfoTarget::Mfa {
            module,
            function,
            arity: Some(arity),
            ..
        } => {
            if crate::process::is_builtin_atoms(module, function, *arity) {
                true
            } else {
                match process.trace_info_function_exists(module, function, *arity) {
                    Some(exists) => exists,
                    None => return selected_monitor_raise(call, ExceptionSpec::SystemLimit),
                }
            }
        }
        SelectedTraceInfoTarget::Mfa { arity: None, .. } => false,
        _ => true,
    };
    let port_alive = if let SelectedTraceInfoTarget::Port(port) = &target {
        if port.local_parts(process.identity_domain()).is_none() {
            return selected_monitor_raise(call, ExceptionSpec::BadOption);
        }
        match process.trace_info_port_alive(port) {
            Some(alive) => alive,
            None => return selected_monitor_raise(call, ExceptionSpec::SystemLimit),
        }
    } else {
        true
    };
    let answer = process
        .with_trace_info_snapshot(|map| -> Result<SelectedTraceInfoAnswer, ExceptionSpec> {
            let empty = TraceRegistry::default();
            let registry = if let Some(id) = session {
                Some(
                    map.get(id)
                        .or_else(|| (id == SESSION_DEFAULT).then_some(&empty))
                        .ok_or(ExceptionSpec::Badarg)?,
                )
            } else {
                None
            };
            match target {
                SelectedTraceInfoTarget::Port(port) => {
                    if !matches!(
                        (session, item.as_str()),
                        (Some(_), "flags" | "tracer") | (None, "session")
                    ) {
                        return Err(ExceptionSpec::Badarg);
                    }
                    if !port_alive {
                        return Ok(SelectedTraceInfoAnswer::Undefined);
                    }
                    if session.is_none() {
                        selected_trace_info_pin_sessions(call, map)?;
                    }
                    Ok(SelectedTraceInfoAnswer::Process {
                        item: item.clone(),
                        snapshot: dreamvm_resources::ResidentTraceInfoSnapshot {
                            flags: registry
                                .and_then(|registry| registry.selected_port_tracees.get(&port))
                                .map_or(0, |(flags, _, _)| *flags),
                            tracer: registry
                                .and_then(|registry| registry.selected_port_tracees.get(&port))
                                .and_then(|(_, association, _)| association.destination())
                                .map(selected_trace_info_destination),
                            sessions: if session.is_none() {
                                selected_trace_info_sessions(map, |_, registry| {
                                    registry.selected_port_tracees.contains_key(&port)
                                })?
                            } else {
                                Vec::new()
                            },
                        },
                    })
                }
                SelectedTraceInfoTarget::Mfa { key, .. } => {
                    if let Some(registry) = registry {
                        if !MFA_TRACE_INFO_ITEMS.contains(&item.as_str()) {
                            return Err(ExceptionSpec::Badarg);
                        }
                        if !exists {
                            return Ok(SelectedTraceInfoAnswer::UndefinedItem(item.clone()));
                        }
                        Ok(SelectedTraceInfoAnswer::Function {
                            item: item.clone(),
                            snapshot: selected_function_trace_info(registry, &key, item.as_str())?,
                        })
                    } else {
                        if item.as_str() != "session" {
                            return Err(ExceptionSpec::Badarg);
                        }
                        selected_trace_info_pin_sessions(call, map)?;
                        Ok(SelectedTraceInfoAnswer::Sessions(
                            selected_trace_info_sessions(map, |_, registry| {
                                selected_trace_info_pattern(registry, &key).is_some()
                                    || profile_pattern_is_installed(
                                        &registry.call_count_patterns,
                                        &key,
                                    )
                                    || profile_pattern_is_installed(
                                        &registry.call_time_patterns,
                                        &key,
                                    )
                                    || profile_pattern_is_installed(
                                        &registry.call_memory_patterns,
                                        &key,
                                    )
                            })?,
                        ))
                    }
                }
                SelectedTraceInfoTarget::Atom(atom) if session.is_none() => {
                    if item.as_str() != "session" {
                        return Err(ExceptionSpec::Badarg);
                    }
                    if !matches!(
                        atom.as_str(),
                        "any"
                            | "new"
                            | "new_processes"
                            | "new_ports"
                            | "send"
                            | "receive"
                            | "on_load"
                    ) {
                        return Err(ExceptionSpec::Badarg);
                    }
                    selected_trace_info_pin_sessions(call, map)?;
                    let mut sessions = selected_trace_info_sessions(map, |_, registry| match atom
                        .as_str()
                    {
                        "any" => true,
                        "new" | "new_processes" => registry.selected_new_process_trace.is_some(),
                        "new_ports" => registry.selected_new_port_trace.is_some(),
                        "send" => registry.send_tracing.on,
                        "receive" => registry.recv_tracing.on,
                        "on_load" => registry.on_load.is_on,
                        _ => false,
                    })?;
                    if !matches!(
                        atom.as_str(),
                        "any"
                            | "new"
                            | "new_processes"
                            | "new_ports"
                            | "send"
                            | "receive"
                            | "on_load"
                    ) {
                        return Err(ExceptionSpec::Badarg);
                    }
                    if matches!(atom.as_str(), "any" | "send" | "receive")
                        && !sessions.iter().any(|(_, id)| id.is_none())
                    {
                        sessions.push((Atom::known("legacy"), None));
                    }
                    Ok(SelectedTraceInfoAnswer::Sessions(sessions))
                }
                SelectedTraceInfoTarget::Atom(atom) => {
                    let registry = registry.ok_or(ExceptionSpec::RustPanic)?;
                    match atom.as_str() {
                        "new" | "new_processes" | "new_ports" => {
                            if !matches!(item.as_str(), "flags" | "tracer") {
                                return Err(ExceptionSpec::Badarg);
                            }
                            let (flags, tracer) = if atom.as_str() == "new_ports" {
                                registry
                                    .selected_new_port_trace
                                    .as_ref()
                                    .map(|(flags, association)| {
                                        (
                                            *flags,
                                            association
                                                .destination()
                                                .map(selected_trace_info_destination),
                                        )
                                    })
                                    .unwrap_or((0, None))
                            } else {
                                registry
                                    .selected_new_process_trace
                                    .as_ref()
                                    .map(|(flags, association)| {
                                        (
                                            *flags,
                                            association
                                                .destination()
                                                .map(selected_trace_info_destination),
                                        )
                                    })
                                    .unwrap_or((0, None))
                            };
                            Ok(SelectedTraceInfoAnswer::Process {
                                item: item.clone(),
                                snapshot: dreamvm_resources::ResidentTraceInfoSnapshot {
                                    flags,
                                    tracer,
                                    sessions: Vec::new(),
                                },
                            })
                        }
                        "send" | "receive" => {
                            if item.as_str() != "match_spec" {
                                return Err(ExceptionSpec::Badarg);
                            }
                            let event = if atom.as_str() == "send" {
                                &registry.send_tracing
                            } else {
                                &registry.recv_tracing
                            };
                            Ok(SelectedTraceInfoAnswer::Event {
                                on: event.on,
                                source: event
                                    .match_spec
                                    .as_ref()
                                    .map(|source| source.source_for_trace_info()),
                            })
                        }
                        "on_load" => {
                            if registry.on_load.is_on
                                && !MFA_TRACE_INFO_ITEMS.contains(&item.as_str())
                            {
                                return Err(ExceptionSpec::Badarg);
                            }
                            Ok(SelectedTraceInfoAnswer::Function {
                                item: item.clone(),
                                snapshot: selected_on_load_trace_info(
                                    &registry.on_load,
                                    item.as_str(),
                                ),
                            })
                        }
                        "system" => Ok(SelectedTraceInfoAnswer::System(
                            registry.system_monitor.clone(),
                        )),
                        _ => Err(ExceptionSpec::Badarg),
                    }
                }
                SelectedTraceInfoTarget::Pid(_) => Err(ExceptionSpec::RustPanic),
            }
        })
        .ok_or(ExceptionSpec::SystemLimit)
        .and_then(|answer| answer);
    match answer {
        Ok(answer) => {
            NativeOutcome::YieldingBifStart(YieldingBifStart::new(SelectedTraceInfoSeed {
                answer: Some(answer),
                wait: None,
                item,
            }))
        }
        Err(error) => selected_monitor_raise(call, error),
    }
}

/// Read one exact legacy trace state through the selected destination builder.
/// Invalid tracees and invalid items retain their distinct OTP diagnostics.

#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "trace_info",
    arity = 2,
    cost = 2,
    wants_process = true
)]
pub fn bif_erlang_trace_info_selected<'call>(
    _caller: &dreamvm_term::Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> NativeOutcome<'call> {
    selected_trace_info_query(call, args, process, false)
}

/// Read one exact legacy trace state through the selected destination builder.

#[dreamvm_bif_macro::bif(
    module = "erts_internal",
    name = "trace_info",
    arity = 2,
    cost = 2,
    wants_process = true
)]
pub fn bif_erts_internal_trace_info_2_selected<'call>(
    _caller: &dreamvm_term::Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> NativeOutcome<'call> {
    selected_trace_info_query(call, args, process, false)
}

/// Read one live session's state, or enumerate exact matching sessions.

#[dreamvm_bif_macro::bif(
    module = "erts_internal",
    name = "trace_info",
    arity = 3,
    cost = 2,
    wants_process = true
)]
pub fn bif_erts_internal_trace_info_3_selected<'call>(
    _caller: &dreamvm_term::Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> NativeOutcome<'call> {
    selected_trace_info_query(call, args, process, true)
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
    let reference = process.mint_reference();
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

/// Build OTP's fixed-order read-back without borrowing a process heap.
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
pub fn retire_selected_system_profile_target_on(
    vm: &crate::vm_registries::VmRegistries,
    target: &SelectedSystemProfileTarget,
) {
    let mut guard = vm
        .system_profile
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if guard
        .as_ref()
        .is_some_and(|config| &config.target == target)
    {
        *guard = None;
        vm.system_profile_active.store(false, Ordering::Relaxed);
    }
}

/// Selected `erlang:system_profile/0` reads the one typed VM setting.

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

struct SelectedSystemProfileSeed {
    vm: Arc<crate::vm_registries::VmRegistries>,
    target: Option<SelectedSystemProfileTarget>,
}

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

#[derive(Clone, Copy)]
enum SelectedSystemProfilePhase {
    Options,
    Settle,
    Badarg,
}

struct SelectedSystemProfileContinuation {
    vm: Arc<crate::vm_registries::VmRegistries>,
    target: Option<SelectedSystemProfileTarget>,
    options: YieldingRootId,
    pending_head: Option<YieldingRootId>,
    config: Option<SelectedSystemProfileConfig>,
    phase: SelectedSystemProfilePhase,
}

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
        let plan = dreamvm_term::PreparedTermBuildPlan::build(0, |builder, roots| {
            debug_assert!(roots.is_empty());
            let result = selected_build_system_profile(builder, guard.as_ref())?;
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

fn selected_monitor_projection(
    error: dreamvm_term::RegionSetTermProjectionRejection,
) -> ExceptionSpec {
    match error {
        dreamvm_term::RegionSetTermProjectionRejection::Allocation => ExceptionSpec::SystemLimit,
        _ => ExceptionSpec::RustPanic,
    }
}

fn yielding_monitor_uint(
    context: &mut YieldingResumeContext<'_>,
    root: YieldingRootId,
) -> Result<Option<u64>, YieldingResumeFailure> {
    Ok(match context.integer_sign_magnitude(root)? {
        dreamvm_term::RegionSetIntegerSignMagnitude::Nonnegative(value) => Some(value),
        _ => None,
    })
}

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

#[derive(Clone, Default)]
struct SelectedMonitorTouched {
    busy_port: bool,
    busy_dist_port: bool,
    long_gc: bool,
    long_schedule: bool,
    large_heap: bool,
    long_msgq: bool,
}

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

const SYSTEM_MONITOR_OPTIONS_PER_SLICE: usize = 64;

struct SelectedLegacySystemMonitorSeed {
    vm: Arc<crate::vm_registries::VmRegistries>,
    mode: SelectedMonitorMode,
    next: SystemMonitorSnapshot,
    clear: bool,
}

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

#[derive(Clone, Copy)]
enum SelectedMonitorPhase {
    Options,
    Settle,
    Badarg,
}

struct SelectedLegacySystemMonitorContinuation {
    vm: Arc<crate::vm_registries::VmRegistries>,
    mode: SelectedMonitorMode,
    next: SystemMonitorSnapshot,
    touched: SelectedMonitorTouched,
    options: YieldingRootId,
    pending_head: Option<YieldingRootId>,
    phase: SelectedMonitorPhase,
}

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
        if sessions.sessions.try_reserve(1).is_err() {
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
        if let SelectedMonitorMode::Replace { .. } = &self.mode
            && let Some(receiver) = self.next.pid.as_ref()
        {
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
        let feature_mask = sessions.sessions.values().fold(0, |mask, session| {
            mask | system_monitor_snapshot_mask(&session.system_monitor)
        });
        self.vm
            .system_monitor_features
            .store(feature_mask, Ordering::Relaxed);
        self.vm.refresh_active_trace_counters(&sessions);
        Ok(YieldingBifStep::Complete { reductions })
    }
}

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

fn selected_build_monitor_options_list<'build>(
    builder: &mut dreamvm_term::TermBuilder<'build>,
    snapshot: &SystemMonitorSnapshot,
) -> Result<dreamvm_term::BuiltTerm<'build>, dreamvm_term::RegionSetTermBuildRejection> {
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
    Ok(options)
}

fn selected_build_monitor_snapshot<'build>(
    builder: &mut dreamvm_term::TermBuilder<'build>,
    snapshot: &SystemMonitorSnapshot,
) -> Result<dreamvm_term::BuiltTerm<'build>, dreamvm_term::RegionSetTermBuildRejection> {
    let Some(pid) = snapshot.pid.as_ref() else {
        return builder.atom(Atom::known("undefined"));
    };
    let options = selected_build_monitor_options_list(builder, snapshot)?;
    let receiver = builder.pid(pid.clone())?;
    builder.tuple(&[receiver, options])
}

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

fn selected_monitor_raise<'call>(
    call: &mut NativeCall<'call>,
    error: ExceptionSpec,
) -> NativeOutcome<'call> {
    call.raise(error)
        .expect("a rejected monitor input leaves its exception terminal available")
}

/// Selected private OTP legacy monitor reader used by
/// `erlang:system_monitor/0` in the loaded wrapper.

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
        let sessions = trace_sessions_read(&vm);
        let resolved = match selected_retained_monitor_session(call, &sessions, specifier) {
            Ok(resolved) => resolved,
            Err(error) => {
                drop(sessions);
                return selected_monitor_raise(call, selected_monitor_custody_error(error));
            }
        };
        let Some((id, _handle)) = resolved else {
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
        let sessions = trace_sessions_read(&vm);
        let resolved = match selected_retained_monitor_session(call, &sessions, specifier) {
            Ok(resolved) => resolved,
            Err(error) => {
                drop(sessions);
                return selected_monitor_raise(call, selected_monitor_custody_error(error));
            }
        };
        let Some(resolved) = resolved else {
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

/// Copy every session under one lock for a scheduler event. A session with no
/// receiver can still retain message-queue edge state while its limits remain
/// configured. The caller releases the trace owner before publication.
///
/// # Errors
///
/// Returns an allocation failure if the complete session snapshot cannot be reserved.
pub fn system_monitor_sessions_on(
    vm: &crate::vm_registries::VmRegistries,
) -> Result<Vec<(u64, SystemMonitorSnapshot)>, SystemMonitorSnapshotAllocationFailure> {
    let sessions = trace_sessions_read(vm);
    let mut active = Vec::new();
    active
        .try_reserve(sessions.sessions.len())
        .map_err(|_| SystemMonitorSnapshotAllocationFailure)?;
    for (id, session) in &sessions.sessions {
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
pub fn system_monitor_msgq_edges_on(vm: &crate::vm_registries::VmRegistries) -> bool {
    if vm.active_sysmon_msgq_sessions.load(Ordering::Acquire) == 0 {
        return false;
    }
    trace_sessions_read(vm)
        .sessions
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
    let mut sessions = trace_sessions_write(vm);
    let mut changed = false;
    for session in sessions.sessions.values_mut() {
        if session.system_monitor.pid.as_ref() == Some(exiting) {
            session.system_monitor.pid = None;
            changed = true;
        }
    }
    if changed {
        let feature_mask = sessions.sessions.values().fold(0, |mask, session| {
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

// ---------------------------------------------------------------------------
// Trace timestamps (observability O2)
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// emit_call_event -- called by the interpreter's call hook
// ---------------------------------------------------------------------------

/// Fallback registry keys that can cover a concrete `(module, function, arity)`
/// after its exact key has been checked.
///
/// Most-specific fallback wins: the arity wildcard, the function wildcard,
/// then the global catch-all (`{'_','_','_'}`). A narrow disabled or paused
/// entry therefore continues to override a broader active wildcard while
/// retaining the broader pattern for sibling functions.
fn covering_call_count_keys(concrete: &MfaKey) -> [MfaKey; 3] {
    [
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
/// scans `function_at_ip` only to feed [`admit_selected_call_profiles`]. Both
/// the name allocations and the O(n) lookup are pure tax on a non-traced hot
/// loop (e.g. `fib/1`, which is one `call` per recursion and runs 2^N times).
/// This probe lets that arm skip the whole block when no call_count session is
/// active -- the same `sessions_with_call_count == 0` fast-path
/// [`admit_selected_call_profiles`] checks internally, exposed so the *caller*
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
    /// At least one trace session has a call-time pattern installed.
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

#[derive(Debug, Clone, Copy)]
enum SelectedCallProfileKind {
    Time,
    Memory,
}

/// Previous instrumented function for one exact session and profile class.
/// This contains only scalar code names, never resident words or tracer state.
#[derive(Debug)]
#[doc(hidden)]
pub struct SelectedCallTimeReturnMark {
    session_id: u64,
    kind: SelectedCallProfileKind,
    entered: MfaKey,
    incarnation: core::num::NonZeroU64,
    previous: Option<(MfaKey, core::num::NonZeroU64)>,
}

/// Admit all counter storage before advancing one successful call's profiles.
/// Count is independent of process tracing; time and memory require this session's call
/// association. Returned marks belong to the existing call/return frame.
#[doc(hidden)]
pub fn admit_selected_call_profiles(
    vm: &crate::vm_registries::VmRegistries,
    pid: &DreamPid,
    process_flags: u32,
    module: &str,
    function: &str,
    arity: u32,
    invocation: (core::num::NonZeroU64, u64),
) -> Result<Vec<SelectedCallTimeReturnMark>, std::collections::TryReserveError> {
    fn key(
        module: &str,
        function: &str,
        arity: u32,
    ) -> Result<MfaKey, std::collections::TryReserveError> {
        let mut m = String::new();
        m.try_reserve_exact(module.len())?;
        m.push_str(module);
        let mut f = String::new();
        f.try_reserve_exact(function.len())?;
        f.push_str(function);
        Ok(MfaKey {
            module: m,
            function: f,
            arity,
        })
    }
    let (incarnation, now_words) = invocation;
    struct Row {
        session: u64,
        count: Option<MfaKey>,
        memory: Option<(
            MfaKey,
            MfaKey,
            std::collections::HashMap<DreamPid, dreamvm_trace::registry::CallMemoryAcc>,
        )>,
        time: Option<(
            MfaKey,
            MfaKey,
            std::collections::HashMap<DreamPid, dreamvm_trace::registry::CallTimeAcc>,
        )>,
    }
    let mut marks = Vec::new();
    if vm.sessions_with_call_count.load(Ordering::Relaxed) == 0
        && vm.sessions_with_call_time.load(Ordering::Relaxed) == 0
        && vm.sessions_with_call_memory.load(Ordering::Relaxed) == 0
    {
        return Ok(marks);
    }
    let concrete = key(module, function, arity)?;
    let mut sessions = vm.trace_write();
    let mut rows = Vec::new();
    rows.try_reserve_exact(sessions.sessions.len())?;
    for (session, registry) in &mut sessions.sessions {
        let count = if profile_pattern_is_active(&registry.call_count_patterns, &concrete) {
            registry.call_counts.try_reserve(1)?;
            Some(key(module, function, arity)?)
        } else {
            None
        };
        let time = if process_flags & trace_flags::TRACE_CALLS != 0
            && registry
                .selected_tracees
                .get(pid)
                .is_some_and(|(flags, _, _)| flags & trace_flags::TRACE_CALLS != 0)
            && profile_pattern_is_active(&registry.call_time_patterns, &concrete)
        {
            registry.call_times.try_reserve(1)?;
            registry.call_time_cursors.try_reserve(1)?;
            // Canonical PID hashing and equality use immutable identity fields.
            #[allow(clippy::mutable_key_type)]
            let mut fresh = std::collections::HashMap::new();
            if let Some(values) = registry.call_times.get_mut(&concrete) {
                values.try_reserve(1)?;
            } else {
                fresh.try_reserve(1)?;
            }
            let previous = registry
                .call_time_cursors
                .get(pid)
                .map(|frame| {
                    key(&frame.mfa.module, &frame.mfa.function, frame.mfa.arity)
                        .map(|mfa| (mfa, frame.incarnation))
                })
                .transpose()?;
            marks.try_reserve(1)?;
            marks.push(SelectedCallTimeReturnMark {
                session_id: *session,
                kind: SelectedCallProfileKind::Time,
                entered: key(module, function, arity)?,
                incarnation,
                previous,
            });
            Some((
                key(module, function, arity)?,
                key(module, function, arity)?,
                fresh,
            ))
        } else {
            None
        };
        let memory = if process_flags & trace_flags::TRACE_CALLS != 0
            && registry
                .selected_tracees
                .get(pid)
                .is_some_and(|(flags, _, _)| flags & trace_flags::TRACE_CALLS != 0)
            && profile_pattern_is_active(&registry.call_memory_patterns, &concrete)
        {
            registry.call_memories.try_reserve(1)?;
            registry.call_memory_cursors.try_reserve(1)?;
            // Canonical PID hashing and equality use immutable identity fields.
            #[allow(clippy::mutable_key_type)]
            let mut fresh = std::collections::HashMap::new();
            if let Some(values) = registry.call_memories.get_mut(&concrete) {
                values.try_reserve(1)?;
            } else {
                fresh.try_reserve(1)?;
            }
            let previous = registry
                .call_memory_cursors
                .get(pid)
                .map(|frame| {
                    key(&frame.mfa.module, &frame.mfa.function, frame.mfa.arity)
                        .map(|mfa| (mfa, frame.incarnation))
                })
                .transpose()?;
            marks.try_reserve(1)?;
            marks.push(SelectedCallTimeReturnMark {
                session_id: *session,
                kind: SelectedCallProfileKind::Memory,
                entered: key(module, function, arity)?,
                incarnation,
                previous,
            });
            Some((
                key(module, function, arity)?,
                key(module, function, arity)?,
                fresh,
            ))
        } else {
            None
        };
        rows.push(Row {
            session: *session,
            count,
            time,
            memory,
        });
    }
    let now = monotonic_micros();
    for row in rows {
        let registry = sessions
            .sessions
            .get_mut(&row.session)
            .expect("admitted session remains locked");
        if let Some(count) = row.count {
            let value = registry.call_counts.entry(count).or_default();
            *value = value.saturating_add(1);
        }
        if let Some((acc_key, cursor_key, fresh)) = row.time {
            call_time_flush_cursor(registry, pid, now);
            let value = registry
                .call_times
                .entry(acc_key)
                .or_insert(fresh)
                .entry(pid.clone())
                .or_default();
            value.count = value.count.saturating_add(1);
            registry.call_time_cursors.insert(
                pid.clone(),
                CallTimeFrame {
                    mfa: cursor_key,
                    incarnation,
                    entered_us: now,
                },
            );
        }
        if let Some((acc_key, cursor_key, fresh)) = row.memory {
            call_memory_flush_cursor(registry, pid, now_words);
            let value = registry
                .call_memories
                .entry(acc_key)
                .or_insert(fresh)
                .entry(pid.clone())
                .or_default();
            value.count = value.count.saturating_add(1);
            registry.call_memory_cursors.insert(
                pid.clone(),
                CallMemoryFrame {
                    mfa: cursor_key,
                    incarnation,
                    entered_words: now_words,
                },
            );
        }
    }
    Ok(marks)
}

/// Consume the existing return trap without incrementing its caller's count.
/// Removed sessions, reset cursors and disabled previous functions are not
/// revived by an older frame. Names are moved into an existing cursor seat.
#[doc(hidden)]
pub fn restore_selected_call_profiles(
    vm: &crate::vm_registries::VmRegistries,
    pid: &DreamPid,
    marks: &mut Vec<SelectedCallTimeReturnMark>,
    now_words: u64,
) {
    if marks.is_empty() {
        return;
    }
    let now = monotonic_micros();
    let mut sessions = vm.trace_write();
    for mark in marks.drain(..).rev() {
        let Some(registry) = sessions.sessions.get_mut(&mark.session_id) else {
            continue;
        };
        if matches!(mark.kind, SelectedCallProfileKind::Memory) {
            if !registry.call_memory_cursors.get(pid).is_some_and(|frame| {
                frame.mfa == mark.entered && frame.incarnation == mark.incarnation
            }) {
                continue;
            }
            call_memory_flush_cursor(registry, pid, now_words);
            match mark.previous {
                Some((previous, incarnation))
                    if profile_pattern_is_installed(&registry.call_memory_patterns, &previous) =>
                {
                    let frame = registry
                        .call_memory_cursors
                        .get_mut(pid)
                        .expect("checked cursor remains locked");
                    frame.mfa = previous;
                    frame.incarnation = incarnation;
                    frame.entered_words = now_words;
                }
                _ => {
                    registry.call_memory_cursors.remove(pid);
                }
            }
            continue;
        }
        if !registry
            .call_time_cursors
            .get(pid)
            .is_some_and(|frame| frame.mfa == mark.entered && frame.incarnation == mark.incarnation)
        {
            continue;
        }
        call_time_flush_cursor(registry, pid, now);
        match mark.previous {
            Some((previous, incarnation))
                if profile_pattern_is_installed(&registry.call_time_patterns, &previous) =>
            {
                let frame = registry
                    .call_time_cursors
                    .get_mut(pid)
                    .expect("checked cursor remains locked");
                frame.mfa = previous;
                frame.incarnation = incarnation;
                frame.entered_us = now;
            }
            _ => {
                registry.call_time_cursors.remove(pid);
            }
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
/// currently-active MFA's accumulator. Selected admission flushes the prior
/// interval; exact return marks restore its previous cursor.
/// The `call_memory` analogue of [`call_time_flush_cursor`].
fn call_memory_flush_cursor(reg: &mut TraceRegistry, pid: &DreamPid, now_words: u64) {
    if let Some(frame) = reg.call_memory_cursors.get(pid) {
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

/// Exact slot accounting for the existing call-time cursors.
///
/// Schedule-in resets the open timestamp; schedule-out charges only execution
/// in this slot. The guard also closes the interval during slot unwinding.
/// OTP: `beam_bp.c::erts_schedule_time_break`.
#[doc(hidden)]
pub struct SelectedCallTimeSlot {
    vm: std::sync::Arc<crate::vm_registries::VmRegistries>,
    pid: DreamPid,
}

impl SelectedCallTimeSlot {
    /// Begin accounting only when call-time tracing is enabled on the VM.
    #[inline]
    pub fn try_enter(
        vm: &std::sync::Arc<crate::vm_registries::VmRegistries>,
        pid: &DreamPid,
    ) -> Option<Self> {
        if vm.sessions_with_call_time.load(Ordering::Relaxed) == 0 {
            return None;
        }
        Some(Self::enter_slow(vm, pid))
    }

    #[cold]
    #[inline(never)]
    fn enter_slow(vm: &std::sync::Arc<crate::vm_registries::VmRegistries>, pid: &DreamPid) -> Self {
        Self::enter(std::sync::Arc::clone(vm), pid.clone())
    }

    /// Begin accounting for the exact VM and process admitted to this slot.
    pub fn enter(vm: std::sync::Arc<crate::vm_registries::VmRegistries>, pid: DreamPid) -> Self {
        if vm.sessions_with_call_time.load(Ordering::Relaxed) != 0 {
            let now = monotonic_micros();
            let mut sessions = vm.trace_write();
            for registry in sessions.sessions.values_mut() {
                if let Some(frame) = registry.call_time_cursors.get_mut(&pid) {
                    frame.entered_us = now;
                }
            }
        }
        Self { vm, pid }
    }
}

impl Drop for SelectedCallTimeSlot {
    fn drop(&mut self) {
        if self.vm.sessions_with_call_time.load(Ordering::Relaxed) == 0 {
            return;
        }
        let now = monotonic_micros();
        let mut sessions = self.vm.trace_write();
        for registry in sessions.sessions.values_mut() {
            call_time_flush_cursor(registry, &self.pid, now);
            if let Some(frame) = registry.call_time_cursors.get_mut(&self.pid) {
                frame.entered_us = now;
            }
        }
    }
}

/// Record a call-enter for `(pid, module, function, arity)` under any session
/// that has `call_memory` tracking covering that MFA, charging the process's
/// cumulative allocated-word count `now_words` so the heap WORDS allocated from
/// this entry until the *next* instrumented call in this pid is attributed to
/// this MFA.
///
fn call_time_flush_cursor(reg: &mut TraceRegistry, pid: &DreamPid, now: u64) {
    if let Some(frame) = reg.call_time_cursors.get(pid) {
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

// ---------------------------------------------------------------------------
// emit_return_to_event -- called by the interpreter's Return opcode hook
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// emit_return_from_event -- called by op_return when a frame was return-traced
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// emit_send_event -- called by the interpreter's op_send hook
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// emit_recv_event -- called when a message becomes visible in the mailbox
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// emit_spawn_event -- called by spawn BIFs after child PID is allocated
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// emit_exit_event -- called by the scheduler before exit_process
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// emit_gc_event -- called by the scheduler around gc_minor/gc_major
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// emit_proc_event -- procs sub-events (register/unregister/link/unlink/...)
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Helper: read (trace_flags, tracer) from a process without holding a borrow
// ---------------------------------------------------------------------------

/// Read `(trace_flags, tracer)` from `table[pid]`.
///
/// Returns `(0, None)` if the process is not in the table.  The caller can
/// use this to make a cheap flag check before constructing event terms.
#[inline]
pub fn process_trace_pair(
    table: &dreamvm_process::ResidentOps<'_, '_>,
    pid: &DreamPid,
) -> (u32, Option<DreamPid>) {
    // `effective_trace_flags` honors the `sensitive` process flag: a sensitive
    // tracee reports zero active trace flags, so every shared emission gate is
    // suppressed just as OTP does when `all_trace_flags` collapses to
    // `F_SENSITIVE`.
    table.process_trace_pair(pid)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod selected_profile_tests {
    use super::*;

    /// A child that inherits only one-shot bits keeps its tracer with no flags.
    /// Pinned OTP: `trace_info(Child, flags)` is `{flags, []}` and
    /// `trace_info(Child, tracer)` is the parent's tracer.
    #[test]
    fn trace_info_reads_back_a_tracer_with_no_flags() {
        use dreamvm_trace::registry::{
            SelectedTraceDestination, SelectedTraceeAssociation, SelectedTraceePublication,
        };
        let domain = dreamvm_term::VmIdentityDomain::new();
        let child = domain.mint_pid(3, 0).unwrap();
        let tracer = domain.mint_pid(2, 0).unwrap();
        let mut map = SessionMap::default();
        map.get_or_default_mut(SESSION_DEFAULT);
        let reservation = map.reserve_selected_tracee(SESSION_DEFAULT, 1).unwrap();
        map.publish_selected_tracee(
            &reservation,
            child.clone(),
            SelectedTraceePublication::Set {
                flags: 0,
                association: SelectedTraceeAssociation::Direct(SelectedTraceDestination::Process(
                    tracer.clone(),
                )),
            },
        )
        .unwrap();
        let snapshot =
            selected_process_trace_info_snapshot_map(&map, &child, Some(SESSION_DEFAULT)).unwrap();
        assert_eq!(snapshot.flags, 0);
        assert!(matches!(
            snapshot.tracer,
            Some(dreamvm_resources::ResidentTraceInfoTracer::Process(ref pid)) if *pid == tracer
        ));
    }

    /// A session whose last strong handle is gone stays in the map until the
    /// run loop drains its retirement; a listing must treat it as absent.
    #[test]
    fn session_listing_skips_a_row_awaiting_retirement() {
        let mut map = SessionMap::default();
        map.get_or_default_mut(SESSION_DEFAULT);
        map.sessions.insert(
            7,
            TraceRegistry {
                selected_session_handle: Some(std::sync::Weak::new()),
                ..TraceRegistry::default()
            },
        );
        let sessions = selected_trace_info_sessions(&map, |_, _| true).expect("listing succeeds");
        assert_eq!(sessions, [(Atom::known("legacy"), None)]);
    }

    #[test]
    fn stale_same_mfa_time_return_preserves_restarted_invocation() {
        let domain = dreamvm_term::VmIdentityDomain::new();
        let pid = domain.mint_pid(1, 0).expect("local tracee");
        let tracer = domain.mint_pid(2, 0).expect("local tracer");
        let vm = crate::vm_registries::VmRegistries::with_spawn_defaults_environment_and_identity(
            Arc::new(dreamvm_process::SpawnDefaultsStore::new()),
            Arc::new(dreamvm_resources::env_store::EnvStore::default()),
            domain,
        )
        .expect("qualified test VM clock");
        {
            let mut sessions = vm.trace_write();
            let reservation = sessions
                .reserve_selected_tracee(SESSION_DEFAULT, 1)
                .expect("tracee reservation");
            assert!(
                sessions
                    .publish_selected_tracee(
                        &reservation,
                        pid.clone(),
                        dreamvm_trace::registry::SelectedTraceePublication::Set {
                            flags: trace_flags::TRACE_CALLS,
                            association: dreamvm_trace::registry::SelectedTraceeAssociation::Direct(
                                SelectedTraceDestination::Process(tracer),
                            ),
                        },
                    )
                    .is_ok()
            );
        }
        let module = Atom::known("selected_profile_nonce_probe");
        let function = Atom::known("work");
        let key = MfaKey {
            module: module.as_str().to_owned(),
            function: function.as_str().to_owned(),
            arity: 0,
        };
        // Use the actual selected publication preparation and restart path.
        let publish = |operation| {
            let mut preparation = SelectedTraceCallPatternPreparation::default();
            assert!(
                preparation
                    .resume(&[(module.clone(), function.clone(), 0)], 64, |_| {})
                    .expect("function-row preparation")
            );
            assert!(
                publish_selected_call_pattern_options_if_generation(
                    &vm,
                    selected_trace_pattern_generation(&vm),
                    SESSION_DEFAULT,
                    (
                        key.clone(),
                        SelectedTraceCallPatternOptions {
                            call_time: Some(operation),
                            ..Default::default()
                        },
                        None,
                    ),
                    &mut preparation,
                    SelectedTracePatternPublication::Enable,
                    |_| {},
                )
                .is_ok()
            );
        };
        publish(SelectedCallCountOperation::Enable);
        let mut old = admit_selected_call_profiles(
            &vm,
            &pid,
            trace_flags::TRACE_CALLS,
            module.as_str(),
            function.as_str(),
            0,
            (core::num::NonZeroU64::new(1).expect("first invocation"), 0),
        )
        .expect("first profile admission");
        assert_eq!(old.len(), 1);
        publish(SelectedCallCountOperation::Restart);
        let mut current = admit_selected_call_profiles(
            &vm,
            &pid,
            trace_flags::TRACE_CALLS,
            module.as_str(),
            function.as_str(),
            0,
            (core::num::NonZeroU64::new(2).expect("second invocation"), 0),
        )
        .expect("restarted profile admission");
        assert_eq!(current.len(), 1);
        let before = {
            let sessions = vm.trace.read().expect("profile snapshot");
            sessions
                .get(SESSION_DEFAULT)
                .expect("default session")
                .call_times[&key][&pid]
        };
        assert_eq!(before.count, 1);
        restore_selected_call_profiles(&vm, &pid, &mut old, 0);
        assert!(old.is_empty());
        {
            let sessions = vm.trace.read().expect("stale-return snapshot");
            let registry = sessions.get(SESSION_DEFAULT).expect("default session");
            assert_eq!(registry.call_time_cursors[&pid].incarnation.get(), 2);
            assert_eq!(registry.call_time_cursors[&pid].mfa, key);
            assert_eq!(registry.call_times[&key][&pid], before);
        }
        restore_selected_call_profiles(&vm, &pid, &mut current, 0);
        assert!(current.is_empty());
        let sessions = vm.trace.read().expect("completed-return snapshot");
        let registry = sessions.get(SESSION_DEFAULT).expect("default session");
        assert!(!registry.call_time_cursors.contains_key(&pid));
        assert_eq!(registry.call_times[&key][&pid].count, 1);
    }

    #[test]
    fn count_only_profile_admits_without_tracee_association_or_return_marks() {
        let domain = dreamvm_term::VmIdentityDomain::new();
        let pid = domain.mint_pid(1, 0).expect("local caller");
        let vm = crate::vm_registries::VmRegistries::with_spawn_defaults_environment_and_identity(
            Arc::new(dreamvm_process::SpawnDefaultsStore::new()),
            Arc::new(dreamvm_resources::env_store::EnvStore::default()),
            domain,
        )
        .expect("qualified test VM clock");
        let module = Atom::known("selected_profile_count_only_probe");
        let function = Atom::known("work");
        let key = MfaKey {
            module: module.as_str().to_owned(),
            function: function.as_str().to_owned(),
            arity: 0,
        };
        let mut preparation = SelectedTraceCallPatternPreparation::default();
        assert!(
            preparation
                .resume(&[(module.clone(), function.clone(), 0)], 64, |_| {})
                .expect("function-row preparation")
        );
        assert!(
            publish_selected_call_pattern_options_if_generation(
                &vm,
                selected_trace_pattern_generation(&vm),
                SESSION_DEFAULT,
                (
                    key.clone(),
                    SelectedTraceCallPatternOptions {
                        call_count: Some(SelectedCallCountOperation::Enable),
                        ..Default::default()
                    },
                    None,
                ),
                &mut preparation,
                SelectedTracePatternPublication::Enable,
                |_| {},
            )
            .is_ok()
        );

        // Count profiles are independent of process trace association. This
        // caller has no selected tracee row and enters without TRACE_CALLS.
        let marks = admit_selected_call_profiles(
            &vm,
            &pid,
            0,
            module.as_str(),
            function.as_str(),
            0,
            (core::num::NonZeroU64::new(1).expect("first invocation"), 0),
        )
        .expect("count-only profile admission");
        assert!(marks.is_empty());

        let sessions = vm.trace.read().expect("count-only profile snapshot");
        let registry = sessions.get(SESSION_DEFAULT).expect("default session");
        assert_eq!(registry.call_counts[&key], 1);
        assert!(registry.call_times.is_empty());
        assert!(registry.call_time_cursors.is_empty());
        assert!(registry.call_memories.is_empty());
        assert!(registry.call_memory_cursors.is_empty());
    }

    #[test]
    fn apply_selected_silent_recovers_from_poisoned_trace_lock() {
        use dreamvm_trace::registry::{
            SelectedTraceDestination, SelectedTraceeAssociation, SelectedTraceePublication,
        };
        let domain = dreamvm_term::VmIdentityDomain::new();
        let pid = domain.mint_pid(3, 0).unwrap();
        let tracer = domain.mint_pid(2, 0).unwrap();
        let vm = crate::vm_registries::VmRegistries::new().unwrap();

        // Establish an admitted tracee in SESSION_DEFAULT.
        {
            let mut sessions = vm.trace_write();
            sessions.get_or_default_mut(SESSION_DEFAULT);
            let reservation = sessions
                .reserve_selected_tracee(SESSION_DEFAULT, 1)
                .unwrap();
            sessions
                .publish_selected_tracee(
                    &reservation,
                    pid.clone(),
                    SelectedTraceePublication::Set {
                        flags: 0,
                        association: SelectedTraceeAssociation::Direct(
                            SelectedTraceDestination::Process(tracer),
                        ),
                    },
                )
                .unwrap();
        }

        // Deliberately poison the vm.trace lock via an unwound panic while holding the write guard.
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = vm.trace.write().unwrap();
            panic!("poisoning trace lock for regression test");
        }));
        assert!(vm.trace.is_poisoned());

        // apply_selected_silent must recover from the poisoned lock without panicking.
        let generation = selected_trace_pattern_generation(&vm);
        let result = apply_selected_silent(&vm, SESSION_DEFAULT, generation, &pid, true, |_| {
            Ok::<_, ()>(42)
        });
        assert!(result.is_ok());
    }

    #[test]
    fn trace_info_system_all_valid_item() {
        let system_target = SelectedTraceInfoTarget::Atom(Atom::known("system"));
        assert!(selected_trace_info_valid_item(&system_target, "all", true));
        assert!(!selected_trace_info_valid_item(
            &system_target,
            "all",
            false
        ));
        assert!(!selected_trace_info_valid_item(
            &system_target,
            "flags",
            true
        ));
        assert!(!selected_trace_info_valid_item(
            &system_target,
            "tracer",
            true
        ));
    }

    #[test]
    fn build_monitor_options_list_round_trip() {
        let snapshot = SystemMonitorSnapshot {
            busy_dist_port: true,
            busy_port: true,
            long_gc_ms: 10,
            long_schedule_ms: 20,
            large_heap: 1000,
            long_msgq_on: 15,
            long_msgq_off: 5,
            ..Default::default()
        };

        let plan = dreamvm_term::PreparedTermBuildPlan::build(0, |builder, _| {
            let options = selected_build_monitor_options_list(builder, &snapshot)?;
            builder.select_result(options)
        });
        assert!(plan.is_ok());
    }
}
