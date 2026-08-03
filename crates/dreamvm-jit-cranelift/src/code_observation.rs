//! Exact current-mechanism JIT compilation and binding observation.
//!
//! The observer is deliberately nondefault and process-wide. Install it before
//! constructing scheduler hooks, stop the measured work, and then take a
//! snapshot. Compilation events are counted at the synchronous compiler owner,
//! machine bytes are counted from Cranelift's completed code buffer, and
//! binding shapes are counted where `CodeBindingGroup` owns them.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use dreamvm_ir::{BeamSourceIdentity, DreamModule, SyntheticModuleGeneration};
use dreamvm_term::AtomIndex;

/// Exact runtime source and function identity for one compile request.
///
/// Raw modules use their complete BEAM digest. Synthetic modules additionally
/// retain the process-local generation discriminator used by the JIT cache.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct JitCompileSourceIdentity {
    source: BeamSourceIdentity,
    synthetic_generation: Option<SyntheticModuleGeneration>,
    module: AtomIndex,
    function: AtomIndex,
    arity: u32,
    entry_label: Option<u32>,
}

impl JitCompileSourceIdentity {
    fn from_request(module: &DreamModule, function: &AtomIndex, arity: u32) -> Self {
        let source = module.metadata.source_identity;
        let synthetic_generation = match source {
            BeamSourceIdentity::RawBeam(_) => None,
            BeamSourceIdentity::Synthetic => Some(module.metadata.synthetic_generation),
        };
        let entry_label = module
            .functions
            .iter()
            .find(|candidate| candidate.name == *function && candidate.arity == arity)
            .map(|candidate| candidate.entry.0);
        Self {
            source,
            synthetic_generation,
            module: module.name.clone(),
            function: function.clone(),
            arity,
            entry_label,
        }
    }

    /// Return the raw-BEAM or synthetic source class.
    pub const fn source(&self) -> BeamSourceIdentity {
        self.source
    }

    /// Return the process-local synthetic generation, when the source is
    /// synthetic.
    pub const fn synthetic_generation(&self) -> Option<SyntheticModuleGeneration> {
        self.synthetic_generation
    }

    /// Return the requested module atom.
    pub fn module(&self) -> &AtomIndex {
        &self.module
    }

    /// Return the requested function atom.
    pub fn function(&self) -> &AtomIndex {
        &self.function
    }

    /// Return the requested arity.
    pub const fn arity(&self) -> u32 {
        self.arity
    }

    /// Return the source entry label, or `None` when the request did not name a
    /// function present in the module.
    pub const fn entry_label(&self) -> Option<u32> {
        self.entry_label
    }

    fn sort_key(&self) -> String {
        format!(
            "{:?}:{:?}:{}:{}/{}:{:?}",
            self.source,
            self.synthetic_generation,
            self.module.atom().as_str(),
            self.function.atom().as_str(),
            self.arity,
            self.entry_label,
        )
    }
}

/// Per-source compile and emitted-text evidence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JitCompileSourceSnapshot {
    /// Exact requested source generation and function.
    pub identity: JitCompileSourceIdentity,
    /// Synchronous compiler jobs started for this request.
    pub jobs_started: u64,
    /// Jobs which returned a compiled entry.
    pub jobs_succeeded: u64,
    /// Jobs rejected because the current lowering does not support the region.
    pub unsupported_jobs: u64,
    /// Jobs whose requested function was absent.
    pub missing_function_jobs: u64,
    /// Jobs rejected by definition, finalization, or a poisoned backend.
    pub backend_failure_jobs: u64,
    /// Observed diagnostic jobs whose evidence could not be represented.
    pub diagnostic_failure_jobs: u64,
    /// Cranelift definitions emitted while serving these jobs.
    pub emitted_definitions: u64,
    /// Exact completed machine-code buffer bytes for those definitions.
    pub emitted_text_bytes: u64,
    /// Distinct scheduler-local compilers which started this request.
    pub scheduler_compilers: u64,
    /// Distinct direct, non-scheduler compilers which started this request.
    pub direct_compilers: u64,
}

