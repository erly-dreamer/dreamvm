//! Ephemeral exact-site runtime observation for native-boundary attribution.
//!
//! This is deliberately separate from the persisted native diagnostic codec.
//! A selector borrows that codec's exact definition and source-location
//! vocabulary, then focused generated probes join runtime route and phase
//! counts to the same site. Normal builds retain callable no-op scope and
//! recording functions, while probe installation fails loud unless the
//! nondefault `test-observability` feature is enabled.

use std::fmt;
use std::marker::PhantomData;
use std::rc::Rc;

#[cfg(feature = "test-observability")]
use std::cell::RefCell;
#[cfg(feature = "test-observability")]
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
#[cfg(feature = "test-observability")]
use std::sync::{Arc, Mutex};

use crate::{NativeSourceLocation, SharedNativeDefinitionIdentity};

/// Exact definition, BEAM call site, and external target selected for one
/// focused runtime observation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NativeBoundarySelector {
    definition: SharedNativeDefinitionIdentity,
    callsite: NativeSourceLocation,
    target_module: String,
    target_function: String,
    target_arity: u32,
}

impl NativeBoundarySelector {
    /// Select one exact definition-local source site and external target MFA.
    pub fn new(
        definition: SharedNativeDefinitionIdentity,
        callsite: NativeSourceLocation,
        target_module: impl Into<String>,
        target_function: impl Into<String>,
        target_arity: u32,
    ) -> Self {
        Self {
            definition,
            callsite,
            target_module: target_module.into(),
            target_function: target_function.into(),
            target_arity,
        }
    }

    /// Return the exact source-generation and native-definition identity.
    pub const fn definition(&self) -> SharedNativeDefinitionIdentity {
        self.definition
    }

    /// Return the exact definition-local source location.
    pub const fn callsite(&self) -> NativeSourceLocation {
        self.callsite
    }

    /// Return the external target module atom spelling.
    pub fn target_module(&self) -> &str {
        &self.target_module
    }

    /// Return the external target function atom spelling.
    pub fn target_function(&self) -> &str {
        &self.target_function
    }

    /// Return the external target arity.
    pub const fn target_arity(&self) -> u32 {
        self.target_arity
    }

    #[cfg(feature = "test-observability")]
    fn matches_callsite(
        &self,
        definition: SharedNativeDefinitionIdentity,
        callsite: NativeSourceLocation,
        target_module: &str,
        target_function: &str,
        target_arity: u32,
    ) -> bool {
        self.definition == definition
            && self.callsite == callsite
            && self.target_module == target_module
            && self.target_function == target_function
            && self.target_arity == target_arity
    }
}

/// One route or phase event at the currently selected native boundary.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NativeBoundaryEvent {
    /// A linked static native entry is about to execute.
    StaticEntryAttempt,
    /// A dynamically compiled native entry is about to execute.
    DynamicEntryAttempt,
    /// A selected native entry completed successfully without deoptimization.
    NativeCompletion,
    /// A selected native entry deoptimized to interpreter execution.
    NativeDeoptimization,
    /// A selected native continuation resumed.
    NativeResume,
    /// Generated code reached the selected external call site.
    NativeCallsiteHit,
    /// The interpreter reached the selected external call site.
    InterpreterCallsiteHit,
    /// The selected target resolved through the static BIF table.
    BifDispatch,
    /// Interpreter dispatch materialized the target argument slice.
    ArgumentMaterialization,
    /// Interpreter dispatch evaluated the target's reduction cost.
    ReductionCostEvaluation,
    /// Interpreter dispatch charged the target's declared reduction cost.
    ReductionPrecharge,
    /// Interpreter dispatch drained the target's post-body reduction charge.
    ExtraReductionDrain,
    /// The counters reference passed tuple-shape validation.
    TupleValidation,
    /// The counters backend tag passed validation.
    BackendValidation,
    /// The counters tuple contained a reference term.
    ReferenceTermValidation,
    /// The magic-reference payload downcast to the counters allocation.
    CountersPayloadDowncast,
    /// The magic-reference shell matched the counters allocation identity.
    MagicRefIdentityValidation,
    /// The one-based counters index passed validation.
    IndexValidation,
    /// The counters increment passed signed or unsigned validation.
    IncrementValidation,
    /// The counters atomic update completed.
    AtomicUpdate,
    /// The counters BIF materialized its cached `ok` result.
    BifOkResult,
    /// Interpreter dispatch installed the BIF result in X0.
    InterpreterResultInstall,
}