/// Stopped-boundary aggregate of current-mechanism JIT work and ownership.
///
/// Event totals are monotonic between resets. Current fields are gauges. A
/// snapshot locks the source and ownership ledger, but it is intended to be
/// taken only after the measured schedulers have stopped.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct JitCodeObservationSnapshot {
    /// Scheduler-local compiler owners constructed while observation was active.
    pub scheduler_compilers_created: u64,
    /// Direct compiler owners constructed outside a scheduler hook.
    pub direct_compilers_created: u64,
    /// Observed compiler owners which have dropped.
    pub compilers_dropped: u64,
    /// Scheduler-owned synchronous compile jobs started.
    pub scheduler_compile_jobs_started: u64,
    /// Direct synchronous compile jobs started.
    pub direct_compile_jobs_started: u64,
    /// Process-aware compile jobs among all started jobs.
    pub process_compile_jobs_started: u64,
    /// Compile jobs which returned a compiled entry.
    pub compile_jobs_succeeded: u64,
    /// Compile jobs rejected as unsupported by the current lowering.
    pub compile_jobs_unsupported: u64,
    /// Compile jobs whose function was absent.
    pub compile_jobs_missing_function: u64,
    /// Compile jobs which failed in the compiler backend.
    pub compile_jobs_backend_failure: u64,
    /// Compile jobs which failed only while collecting opt-in diagnostics.
    pub compile_jobs_diagnostic_failure: u64,
    /// Completed Cranelift definitions emitted by observed JIT jobs.
    pub emitted_definitions: u64,
    /// Exact completed machine-code bytes emitted by observed JIT jobs.
    pub emitted_text_bytes: u64,
    /// Definitions reclaimed when their scheduler-local compiler dropped.
    pub compiler_reclaimed_definitions: u64,
    /// Text bytes reclaimed when their scheduler-local compiler dropped.
    pub compiler_reclaimed_text_bytes: u64,
    /// Calls bypassed before hotness reached the compile threshold.
    pub cold_call_bypasses: u64,
    /// Calls bypassed by the native machine-stack headroom guard.
    pub stack_headroom_bypasses: u64,
    /// Process-aware calls bypassed by the current process observability gate.
    pub process_context_bypasses: u64,
    /// Calls resolved to a cached permanent interpreter-only decision.
    pub interpreter_only_cache_hits: u64,
    /// Retained-static catalog binding attempts.
    pub static_binding_attempts: u64,
    /// Retained-static attempts with no exact catalog candidate.
    pub static_binding_absent: u64,
    /// Retained-static attempts rejected by current binding policy.
    pub static_binding_non_native: u64,
    /// Retained-static graphs installed successfully.
    pub static_binding_installed: u64,
    /// Retained-static attempts discarded because their epoch changed.
    pub static_binding_epoch_retries: u64,
    /// Scheduler cache clears caused by a VM or code-load epoch transition.
    pub epoch_cache_clears: u64,
    /// Binding groups constructed at the exact owner boundary.
    pub binding_groups_created: u64,
    /// Binding groups whose final owner dropped.
    pub binding_groups_reclaimed: u64,
    /// Code contexts constructed in binding groups.
    pub binding_contexts_created: u64,
    /// Code contexts reclaimed with binding groups.
    pub binding_contexts_reclaimed: u64,
    /// Material table entries retained by constructed binding groups.
    pub binding_material_entries_created: u64,
    /// Material table entries reclaimed with binding groups.
    pub binding_material_entries_reclaimed: u64,
    /// Dispatch-slot references retained by constructed binding groups.
    pub binding_dispatch_slots_created: u64,
    /// Dispatch-slot references reclaimed with binding groups.
    pub binding_dispatch_slots_reclaimed: u64,
    /// Local-context edges retained by constructed binding groups.
    pub binding_local_context_edges_created: u64,
    /// Local-context edges reclaimed with binding groups.
    pub binding_local_context_edges_reclaimed: u64,
    /// Epoch-owner references retained by constructed binding groups.
    pub binding_epoch_owners_created: u64,
    /// Epoch-owner references reclaimed with binding groups.
    pub binding_epoch_owners_reclaimed: u64,
    /// External binding-owner edges retained by constructed binding groups.
    pub binding_external_owner_edges_created: u64,
    /// External binding-owner edges reclaimed with binding groups.
    pub binding_external_owner_edges_reclaimed: u64,
    /// Finalized dynamic entry bindings published in the live registry.
    pub native_entry_bindings_published: u64,
    /// Published dynamic entry bindings removed from the live registry.
    pub native_entry_bindings_reclaimed: u64,
    /// Compiler owners currently alive.
    pub live_compilers: u64,
    /// Definitions still retained by live scheduler-local JIT modules.
    pub compiler_retained_definitions: u64,
    /// Exact text bytes still retained by live scheduler-local JIT modules.
    pub compiler_retained_text_bytes: u64,
    /// Callable dynamic cache roots across observed scheduler hooks.
    pub dynamic_cache_roots: u64,
    /// Demoted dynamic cache roots retained in scheduler graveyards.
    pub retired_cache_roots: u64,
    /// Permanent interpreter-only cache roots across scheduler hooks.
    pub interpreter_only_cache_roots: u64,
    /// Current linked-static binding roots across scheduler hooks.
    pub static_binding_roots: u64,
    /// Current linked-static fallback roots across scheduler hooks.
    pub static_fallback_roots: u64,
    /// Binding groups currently alive.
    pub live_binding_groups: u64,
    /// Code contexts currently alive in binding groups.
    pub live_binding_contexts: u64,
    /// Material table entries currently alive in binding groups.
    pub live_binding_material_entries: u64,
    /// Dispatch-slot references currently alive in binding groups.
    pub live_binding_dispatch_slots: u64,
    /// Local-context edges currently alive in binding groups.
    pub live_binding_local_context_edges: u64,
    /// Epoch-owner references currently alive in binding groups.
    pub live_binding_epoch_owners: u64,
    /// External binding-owner edges currently alive in binding groups.
    pub live_binding_external_owner_edges: u64,
    /// Dynamic entry bindings currently published in the live registry.
    pub live_native_entry_bindings: u64,
    /// Distinct exact source requests observed since reset.
    pub distinct_compile_sources: u64,
    /// Distinct scheduler-compiler and source pairs observed since reset.
    pub scheduler_source_pairs: u64,
    /// Sources requested by more than one scheduler-local compiler.
    pub cross_scheduler_duplicate_sources: u64,
    /// Redundant scheduler/source pairs after the first compiler per source.
    pub cross_scheduler_redundant_source_pairs: u64,
    /// Deterministically ordered per-source evidence.
    pub sources: Vec<JitCompileSourceSnapshot>,
}