/// Aggregate runtime route and phase counts for one exact selected site.
///
/// A snapshot is a series of relaxed atomic loads, not a transactional view.
/// Focused probes take it after the measured workload has stopped.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NativeBoundarySnapshot {
    /// Linked static native entry attempts.
    pub static_entry_attempts: u64,
    /// Dynamically compiled native entry attempts.
    pub dynamic_entry_attempts: u64,
    /// Native executions that completed successfully without deoptimization.
    pub native_completions: u64,
    /// Native executions that deoptimized to the interpreter.
    pub native_deoptimizations: u64,
    /// Native continuation resumes.
    pub native_resumes: u64,
    /// Generated-code hits at the selected external call site.
    pub native_callsite_hits: u64,
    /// Interpreter hits at the selected external call site.
    pub interpreter_callsite_hits: u64,
    /// Static BIF-table dispatches of the selected target.
    pub bif_dispatches: u64,
    /// Interpreter argument-slice materializations.
    pub argument_materializations: u64,
    /// Reduction-cost evaluations.
    pub reduction_cost_evaluations: u64,
    /// Declared reduction-cost charges.
    pub reduction_precharges: u64,
    /// Post-body extra-reduction drains.
    pub extra_reduction_drains: u64,
    /// Successful counters-reference tuple validations.
    pub tuple_validations: u64,
    /// Successful counters backend validations.
    pub backend_validations: u64,
    /// Successful counters reference-term validations.
    pub reference_term_validations: u64,
    /// Successful counters payload downcasts.
    pub counters_payload_downcasts: u64,
    /// Successful counters magic-reference identity validations.
    pub magic_ref_identity_validations: u64,
    /// Successful counters index validations.
    pub index_validations: u64,
    /// Successful counters increment validations.
    pub increment_validations: u64,
    /// Completed counters atomic updates.
    pub atomic_updates: u64,
    /// Cached `ok` results returned by the counters BIF.
    pub bif_ok_results: u64,
    /// BIF results installed into interpreter X0.
    pub interpreter_result_installs: u64,
}

/// Failure to install the single process-wide exact-site observer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NativeBoundaryProbeError {
    /// Another exact-site probe is already active.
    Busy,
    /// This build omits the nondefault `test-observability` feature.
    Disabled,
}

impl fmt::Display for NativeBoundaryProbeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Busy => f.write_str("a native-boundary probe is already active"),
            Self::Disabled => {
                f.write_str("native-boundary observation requires the `test-observability` feature")
            }
        }
    }
}

impl std::error::Error for NativeBoundaryProbeError {}

#[cfg(feature = "test-observability")]
#[derive(Default)]
struct NativeBoundaryCounters {
    static_entry_attempts: AtomicU64,
    dynamic_entry_attempts: AtomicU64,
    native_completions: AtomicU64,
    native_deoptimizations: AtomicU64,
    native_resumes: AtomicU64,
    native_callsite_hits: AtomicU64,
    interpreter_callsite_hits: AtomicU64,
    bif_dispatches: AtomicU64,
    argument_materializations: AtomicU64,
    reduction_cost_evaluations: AtomicU64,
    reduction_precharges: AtomicU64,
    extra_reduction_drains: AtomicU64,
    tuple_validations: AtomicU64,
    backend_validations: AtomicU64,
    reference_term_validations: AtomicU64,
    counters_payload_downcasts: AtomicU64,
    magic_ref_identity_validations: AtomicU64,
    index_validations: AtomicU64,
    increment_validations: AtomicU64,
    atomic_updates: AtomicU64,
    bif_ok_results: AtomicU64,
    interpreter_result_installs: AtomicU64,
}

#[cfg(feature = "test-observability")]
impl NativeBoundaryCounters {
    fn counter(&self, event: NativeBoundaryEvent) -> &AtomicU64 {
        match event {
            NativeBoundaryEvent::StaticEntryAttempt => &self.static_entry_attempts,
            NativeBoundaryEvent::DynamicEntryAttempt => &self.dynamic_entry_attempts,
            NativeBoundaryEvent::NativeCompletion => &self.native_completions,
            NativeBoundaryEvent::NativeDeoptimization => &self.native_deoptimizations,
            NativeBoundaryEvent::NativeResume => &self.native_resumes,
            NativeBoundaryEvent::NativeCallsiteHit => &self.native_callsite_hits,
            NativeBoundaryEvent::InterpreterCallsiteHit => &self.interpreter_callsite_hits,
            NativeBoundaryEvent::BifDispatch => &self.bif_dispatches,
            NativeBoundaryEvent::ArgumentMaterialization => &self.argument_materializations,
            NativeBoundaryEvent::ReductionCostEvaluation => &self.reduction_cost_evaluations,
            NativeBoundaryEvent::ReductionPrecharge => &self.reduction_precharges,
            NativeBoundaryEvent::ExtraReductionDrain => &self.extra_reduction_drains,
            NativeBoundaryEvent::TupleValidation => &self.tuple_validations,
            NativeBoundaryEvent::BackendValidation => &self.backend_validations,
            NativeBoundaryEvent::ReferenceTermValidation => &self.reference_term_validations,
            NativeBoundaryEvent::CountersPayloadDowncast => &self.counters_payload_downcasts,
            NativeBoundaryEvent::MagicRefIdentityValidation => &self.magic_ref_identity_validations,
            NativeBoundaryEvent::IndexValidation => &self.index_validations,
            NativeBoundaryEvent::IncrementValidation => &self.increment_validations,
            NativeBoundaryEvent::AtomicUpdate => &self.atomic_updates,
            NativeBoundaryEvent::BifOkResult => &self.bif_ok_results,
            NativeBoundaryEvent::InterpreterResultInstall => &self.interpreter_result_installs,
        }
    }

    fn record(&self, event: NativeBoundaryEvent) {
        self.counter(event).fetch_add(1, Ordering::Relaxed);
    }

    fn snapshot(&self) -> NativeBoundarySnapshot {
        let load = |counter: &AtomicU64| counter.load(Ordering::Relaxed);
        NativeBoundarySnapshot {
            static_entry_attempts: load(&self.static_entry_attempts),
            dynamic_entry_attempts: load(&self.dynamic_entry_attempts),
            native_completions: load(&self.native_completions),
            native_deoptimizations: load(&self.native_deoptimizations),
            native_resumes: load(&self.native_resumes),
            native_callsite_hits: load(&self.native_callsite_hits),
            interpreter_callsite_hits: load(&self.interpreter_callsite_hits),
            bif_dispatches: load(&self.bif_dispatches),
            argument_materializations: load(&self.argument_materializations),
            reduction_cost_evaluations: load(&self.reduction_cost_evaluations),
            reduction_precharges: load(&self.reduction_precharges),
            extra_reduction_drains: load(&self.extra_reduction_drains),
            tuple_validations: load(&self.tuple_validations),
            backend_validations: load(&self.backend_validations),
            reference_term_validations: load(&self.reference_term_validations),
            counters_payload_downcasts: load(&self.counters_payload_downcasts),
            magic_ref_identity_validations: load(&self.magic_ref_identity_validations),
            index_validations: load(&self.index_validations),
            increment_validations: load(&self.increment_validations),
            atomic_updates: load(&self.atomic_updates),
            bif_ok_results: load(&self.bif_ok_results),
            interpreter_result_installs: load(&self.interpreter_result_installs),
        }
    }

    fn reset(&self) {
        for counter in [
            &self.static_entry_attempts,
            &self.dynamic_entry_attempts,
            &self.native_completions,
            &self.native_deoptimizations,
            &self.native_resumes,
            &self.native_callsite_hits,
            &self.interpreter_callsite_hits,
            &self.bif_dispatches,
            &self.argument_materializations,
            &self.reduction_cost_evaluations,
            &self.reduction_precharges,
            &self.extra_reduction_drains,
            &self.tuple_validations,
            &self.backend_validations,
            &self.reference_term_validations,
            &self.counters_payload_downcasts,
            &self.magic_ref_identity_validations,
            &self.index_validations,
            &self.increment_validations,
            &self.atomic_updates,
            &self.bif_ok_results,
            &self.interpreter_result_installs,
        ] {
            counter.store(0, Ordering::Relaxed);
        }
    }
}