/// Failure to install the one process-wide JIT code observer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JitCodeObservationError {
    /// Another observer remains active.
    Busy,
}

impl fmt::Display for JitCodeObservationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Busy => f.write_str("a JIT code observer is already active"),
        }
    }
}

impl std::error::Error for JitCodeObservationError {}

/// RAII owner of the single current-mechanism JIT code observer.
///
/// Install this before constructing scheduler hooks. Hooks or direct compilers
/// which already exist cannot be discovered retroactively.
#[must_use = "dropping the observer releases the process-wide observation slot"]
pub struct JitCodeObservation {
    state: Arc<ObservationState>,
}

impl JitCodeObservation {
    /// Install the one active observer.
    ///
    /// # Errors
    ///
    /// Returns [`JitCodeObservationError::Busy`] while another owner remains
    /// active.
    pub fn install() -> Result<Self, JitCodeObservationError> {
        let state = Arc::new(ObservationState::default());
        state.enabled.store(true, Ordering::Relaxed);
        let mut active = ACTIVE_OBSERVER
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if active.is_some() {
            return Err(JitCodeObservationError::Busy);
        }
        *active = Some(Arc::clone(&state));
        Ok(Self { state })
    }

    /// Snapshot aggregate and exact per-source evidence.
    pub fn snapshot(&self) -> JitCodeObservationSnapshot {
        self.state.snapshot()
    }

    /// Reset event and per-source totals while retaining current ownership
    /// gauges.
    ///
    /// Call this only while the measured schedulers are stopped. Compiler,
    /// cache, binding, and text gauges continue to describe objects which were
    /// already live at the reset boundary.
    pub fn reset(&self) {
        self.state.reset();
    }
}