#[cfg(feature = "test-observability")]
struct NativeBoundaryProbeState {
    selector: NativeBoundarySelector,
    counters: NativeBoundaryCounters,
    enabled: AtomicBool,
}

#[cfg(feature = "test-observability")]
impl NativeBoundaryProbeState {
    fn new(selector: NativeBoundarySelector) -> Self {
        Self {
            selector,
            counters: NativeBoundaryCounters::default(),
            enabled: AtomicBool::new(true),
        }
    }
}

#[cfg(feature = "test-observability")]
static ACTIVE_PROBE: Mutex<Option<Arc<NativeBoundaryProbeState>>> = Mutex::new(None);

#[cfg(feature = "test-observability")]
#[derive(Clone)]
struct ScopedProbe {
    state: Arc<NativeBoundaryProbeState>,
    kind: ScopedProbeKind,
}

#[cfg(feature = "test-observability")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ScopedProbeKind {
    Definition,
    Callsite,
}

#[cfg(feature = "test-observability")]
impl ScopedProbeKind {
    fn accepts(self, event: NativeBoundaryEvent) -> bool {
        match event {
            NativeBoundaryEvent::StaticEntryAttempt
            | NativeBoundaryEvent::DynamicEntryAttempt
            | NativeBoundaryEvent::NativeCompletion
            | NativeBoundaryEvent::NativeDeoptimization
            | NativeBoundaryEvent::NativeResume => self == Self::Definition,
            NativeBoundaryEvent::NativeCallsiteHit
            | NativeBoundaryEvent::InterpreterCallsiteHit
            | NativeBoundaryEvent::BifDispatch
            | NativeBoundaryEvent::ArgumentMaterialization
            | NativeBoundaryEvent::ReductionCostEvaluation
            | NativeBoundaryEvent::ReductionPrecharge
            | NativeBoundaryEvent::ExtraReductionDrain
            | NativeBoundaryEvent::TupleValidation
            | NativeBoundaryEvent::BackendValidation
            | NativeBoundaryEvent::ReferenceTermValidation
            | NativeBoundaryEvent::CountersPayloadDowncast
            | NativeBoundaryEvent::MagicRefIdentityValidation
            | NativeBoundaryEvent::IndexValidation
            | NativeBoundaryEvent::IncrementValidation
            | NativeBoundaryEvent::AtomicUpdate
            | NativeBoundaryEvent::BifOkResult
            | NativeBoundaryEvent::InterpreterResultInstall => self == Self::Callsite,
        }
    }
}

#[cfg(feature = "test-observability")]
thread_local! {
    static SCOPED_PROBES: RefCell<Vec<Option<ScopedProbe>>> = const { RefCell::new(Vec::new()) };
}

/// RAII owner of the single active exact-site observer.
///
/// Dropping this value disables recording and releases the process-wide probe
/// slot. Snapshot and reset operations are safe while worker threads exist,
/// but focused probes call them only at stopped workload boundaries so the
/// relaxed aggregate has an unambiguous interpretation.
#[must_use = "dropping the probe immediately releases the single observer slot"]
pub struct NativeBoundaryProbe {
    #[cfg(feature = "test-observability")]
    state: Arc<NativeBoundaryProbeState>,
}

impl NativeBoundaryProbe {
    /// Install the one active exact-site observer.
    ///
    /// # Errors
    ///
    /// Returns [`NativeBoundaryProbeError::Busy`] when another probe remains
    /// active, or [`NativeBoundaryProbeError::Disabled`] when this crate was
    /// built without `test-observability`.
    pub fn install(selector: NativeBoundarySelector) -> Result<Self, NativeBoundaryProbeError> {
        #[cfg(feature = "test-observability")]
        {
            let state = Arc::new(NativeBoundaryProbeState::new(selector));
            let mut active = ACTIVE_PROBE
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            if active.is_some() {
                return Err(NativeBoundaryProbeError::Busy);
            }
            *active = Some(Arc::clone(&state));
            Ok(Self { state })
        }
        #[cfg(not(feature = "test-observability"))]
        {
            let _ = selector;
            Err(NativeBoundaryProbeError::Disabled)
        }
    }

    /// Return the exact selector owned by this probe.
    #[cfg(feature = "test-observability")]
    pub fn selector(&self) -> &NativeBoundarySelector {
        &self.state.selector
    }

    /// Read the current relaxed aggregate snapshot.
    #[cfg(feature = "test-observability")]
    pub fn snapshot(&self) -> NativeBoundarySnapshot {
        self.state.counters.snapshot()
    }

    /// Reset every aggregate counter to zero.
    ///
    /// Focused probes call this only while their workload is stopped. A reset
    /// racing a record may discard that record.
    #[cfg(feature = "test-observability")]
    pub fn reset(&self) {
        self.state.counters.reset();
    }
}

#[cfg(feature = "test-observability")]
impl Drop for NativeBoundaryProbe {
    fn drop(&mut self) {
        self.state.enabled.store(false, Ordering::Relaxed);
        let mut active = ACTIVE_PROBE
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if active
            .as_ref()
            .is_some_and(|state| Arc::ptr_eq(state, &self.state))
        {
            active.take();
        }
    }
}

/// Thread-affine scope that attributes recording calls to the selected site.
///
/// A scope is intentionally not `Send`: the matching scope and its recording
/// calls must remain on the scheduler thread that entered it. With an active
/// probe, nested scopes mask their parent and restore it when dropped.
#[must_use = "the scope must remain live while selected events execute"]
pub struct NativeBoundaryScope {
    #[cfg(feature = "test-observability")]
    index: Option<usize>,
    _not_send: PhantomData<Rc<()>>,
}

#[cfg(feature = "test-observability")]
impl NativeBoundaryScope {
    fn enter(scoped: Option<ScopedProbe>) -> Self {
        let index = SCOPED_PROBES.with(|scopes| {
            let mut scopes = scopes.borrow_mut();
            let index = scopes.len();
            scopes.push(scoped);
            index
        });
        Self {
            index: Some(index),
            _not_send: PhantomData,
        }
    }
}

#[cfg(feature = "test-observability")]
impl Drop for NativeBoundaryScope {
    fn drop(&mut self) {
        let Some(index) = self.index else {
            return;
        };
        SCOPED_PROBES.with(|scopes| {
            let mut scopes = scopes.borrow_mut();
            if let Some(scope) = scopes.get_mut(index) {
                scope.take();
            }
            while scopes.last().is_some_and(Option::is_none) {
                scopes.pop();
            }
        });
    }
}

#[cfg(feature = "test-observability")]
fn enter_probe_scope(
    kind: ScopedProbeKind,
    predicate: impl FnOnce(&NativeBoundarySelector) -> bool,
) -> NativeBoundaryScope {
    // Snapshot the sole probe once. Its Drop disables retained scopes before
    // removing this owner, so absence cannot expose a recording outer scope.
    let active = ACTIVE_PROBE
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone();
    let Some(state) = active else {
        return NativeBoundaryScope {
            index: None,
            _not_send: PhantomData,
        };
    };
    // An active nonmatch still masks its parent, even if the probe is dropped
    // or replaced while metadata is resolved outside the owner lock.
    let scoped = (state.enabled.load(Ordering::Relaxed) && predicate(&state.selector))
        .then_some(ScopedProbe { state, kind });
    NativeBoundaryScope::enter(scoped)
}

/// Enter native execution for an exact definition.
///
/// The scope records only when `definition` matches the active selector.
/// Definition scopes accept entry, completion, deoptimization, and resume
/// events. Exact call-site and body-phase events require
/// [`enter_native_boundary_callsite`].
#[inline]
pub fn enter_native_boundary_definition(
    definition: SharedNativeDefinitionIdentity,
) -> NativeBoundaryScope {
    #[cfg(feature = "test-observability")]
    {
        enter_probe_scope(ScopedProbeKind::Definition, |selector| {
            selector.definition == definition
        })
    }
    #[cfg(not(feature = "test-observability"))]
    {
        let _ = definition;
        NativeBoundaryScope {
            _not_send: PhantomData,
        }
    }
}