impl Drop for JitCodeObservation {
    fn drop(&mut self) {
        self.state.enabled.store(false, Ordering::Relaxed);
        let mut active = ACTIVE_OBSERVER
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CompilerOwner {
    Scheduler,
    Direct,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CompileKind {
    Leaf,
    Process,
    Diagnostic,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CompileOutcome {
    Succeeded,
    Unsupported,
    MissingFunction,
    BackendFailure,
    DiagnosticFailure,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg(feature = "unsafe-jit")]
pub(crate) enum CompileBypass {
    Cold,
    StackHeadroom,
    ProcessContext,
    InterpreterOnlyCache,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg(feature = "unsafe-jit")]
pub(crate) enum StaticBindingOutcome {
    Absent,
    NonNative,
    Installed,
    EpochRetry,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct BindingShape {
    pub contexts: u64,
    pub material_entries: u64,
    pub dispatch_slots: u64,
    pub local_context_edges: u64,
    pub epoch_owners: u64,
    pub external_owner_edges: u64,
}

#[derive(Default)]
struct ObservationState {
    enabled: AtomicBool,
    next_compiler_id: AtomicU64,
    inner: Mutex<ObservationInner>,
}

#[derive(Default)]
struct ObservationInner {
    totals: ObservationTotals,
    compilers: HashMap<u64, CompilerState>,
    sources: HashMap<JitCompileSourceIdentity, SourceState>,
    entry_bindings: HashSet<usize>,
    binding_live: BindingShape,
    binding_groups_live: u64,
}

#[derive(Default)]
struct ObservationTotals {
    scheduler_compilers_created: u64,
    direct_compilers_created: u64,
    compilers_dropped: u64,
    scheduler_compile_jobs_started: u64,
    direct_compile_jobs_started: u64,
    process_compile_jobs_started: u64,
    compile_jobs_succeeded: u64,
    compile_jobs_unsupported: u64,
    compile_jobs_missing_function: u64,
    compile_jobs_backend_failure: u64,
    compile_jobs_diagnostic_failure: u64,
    emitted_definitions: u64,
    emitted_text_bytes: u64,
    compiler_reclaimed_definitions: u64,
    compiler_reclaimed_text_bytes: u64,
    cold_call_bypasses: u64,
    stack_headroom_bypasses: u64,
    process_context_bypasses: u64,
    interpreter_only_cache_hits: u64,
    static_binding_attempts: u64,
    static_binding_absent: u64,
    static_binding_non_native: u64,
    static_binding_installed: u64,
    static_binding_epoch_retries: u64,
    epoch_cache_clears: u64,
    binding_groups_created: u64,
    binding_groups_reclaimed: u64,
    binding_created: BindingShape,
    binding_reclaimed: BindingShape,
    native_entry_bindings_published: u64,
    native_entry_bindings_reclaimed: u64,
}

struct CompilerState {
    owner: CompilerOwner,
    retained_definitions: u64,
    retained_text_bytes: u64,
    dynamic_cache_roots: u64,
    retired_cache_roots: u64,
    interpreter_only_cache_roots: u64,
    static_binding_roots: u64,
    static_fallback_roots: u64,
}

#[derive(Default)]
struct SourceState {
    jobs_started: u64,
    jobs_succeeded: u64,
    unsupported_jobs: u64,
    missing_function_jobs: u64,
    backend_failure_jobs: u64,
    diagnostic_failure_jobs: u64,
    emitted_definitions: u64,
    emitted_text_bytes: u64,
    scheduler_compilers: HashSet<u64>,
    direct_compilers: HashSet<u64>,
}

static ACTIVE_OBSERVER: Mutex<Option<Arc<ObservationState>>> = Mutex::new(None);

impl ObservationState {
    fn active() -> Option<Arc<Self>> {
        let active = ACTIVE_OBSERVER
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        active
            .as_ref()
            .filter(|state| state.enabled.load(Ordering::Relaxed))
            .map(Arc::clone)
    }

    fn snapshot(&self) -> JitCodeObservationSnapshot {
        let inner = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        let mut sources: Vec<_> = inner
            .sources
            .iter()
            .map(|(identity, source)| JitCompileSourceSnapshot {
                identity: identity.clone(),
                jobs_started: source.jobs_started,
                jobs_succeeded: source.jobs_succeeded,
                unsupported_jobs: source.unsupported_jobs,
                missing_function_jobs: source.missing_function_jobs,
                backend_failure_jobs: source.backend_failure_jobs,
                diagnostic_failure_jobs: source.diagnostic_failure_jobs,
                emitted_definitions: source.emitted_definitions,
                emitted_text_bytes: source.emitted_text_bytes,
                scheduler_compilers: source.scheduler_compilers.len() as u64,
                direct_compilers: source.direct_compilers.len() as u64,
            })
            .collect();
        sources.sort_by_key(|source| source.identity.sort_key());

        let scheduler_source_pairs = sources
            .iter()
            .map(|source| source.scheduler_compilers)
            .sum();
        let cross_scheduler_duplicate_sources = sources
            .iter()
            .filter(|source| source.scheduler_compilers > 1)
            .count() as u64;
        let cross_scheduler_redundant_source_pairs = sources
            .iter()
            .map(|source| source.scheduler_compilers.saturating_sub(1))
            .sum();
        let compiler_retained_definitions = inner
            .compilers
            .values()
            .map(|compiler| compiler.retained_definitions)
            .sum();
        let compiler_retained_text_bytes = inner
            .compilers
            .values()
            .map(|compiler| compiler.retained_text_bytes)
            .sum();
        let dynamic_cache_roots = inner
            .compilers
            .values()
            .map(|compiler| compiler.dynamic_cache_roots)
            .sum();
        let retired_cache_roots = inner
            .compilers
            .values()
            .map(|compiler| compiler.retired_cache_roots)
            .sum();
        let interpreter_only_cache_roots = inner
            .compilers
            .values()
            .map(|compiler| compiler.interpreter_only_cache_roots)
            .sum();
        let static_binding_roots = inner
            .compilers
            .values()
            .map(|compiler| compiler.static_binding_roots)
            .sum();
        let static_fallback_roots = inner
            .compilers
            .values()
            .map(|compiler| compiler.static_fallback_roots)
            .sum();
        let totals = &inner.totals;
        JitCodeObservationSnapshot {
            scheduler_compilers_created: totals.scheduler_compilers_created,
            direct_compilers_created: totals.direct_compilers_created,
            compilers_dropped: totals.compilers_dropped,
            scheduler_compile_jobs_started: totals.scheduler_compile_jobs_started,
            direct_compile_jobs_started: totals.direct_compile_jobs_started,
            process_compile_jobs_started: totals.process_compile_jobs_started,
            compile_jobs_succeeded: totals.compile_jobs_succeeded,
            compile_jobs_unsupported: totals.compile_jobs_unsupported,
            compile_jobs_missing_function: totals.compile_jobs_missing_function,
            compile_jobs_backend_failure: totals.compile_jobs_backend_failure,
            compile_jobs_diagnostic_failure: totals.compile_jobs_diagnostic_failure,
            emitted_definitions: totals.emitted_definitions,
            emitted_text_bytes: totals.emitted_text_bytes,
            compiler_reclaimed_definitions: totals.compiler_reclaimed_definitions,
            compiler_reclaimed_text_bytes: totals.compiler_reclaimed_text_bytes,
            cold_call_bypasses: totals.cold_call_bypasses,
            stack_headroom_bypasses: totals.stack_headroom_bypasses,
            process_context_bypasses: totals.process_context_bypasses,
            interpreter_only_cache_hits: totals.interpreter_only_cache_hits,
            static_binding_attempts: totals.static_binding_attempts,
            static_binding_absent: totals.static_binding_absent,
            static_binding_non_native: totals.static_binding_non_native,
            static_binding_installed: totals.static_binding_installed,
            static_binding_epoch_retries: totals.static_binding_epoch_retries,
            epoch_cache_clears: totals.epoch_cache_clears,
            binding_groups_created: totals.binding_groups_created,
            binding_groups_reclaimed: totals.binding_groups_reclaimed,
            binding_contexts_created: totals.binding_created.contexts,
            binding_contexts_reclaimed: totals.binding_reclaimed.contexts,
            binding_material_entries_created: totals.binding_created.material_entries,
            binding_material_entries_reclaimed: totals.binding_reclaimed.material_entries,
            binding_dispatch_slots_created: totals.binding_created.dispatch_slots,
            binding_dispatch_slots_reclaimed: totals.binding_reclaimed.dispatch_slots,
            binding_local_context_edges_created: totals.binding_created.local_context_edges,
            binding_local_context_edges_reclaimed: totals.binding_reclaimed.local_context_edges,
            binding_epoch_owners_created: totals.binding_created.epoch_owners,
            binding_epoch_owners_reclaimed: totals.binding_reclaimed.epoch_owners,
            binding_external_owner_edges_created: totals.binding_created.external_owner_edges,
            binding_external_owner_edges_reclaimed: totals.binding_reclaimed.external_owner_edges,
            native_entry_bindings_published: totals.native_entry_bindings_published,
            native_entry_bindings_reclaimed: totals.native_entry_bindings_reclaimed,
            live_compilers: inner.compilers.len() as u64,
            compiler_retained_definitions,
            compiler_retained_text_bytes,
            dynamic_cache_roots,
            retired_cache_roots,
            interpreter_only_cache_roots,
            static_binding_roots,
            static_fallback_roots,
            live_binding_groups: inner.binding_groups_live,
            live_binding_contexts: inner.binding_live.contexts,
            live_binding_material_entries: inner.binding_live.material_entries,
            live_binding_dispatch_slots: inner.binding_live.dispatch_slots,
            live_binding_local_context_edges: inner.binding_live.local_context_edges,
            live_binding_epoch_owners: inner.binding_live.epoch_owners,
            live_binding_external_owner_edges: inner.binding_live.external_owner_edges,
            live_native_entry_bindings: inner.entry_bindings.len() as u64,
            distinct_compile_sources: sources.len() as u64,
            scheduler_source_pairs,
            cross_scheduler_duplicate_sources,
            cross_scheduler_redundant_source_pairs,
            sources,
        }
    }

    fn reset(&self) {
        let mut inner = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        inner.totals = ObservationTotals::default();
        inner.sources.clear();
    }
}

/// Compiler registration retained until the compiler itself drops.
pub(crate) struct CompilerObservation {
    state: Arc<ObservationState>,
    compiler_id: u64,
}

impl CompilerObservation {
    pub(crate) fn attach(owner: CompilerOwner) -> Option<Self> {
        let state = ObservationState::active()?;
        let compiler_id = state.next_compiler_id.fetch_add(1, Ordering::Relaxed);
        let mut inner = state
            .inner
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        match owner {
            CompilerOwner::Scheduler => inner.totals.scheduler_compilers_created += 1,
            CompilerOwner::Direct => inner.totals.direct_compilers_created += 1,
        }
        let prior = inner.compilers.insert(
            compiler_id,
            CompilerState {
                owner,
                retained_definitions: 0,
                retained_text_bytes: 0,
                dynamic_cache_roots: 0,
                retired_cache_roots: 0,
                interpreter_only_cache_roots: 0,
                static_binding_roots: 0,
                static_fallback_roots: 0,
            },
        );
        assert!(prior.is_none(), "compiler observation identity reused");
        drop(inner);
        Some(Self { state, compiler_id })
    }

    pub(crate) fn begin_compile(
        &self,
        module: &DreamModule,
        function: &AtomIndex,
        arity: u32,
        kind: CompileKind,
    ) -> CompileObservationScope {
        if !self.state.enabled.load(Ordering::Relaxed) {
            return CompileObservationScope::disabled();
        }
        let identity = JitCompileSourceIdentity::from_request(module, function, arity);
        {
            let mut inner = self
                .state
                .inner
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            let owner = inner
                .compilers
                .get(&self.compiler_id)
                .expect("live compiler retains its observation registration")
                .owner;
            match owner {
                CompilerOwner::Scheduler => inner.totals.scheduler_compile_jobs_started += 1,
                CompilerOwner::Direct => inner.totals.direct_compile_jobs_started += 1,
            }
            if kind == CompileKind::Process {
                inner.totals.process_compile_jobs_started += 1;
            }
            let source = inner.sources.entry(identity.clone()).or_default();
            source.jobs_started += 1;
            match owner {
                CompilerOwner::Scheduler => {
                    source.scheduler_compilers.insert(self.compiler_id);
                }
                CompilerOwner::Direct => {
                    source.direct_compilers.insert(self.compiler_id);
                }
            }
        }
        CompileObservationScope::enter(ScopedCompile {
            state: Arc::clone(&self.state),
            compiler_id: self.compiler_id,
            identity,
        })
    }

    #[cfg(feature = "unsafe-jit")]
    pub(crate) fn record_bypass(&self, bypass: CompileBypass) {
        if !self.state.enabled.load(Ordering::Relaxed) {
            return;
        }
        let mut inner = self
            .state
            .inner
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        match bypass {
            CompileBypass::Cold => inner.totals.cold_call_bypasses += 1,
            CompileBypass::StackHeadroom => inner.totals.stack_headroom_bypasses += 1,
            CompileBypass::ProcessContext => inner.totals.process_context_bypasses += 1,
            CompileBypass::InterpreterOnlyCache => {
                inner.totals.interpreter_only_cache_hits += 1;
            }
        }
    }

    #[cfg(feature = "unsafe-jit")]
    pub(crate) fn record_static_attempt(&self) {
        if !self.state.enabled.load(Ordering::Relaxed) {
            return;
        }
        self.state
            .inner
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .totals
            .static_binding_attempts += 1;
    }

    #[cfg(feature = "unsafe-jit")]
    pub(crate) fn record_static_outcome(&self, outcome: StaticBindingOutcome) {
        if !self.state.enabled.load(Ordering::Relaxed) {
            return;
        }
        let mut inner = self
            .state
            .inner
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        match outcome {
            StaticBindingOutcome::Absent => inner.totals.static_binding_absent += 1,
            StaticBindingOutcome::NonNative => inner.totals.static_binding_non_native += 1,
            StaticBindingOutcome::Installed => inner.totals.static_binding_installed += 1,
            StaticBindingOutcome::EpochRetry => inner.totals.static_binding_epoch_retries += 1,
        }
    }

    #[cfg(feature = "unsafe-jit")]
    pub(crate) fn record_epoch_clear(&self) {
        if self.state.enabled.load(Ordering::Relaxed) {
            self.state
                .inner
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .totals
                .epoch_cache_clears += 1;
        }
    }

    #[cfg(feature = "unsafe-jit")]
    pub(crate) fn set_dynamic_cache(&self, active: usize, retired: usize, interpreter_only: usize) {
        if !self.state.enabled.load(Ordering::Relaxed) {
            return;
        }
        let mut inner = self
            .state
            .inner
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let compiler = inner
            .compilers
            .get_mut(&self.compiler_id)
            .expect("live compiler retains its observation registration");
        compiler.dynamic_cache_roots = active as u64;
        compiler.retired_cache_roots = retired as u64;
        compiler.interpreter_only_cache_roots = interpreter_only as u64;
    }

    #[cfg(feature = "unsafe-jit")]
    pub(crate) fn set_static_cache(&self, active: usize, fallback: usize) {
        if !self.state.enabled.load(Ordering::Relaxed) {
            return;
        }
        let mut inner = self
            .state
            .inner
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let compiler = inner
            .compilers
            .get_mut(&self.compiler_id)
            .expect("live compiler retains its observation registration");
        compiler.static_binding_roots = active as u64;
        compiler.static_fallback_roots = fallback as u64;
    }
}

impl Drop for CompilerObservation {
    fn drop(&mut self) {
        let mut inner = self
            .state
            .inner
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if let Some(compiler) = inner.compilers.remove(&self.compiler_id) {
            inner.totals.compilers_dropped += 1;
            inner.totals.compiler_reclaimed_definitions += compiler.retained_definitions;
            inner.totals.compiler_reclaimed_text_bytes += compiler.retained_text_bytes;
        }
    }
}

#[derive(Clone)]
struct ScopedCompile {
    state: Arc<ObservationState>,
    compiler_id: u64,
    identity: JitCompileSourceIdentity,
}

thread_local! {
    static COMPILE_SCOPES: RefCell<Vec<Option<ScopedCompile>>> = const { RefCell::new(Vec::new()) };
}

pub(crate) struct CompileObservationScope {
    index: Option<usize>,
    scoped: Option<ScopedCompile>,
    finished: bool,
}

impl CompileObservationScope {
    fn disabled() -> Self {
        Self {
            index: None,
            scoped: None,
            finished: false,
        }
    }

    fn enter(scoped: ScopedCompile) -> Self {
        let index = COMPILE_SCOPES.with(|scopes| {
            let mut scopes = scopes.borrow_mut();
            let index = scopes.len();
            scopes.push(Some(scoped.clone()));
            index
        });
        Self {
            index: Some(index),
            scoped: Some(scoped),
            finished: false,
        }
    }

    pub(crate) fn finish(&mut self, outcome: CompileOutcome) {
        if self.finished {
            return;
        }
        let Some(scoped) = self.scoped.as_ref() else {
            return;
        };
        let mut inner = scoped
            .state
            .inner
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        match outcome {
            CompileOutcome::Succeeded => inner.totals.compile_jobs_succeeded += 1,
            CompileOutcome::Unsupported => inner.totals.compile_jobs_unsupported += 1,
            CompileOutcome::MissingFunction => inner.totals.compile_jobs_missing_function += 1,
            CompileOutcome::BackendFailure => inner.totals.compile_jobs_backend_failure += 1,
            CompileOutcome::DiagnosticFailure => {
                inner.totals.compile_jobs_diagnostic_failure += 1;
            }
        }
        let source = inner
            .sources
            .get_mut(&scoped.identity)
            .expect("compile source was registered at job start");
        match outcome {
            CompileOutcome::Succeeded => source.jobs_succeeded += 1,
            CompileOutcome::Unsupported => source.unsupported_jobs += 1,
            CompileOutcome::MissingFunction => source.missing_function_jobs += 1,
            CompileOutcome::BackendFailure => source.backend_failure_jobs += 1,
            CompileOutcome::DiagnosticFailure => source.diagnostic_failure_jobs += 1,
        }
        self.finished = true;
    }
}

impl Drop for CompileObservationScope {
    fn drop(&mut self) {
        if self.scoped.is_some() && !self.finished {
            self.finish(CompileOutcome::BackendFailure);
        }
        let Some(index) = self.index else {
            return;
        };
        COMPILE_SCOPES.with(|scopes| {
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

pub(crate) fn record_emitted_definition(machine_bytes: usize) {
    COMPILE_SCOPES.with(|scopes| {
        let scopes = scopes.borrow();
        let Some(scoped) = scopes.last().and_then(Option::as_ref) else {
            return;
        };
        if !scoped.state.enabled.load(Ordering::Relaxed) {
            return;
        }
        let machine_bytes = u64::try_from(machine_bytes).expect("machine-code size fits u64");
        let mut inner = scoped
            .state
            .inner
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        inner.totals.emitted_definitions += 1;
        inner.totals.emitted_text_bytes += machine_bytes;
        let compiler = inner
            .compilers
            .get_mut(&scoped.compiler_id)
            .expect("emitted definition retains its compiler owner");
        compiler.retained_definitions += 1;
        compiler.retained_text_bytes += machine_bytes;
        let source = inner
            .sources
            .get_mut(&scoped.identity)
            .expect("emitted definition retains its compile source");
        source.emitted_definitions += 1;
        source.emitted_text_bytes += machine_bytes;
    });
}

/// Drop token stored in the exact binding-group owner.
pub(crate) struct BindingGroupObservation {
    state: Arc<ObservationState>,
    shape: BindingShape,
}

pub(crate) fn record_binding_group(shape: BindingShape) -> Option<BindingGroupObservation> {
    let state = ObservationState::active()?;
    {
        let mut inner = state
            .inner
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        inner.totals.binding_groups_created += 1;
        add_shape(&mut inner.totals.binding_created, shape);
        inner.binding_groups_live += 1;
        add_shape(&mut inner.binding_live, shape);
    }
    Some(BindingGroupObservation { state, shape })
}

impl Drop for BindingGroupObservation {
    fn drop(&mut self) {
        let mut inner = self
            .state
            .inner
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        inner.totals.binding_groups_reclaimed += 1;
        add_shape(&mut inner.totals.binding_reclaimed, self.shape);
        inner.binding_groups_live = inner
            .binding_groups_live
            .checked_sub(1)
            .expect("live binding-group count underflow");
        subtract_shape(&mut inner.binding_live, self.shape);
    }
}

fn add_shape(target: &mut BindingShape, value: BindingShape) {
    target.contexts += value.contexts;
    target.material_entries += value.material_entries;
    target.dispatch_slots += value.dispatch_slots;
    target.local_context_edges += value.local_context_edges;
    target.epoch_owners += value.epoch_owners;
    target.external_owner_edges += value.external_owner_edges;
}

fn subtract_shape(target: &mut BindingShape, value: BindingShape) {
    target.contexts = target
        .contexts
        .checked_sub(value.contexts)
        .expect("live binding-context count underflow");
    target.material_entries = target
        .material_entries
        .checked_sub(value.material_entries)
        .expect("live binding-material count underflow");
    target.dispatch_slots = target
        .dispatch_slots
        .checked_sub(value.dispatch_slots)
        .expect("live binding-slot count underflow");
    target.local_context_edges = target
        .local_context_edges
        .checked_sub(value.local_context_edges)
        .expect("live binding-edge count underflow");
    target.epoch_owners = target
        .epoch_owners
        .checked_sub(value.epoch_owners)
        .expect("live binding-epoch-owner count underflow");
    target.external_owner_edges = target
        .external_owner_edges
        .checked_sub(value.external_owner_edges)
        .expect("live external-binding-owner count underflow");
}

pub(crate) fn record_native_entry_binding_published(code_ptr: *const u8) {
    let state = COMPILE_SCOPES.with(|scopes| {
        scopes
            .borrow()
            .last()
            .and_then(Option::as_ref)
            .filter(|scoped| scoped.state.enabled.load(Ordering::Relaxed))
            .map(|scoped| Arc::clone(&scoped.state))
    });
    let Some(state) = state else {
        return;
    };
    let mut inner = state
        .inner
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let inserted = inner.entry_bindings.insert(code_ptr as usize);
    assert!(
        inserted,
        "observed native entry binding was published twice"
    );
    inner.totals.native_entry_bindings_published += 1;
}

pub(crate) fn record_native_entry_binding_reclaimed(code_ptr: *const u8) {
    let Some(state) = ObservationState::active() else {
        return;
    };
    let mut inner = state
        .inner
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if inner.entry_bindings.remove(&(code_ptr as usize)) {
        inner.totals.native_entry_bindings_reclaimed += 1;
    }
}