/// Enter one exact definition-local external call.
///
/// All selector dimensions must match. A mismatched nested scope masks any
/// matching parent so unrelated dispatch cannot inherit its attribution.
#[inline]
pub fn enter_native_boundary_callsite(
    definition: SharedNativeDefinitionIdentity,
    callsite: NativeSourceLocation,
    target_module: &str,
    target_function: &str,
    target_arity: u32,
) -> NativeBoundaryScope {
    enter_native_boundary_callsite_lazy(|| {
        Some((
            definition,
            callsite,
            target_module,
            target_function,
            target_arity,
        ))
    })
}

/// Enter an external call, resolving its metadata only for an active probe.
///
/// The resolver evaluates metadata against one snapshot of the existing probe,
/// outside the probe lock. Missing or nonmatching metadata masks an active
/// outer scope. With no active probe, or without `test-observability`, it is
/// never invoked.
#[inline]
pub fn enter_native_boundary_callsite_lazy<'metadata>(
    resolve: impl FnOnce() -> Option<(
        SharedNativeDefinitionIdentity,
        NativeSourceLocation,
        &'metadata str,
        &'metadata str,
        u32,
    )>,
) -> NativeBoundaryScope {
    #[cfg(feature = "test-observability")]
    {
        enter_probe_scope(ScopedProbeKind::Callsite, |selector| {
            resolve().is_some_and(|(definition, callsite, module, function, arity)| {
                selector.matches_callsite(definition, callsite, module, function, arity)
            })
        })
    }
    #[cfg(not(feature = "test-observability"))]
    {
        let _ = resolve;
        NativeBoundaryScope {
            _not_send: PhantomData,
        }
    }
}

/// Record one event against the innermost matching exact-site scope.
///
/// This function inlines to a no-op when `test-observability` is disabled.
#[inline]
pub fn record_native_boundary_event(event: NativeBoundaryEvent) {
    #[cfg(feature = "test-observability")]
    SCOPED_PROBES.with(|scopes| {
        let scopes = scopes.borrow();
        if let Some(scoped) = scopes.last().and_then(Option::as_ref)
            && scoped.state.enabled.load(Ordering::Relaxed)
            && scoped.kind.accepts(event)
        {
            scoped.state.counters.record(event);
        }
    });
    #[cfg(not(feature = "test-observability"))]
    let _ = event;
}

#[cfg(all(test, feature = "test-observability"))]
mod tests {
    use std::sync::Mutex;

    use dreamvm_loader::{BeamSourceIdentity, RawBeamSha256};

    use super::*;
    use crate::{NativeFunctionIdentity, NativeFunctionRole};

    static TEST_LOCK: Mutex<()> = Mutex::new(());

    fn lock_tests() -> std::sync::MutexGuard<'static, ()> {
        TEST_LOCK.lock().unwrap_or_else(|error| error.into_inner())
    }

    fn definition(byte: u8, entry_label: u32) -> SharedNativeDefinitionIdentity {
        SharedNativeDefinitionIdentity::new(
            BeamSourceIdentity::RawBeam(RawBeamSha256::new([byte; 32])),
            NativeFunctionIdentity::new(entry_label, NativeFunctionRole::Entry),
        )
    }

    fn selector() -> NativeBoundarySelector {
        NativeBoundarySelector::new(
            definition(7, 11),
            NativeSourceLocation::BeamInstruction { offset: 73 },
            "counters",
            "add",
            3,
        )
    }

    #[test]
    fn exact_definition_and_callsite_scopes_record_only_matching_events() {
        let _test = lock_tests();
        let probe = NativeBoundaryProbe::install(selector()).unwrap();

        {
            let _scope = enter_native_boundary_definition(definition(7, 11));
            record_native_boundary_event(NativeBoundaryEvent::DynamicEntryAttempt);
        }
        {
            let _scope = enter_native_boundary_definition(definition(8, 11));
            record_native_boundary_event(NativeBoundaryEvent::DynamicEntryAttempt);
        }
        {
            let _scope = enter_native_boundary_callsite(
                definition(7, 11),
                NativeSourceLocation::BeamInstruction { offset: 73 },
                "counters",
                "add",
                3,
            );
            record_native_boundary_event(NativeBoundaryEvent::NativeCallsiteHit);
            record_native_boundary_event(NativeBoundaryEvent::InterpreterCallsiteHit);
            record_native_boundary_event(NativeBoundaryEvent::BifOkResult);
            record_native_boundary_event(NativeBoundaryEvent::InterpreterResultInstall);
        }
        for (definition, offset, module, function, arity) in [
            (definition(9, 11), 73, "counters", "add", 3),
            (definition(7, 11), 74, "counters", "add", 3),
            (definition(7, 11), 73, "atomics", "add", 3),
            (definition(7, 11), 73, "counters", "sub", 3),
            (definition(7, 11), 73, "counters", "add", 2),
        ] {
            let _scope = enter_native_boundary_callsite(
                definition,
                NativeSourceLocation::BeamInstruction { offset },
                module,
                function,
                arity,
            );
            record_native_boundary_event(NativeBoundaryEvent::InterpreterCallsiteHit);
        }

        assert_eq!(
            probe.snapshot(),
            NativeBoundarySnapshot {
                dynamic_entry_attempts: 1,
                native_callsite_hits: 1,
                interpreter_callsite_hits: 1,
                bif_ok_results: 1,
                interpreter_result_installs: 1,
                ..NativeBoundarySnapshot::default()
            }
        );
    }

    #[test]
    fn one_probe_is_active_until_its_raii_owner_drops() {
        let _test = lock_tests();
        let first = NativeBoundaryProbe::install(selector()).unwrap();
        assert!(matches!(
            NativeBoundaryProbe::install(selector()),
            Err(NativeBoundaryProbeError::Busy)
        ));
        drop(first);
        let _replacement = NativeBoundaryProbe::install(selector()).unwrap();
    }

    #[test]
    fn nested_mismatch_masks_and_then_restores_the_matching_scope() {
        let _test = lock_tests();
        let probe = NativeBoundaryProbe::install(selector()).unwrap();
        let outer = enter_native_boundary_definition(definition(7, 11));
        record_native_boundary_event(NativeBoundaryEvent::NativeCompletion);
        {
            let _mismatch = enter_native_boundary_definition(definition(8, 11));
            record_native_boundary_event(NativeBoundaryEvent::NativeCompletion);
        }
        record_native_boundary_event(NativeBoundaryEvent::NativeCompletion);

        let inner = enter_native_boundary_definition(definition(7, 11));
        drop(outer);
        record_native_boundary_event(NativeBoundaryEvent::NativeResume);
        drop(inner);
        record_native_boundary_event(NativeBoundaryEvent::NativeResume);

        assert_eq!(probe.snapshot().native_completions, 2);
        assert_eq!(probe.snapshot().native_resumes, 1);
    }

    #[test]
    fn snapshot_aggregates_threads_and_reset_clears_every_phase() {
        let _test = lock_tests();
        let probe = NativeBoundaryProbe::install(selector()).unwrap();
        let workers: Vec<_> = (0..4)
            .map(|_| {
                std::thread::spawn(|| {
                    {
                        let _scope = enter_native_boundary_definition(definition(7, 11));
                        for event in [
                            NativeBoundaryEvent::StaticEntryAttempt,
                            NativeBoundaryEvent::DynamicEntryAttempt,
                            NativeBoundaryEvent::NativeCompletion,
                            NativeBoundaryEvent::NativeDeoptimization,
                            NativeBoundaryEvent::NativeResume,
                        ] {
                            record_native_boundary_event(event);
                        }
                    }
                    let _scope = enter_native_boundary_callsite(
                        definition(7, 11),
                        NativeSourceLocation::BeamInstruction { offset: 73 },
                        "counters",
                        "add",
                        3,
                    );
                    for event in [
                        NativeBoundaryEvent::NativeCallsiteHit,
                        NativeBoundaryEvent::InterpreterCallsiteHit,
                        NativeBoundaryEvent::BifDispatch,
                        NativeBoundaryEvent::ArgumentMaterialization,
                        NativeBoundaryEvent::ReductionCostEvaluation,
                        NativeBoundaryEvent::ReductionPrecharge,
                        NativeBoundaryEvent::ExtraReductionDrain,
                        NativeBoundaryEvent::TupleValidation,
                        NativeBoundaryEvent::BackendValidation,
                        NativeBoundaryEvent::ReferenceTermValidation,
                        NativeBoundaryEvent::CountersPayloadDowncast,
                        NativeBoundaryEvent::MagicRefIdentityValidation,
                        NativeBoundaryEvent::IndexValidation,
                        NativeBoundaryEvent::IncrementValidation,
                        NativeBoundaryEvent::AtomicUpdate,
                        NativeBoundaryEvent::BifOkResult,
                        NativeBoundaryEvent::InterpreterResultInstall,
                    ] {
                        record_native_boundary_event(event);
                    }
                })
            })
            .collect();
        for worker in workers {
            worker.join().unwrap();
        }

        let expected = NativeBoundarySnapshot {
            static_entry_attempts: 4,
            dynamic_entry_attempts: 4,
            native_completions: 4,
            native_deoptimizations: 4,
            native_resumes: 4,
            native_callsite_hits: 4,
            interpreter_callsite_hits: 4,
            bif_dispatches: 4,
            argument_materializations: 4,
            reduction_cost_evaluations: 4,
            reduction_precharges: 4,
            extra_reduction_drains: 4,
            tuple_validations: 4,
            backend_validations: 4,
            reference_term_validations: 4,
            counters_payload_downcasts: 4,
            magic_ref_identity_validations: 4,
            index_validations: 4,
            increment_validations: 4,
            atomic_updates: 4,
            bif_ok_results: 4,
            interpreter_result_installs: 4,
        };
        assert_eq!(probe.snapshot(), expected);
        probe.reset();
        assert_eq!(probe.snapshot(), NativeBoundarySnapshot::default());
    }

    #[test]
    fn inactive_callsite_does_not_resolve_metadata_or_enter_tls_scope() {
        let _test = lock_tests();
        let depth = SCOPED_PROBES.with(|scopes| scopes.borrow().len());
        let scope = enter_native_boundary_callsite_lazy(|| {
            panic!("an inactive probe must not resolve callsite metadata")
        });
        SCOPED_PROBES.with(|scopes| assert_eq!(scopes.borrow().len(), depth));
        drop(scope);
        SCOPED_PROBES.with(|scopes| assert_eq!(scopes.borrow().len(), depth));
    }

    #[test]
    fn dropped_probe_disables_an_outstanding_scope() {
        let _test = lock_tests();
        let probe = NativeBoundaryProbe::install(selector()).unwrap();
        let scope = enter_native_boundary_definition(definition(7, 11));
        drop(probe);
        record_native_boundary_event(NativeBoundaryEvent::NativeCompletion);
        drop(scope);

        let replacement = NativeBoundaryProbe::install(selector()).unwrap();
        assert_eq!(replacement.snapshot(), NativeBoundarySnapshot::default());
    }
}

#[cfg(all(test, not(feature = "test-observability")))]
mod disabled_tests {
    use dreamvm_loader::BeamSourceIdentity;

    use super::*;
    use crate::{NativeFunctionIdentity, NativeFunctionRole};

    #[test]
    fn feature_off_fails_installation_and_keeps_hooks_callable() {
        let definition = SharedNativeDefinitionIdentity::new(
            BeamSourceIdentity::Synthetic,
            NativeFunctionIdentity::new(1, NativeFunctionRole::Entry),
        );
        let selector = NativeBoundarySelector::new(
            definition,
            NativeSourceLocation::BeamInstruction { offset: 2 },
            "counters",
            "add",
            3,
        );
        assert!(matches!(
            NativeBoundaryProbe::install(selector),
            Err(NativeBoundaryProbeError::Disabled)
        ));

        let _definition_scope = enter_native_boundary_definition(definition);
        let _callsite_scope = enter_native_boundary_callsite(
            definition,
            NativeSourceLocation::BeamInstruction { offset: 2 },
            "counters",
            "add",
            3,
        );
        record_native_boundary_event(NativeBoundaryEvent::AtomicUpdate);
    }
}
