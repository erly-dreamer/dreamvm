//! Private selected entry under the original scheduler lease and typed loan.
use super::*;
use crate::execution_word_lowering::entry_adapter::IntegerEntryInputs;
use dreamvm_interp::{
    NativeIntegerFrame, NativeIntegerParent, NativeIntegerSlot, NativeLocalCallEntryProbe,
    NativeLocalCallEntryRequest, NativeLocalCallLoan,
};
use dreamvm_sched::{
    PreparedNativeExternalCaller, SelectedNativeContinuation, SelectedNativeExecutor,
    SelectedNativeOutcome, SelectedNativeRunLease, SelectedNativeRunResult, SelectedNativeRunScope,
    SelectedNativeScopedRunResult, SelectedNativeServiceBackendFactory,
    SelectedNativeServiceConstruction, SelectedNativeServiceFactory,
};
use dreamvm_term::{DecodedExecutionWord, execution_word_proof};

/// Construct a fresh lifecycle owner and its weak selected executor per VM.
#[doc(hidden)]
pub fn selected_native_code_service_factory() -> SelectedNativeServiceFactory {
    SelectedNativeServiceFactory::new(SelectedFactory)
}
struct SelectedFactory;
struct LifecycleFactory(Arc<Mutex<Option<Weak<NativeCodeService>>>>);
struct Lifecycle(Arc<NativeCodeService>);
impl NativeCodeServiceLifecycle for Lifecycle {
    fn begin_close(&self) {
        self.0.close();
    }
}
impl NativeCodeServiceBackendFactory for LifecycleFactory {
    fn build(
        &self,
        plan: Arc<VmNativeTextPlan>,
        witness: NativeCodeBackendWitness,
    ) -> Box<dyn NativeCodeServiceLifecycle> {
        let service = Arc::new(NativeCodeService::new(plan, witness));
        assert!(
            lock(&self.0).replace(Arc::downgrade(&service)).is_none(),
            "one fresh construction"
        );
        Box::new(Lifecycle(service))
    }
}
impl SelectedNativeServiceBackendFactory for SelectedFactory {
    fn build(&self, plan: VmNativeTextPlan) -> SelectedNativeServiceConstruction {
        build_selected(plan).0
    }
}
pub(super) fn build_selected(
    plan: VmNativeTextPlan,
) -> (SelectedNativeServiceConstruction, Weak<NativeCodeService>) {
    let handoff = Arc::new(Mutex::new(None));
    let owner = NativeCodeServiceFactory::new(LifecycleFactory(Arc::clone(&handoff))).build(plan);
    let service = lock(&handoff)
        .take()
        .expect("original lifecycle issues its weak provider");
    let construction = SelectedNativeServiceConstruction::new(
        owner,
        Arc::new(Executor {
            service: service.clone(),
        }),
    );
    (construction, service)
}

#[cfg(all(test, feature = "scoped-term-control-jit"))]
pub(super) fn build_selected_counter_loop_test(
    plan: VmNativeTextPlan,
) -> (SelectedNativeServiceConstruction, Weak<NativeCodeService>) {
    let handoff = Arc::new(Mutex::new(None));
    let owner = NativeCodeServiceFactory::new(LifecycleFactory(Arc::clone(&handoff))).build(plan);
    let service = lock(&handoff)
        .take()
        .expect("original lifecycle issues its weak provider");
    let construction = SelectedNativeServiceConstruction::new(
        owner,
        Arc::new(CounterLoopTestExecutor {
            service: service.clone(),
        }),
    );
    (construction, service)
}

#[cfg(all(test, feature = "scoped-term-control-jit"))]
std::thread_local! {
    static COUNTER_LOOP_PROBE_CALLS: std::cell::Cell<u64> = const {
        std::cell::Cell::new(0)
    };
    static COUNTER_LOOP_TARGET_PROBES: std::cell::Cell<u64> = const {
        std::cell::Cell::new(0)
    };
    static COUNTER_LOOP_PROBE_MATCHES: std::cell::Cell<u64> = const {
        std::cell::Cell::new(0)
    };
    static COUNTER_LOOP_EXECUTOR_ENTRIES: std::cell::Cell<u64> = const {
        std::cell::Cell::new(0)
    };
    static COUNTER_LOOP_KEY_MATCHES: std::cell::Cell<u64> = const {
        std::cell::Cell::new(0)
    };
    static COUNTER_LOOP_BINDING_SUCCESSES: std::cell::Cell<u64> = const {
        std::cell::Cell::new(0)
    };
    static COUNTER_LOOP_RUN_INVOCATIONS: std::cell::Cell<u64> = const {
        std::cell::Cell::new(0)
    };
    static COUNTER_LOOP_SCOPE_SUCCESSES: std::cell::Cell<u64> = const {
        std::cell::Cell::new(0)
    };
    static COUNTER_LOOP_AFTER_EFFECT_YIELDS: std::cell::Cell<u64> = const {
        std::cell::Cell::new(0)
    };
    static COUNTER_LOOP_NATIVE_RETURNS: std::cell::Cell<u64> = const {
        std::cell::Cell::new(0)
    };
    static COUNTER_LOOP_SCOPE_REFUSAL: std::cell::RefCell<Option<String>> = const {
        std::cell::RefCell::new(None)
    };
}

#[cfg(all(test, feature = "scoped-term-control-jit"))]
#[derive(Debug, Clone)]
pub(crate) struct CounterLoopTestObservation {
    probe_calls: u64,
    target_probes: u64,
    probe_matches: u64,
    executor_entries: u64,
    key_matches: u64,
    binding_successes: u64,
    run_invocations: u64,
    scope_successes: u64,
    pub(in crate::native_code_service) after_effect_yields: u64,
    pub(in crate::native_code_service) native_returns: u64,
    scope_refusal: Option<String>,
}

#[cfg(all(test, feature = "scoped-term-control-jit"))]
pub(crate) fn reset_counter_loop_test_observation() {
    COUNTER_LOOP_PROBE_CALLS.set(0);
    COUNTER_LOOP_TARGET_PROBES.set(0);
    COUNTER_LOOP_PROBE_MATCHES.set(0);
    COUNTER_LOOP_EXECUTOR_ENTRIES.set(0);
    COUNTER_LOOP_KEY_MATCHES.set(0);
    COUNTER_LOOP_BINDING_SUCCESSES.set(0);
    COUNTER_LOOP_RUN_INVOCATIONS.set(0);
    COUNTER_LOOP_SCOPE_SUCCESSES.set(0);
    COUNTER_LOOP_AFTER_EFFECT_YIELDS.set(0);
    COUNTER_LOOP_NATIVE_RETURNS.set(0);
    COUNTER_LOOP_SCOPE_REFUSAL.with(|refusal| refusal.replace(None));
}

#[cfg(all(test, feature = "scoped-term-control-jit"))]
pub(crate) fn counter_loop_test_observation() -> CounterLoopTestObservation {
    CounterLoopTestObservation {
        probe_calls: COUNTER_LOOP_PROBE_CALLS.get(),
        target_probes: COUNTER_LOOP_TARGET_PROBES.get(),
        probe_matches: COUNTER_LOOP_PROBE_MATCHES.get(),
        executor_entries: COUNTER_LOOP_EXECUTOR_ENTRIES.get(),
        key_matches: COUNTER_LOOP_KEY_MATCHES.get(),
        binding_successes: COUNTER_LOOP_BINDING_SUCCESSES.get(),
        run_invocations: COUNTER_LOOP_RUN_INVOCATIONS.get(),
        scope_successes: COUNTER_LOOP_SCOPE_SUCCESSES.get(),
        after_effect_yields: COUNTER_LOOP_AFTER_EFFECT_YIELDS.get(),
        native_returns: COUNTER_LOOP_NATIVE_RETURNS.get(),
        scope_refusal: COUNTER_LOOP_SCOPE_REFUSAL.with(|refusal| refusal.borrow().clone()),
    }
}

#[cfg(all(test, feature = "scoped-term-control-jit"))]
fn is_counter_loop_test_target(
    callable: &dreamvm_code_server::CallableGenerationLease,
    entry_ip: usize,
    arity: u32,
) -> bool {
    let module = callable.module().module();
    module.module_name().as_str() == "subsys_counters"
        && module.function_at_ip(entry_ip).is_some_and(|head| {
            head.arity == arity
                && module
                    .atom_image
                    .get(head.name)
                    .is_some_and(|name| name.as_str() == "add_loop")
        })
}

#[cfg(all(test, feature = "scoped-term-control-jit"))]
struct CounterLoopTestExecutor {
    service: Weak<NativeCodeService>,
}

#[cfg(all(test, feature = "scoped-term-control-jit"))]
impl NativeLocalCallEntryProbe for CounterLoopTestExecutor {
    fn should_nominate(
        &self,
        _callable: &dreamvm_code_server::CallableGenerationLease,
        _entry_ip: usize,
        _arity: u32,
        _bifs: &BifTable,
    ) -> bool {
        false
    }

    fn should_nominate_term_control(
        &self,
        callable: &dreamvm_code_server::CallableGenerationLease,
        entry_ip: usize,
        arity: u32,
        _bifs: &BifTable,
    ) -> bool {
        COUNTER_LOOP_PROBE_CALLS.set(COUNTER_LOOP_PROBE_CALLS.get().saturating_add(1));
        let is_target = is_counter_loop_test_target(callable, entry_ip, arity);
        if is_target {
            COUNTER_LOOP_TARGET_PROBES.set(COUNTER_LOOP_TARGET_PROBES.get().saturating_add(1));
        }
        let matched = self
            .service
            .upgrade()
            .and_then(|service| counter_loop_artifact_key(&service, callable, entry_ip, arity))
            .is_some();
        if matched {
            COUNTER_LOOP_PROBE_MATCHES.set(COUNTER_LOOP_PROBE_MATCHES.get().saturating_add(1));
        }
        matched
    }
}

#[cfg(all(test, feature = "scoped-term-control-jit"))]
impl SelectedNativeExecutor for CounterLoopTestExecutor {
    fn execution_available(&self) -> bool {
        if !cfg!(all(
            target_arch = "x86_64",
            target_os = "linux",
            target_endian = "little"
        )) {
            return false;
        }
        let Some(service) = self.service.upgrade() else {
            return false;
        };
        let admitted = {
            let state = lock(&service.inner.state);
            state.lifecycle == ServiceLifecycle::Open
                && !state.bindings.is_empty()
                && !state.cold_entries.is_empty()
                && service._pairing.is_some()
        };
        admitted && lock(&service.sender).is_some()
    }

    fn enter<'store>(
        &self,
        mut lease: SelectedNativeRunLease<'store>,
        request: NativeLocalCallEntryRequest,
    ) -> SelectedNativeRunResult<'store> {
        COUNTER_LOOP_EXECUTOR_ENTRIES.set(COUNTER_LOOP_EXECUTOR_ENTRIES.get().saturating_add(1));
        let Some(service) = self.service.upgrade() else {
            return SelectedNativeRunResult::new(lease, SelectedNativeOutcome::ContinueBytecode);
        };
        let key = counter_loop_artifact_key(
            &service,
            request.callable(),
            request.entry_ip(),
            request.arity(),
        );
        if key.is_some() {
            COUNTER_LOOP_KEY_MATCHES.set(COUNTER_LOOP_KEY_MATCHES.get().saturating_add(1));
        }
        let binding = key.and_then(|key| {
            lease.with_native_binding(|server, _bifs| {
                service
                    .bind_counter_loop_callable_head(
                        server,
                        request.callable(),
                        request.entry_ip(),
                        request.arity(),
                        key,
                    )
                    .ok()
            })
        });
        if binding.is_some() {
            COUNTER_LOOP_BINDING_SUCCESSES
                .set(COUNTER_LOOP_BINDING_SUCCESSES.get().saturating_add(1));
        }
        drop(service);
        let Some(binding) = binding else {
            return SelectedNativeRunResult::new(lease, SelectedNativeOutcome::ContinueBytecode);
        };
        run_counter_loop(lease, request, binding)
    }
}

#[cfg(feature = "scoped-term-control-jit")]
fn counter_loop_artifact_key(
    service: &NativeCodeService,
    callable: &dreamvm_code_server::CallableGenerationLease,
    entry_ip: usize,
    arity: u32,
) -> Option<ArtifactKeyDigest> {
    let module = callable.module().module();
    let BeamSourceIdentity::RawBeam(source) = module.metadata.source_identity else {
        return None;
    };
    let state = lock(&service.inner.state);
    if state.lifecycle != ServiceLifecycle::Open {
        return None;
    }
    let index = state.find_counter_loop_head(source, entry_ip, arity)?;
    let entry = state.entry(index);
    let key = entry.identity.canonical?;
    let EntryState::Owned {
        artifact_key,
        product,
    } = &entry.state
    else {
        return None;
    };
    if *artifact_key != key {
        return None;
    }
    let Some(StoredArtifact::Production(artifact)) = &product.artifact else {
        return None;
    };
    let (Some(packet), Some(text)) = (artifact.counter_loop_packet(), artifact.text.as_ref())
    else {
        return None;
    };
    let head = module.function_at_ip(entry_ip)?;
    if head.arity != arity
        || module.label_offsets.get(&head.entry) != Some(&entry_ip)
        || packet.plan.execution().source.entry != head.entry
        || text.qualified_counter_loop_entry(packet).is_none()
    {
        return None;
    }
    Some(key)
}

struct Executor {
    service: Weak<NativeCodeService>,
}
impl NativeLocalCallEntryProbe for Executor {
    #[cfg(feature = "scoped-term-control-jit")]
    fn should_nominate_term_control(
        &self,
        callable: &dreamvm_code_server::CallableGenerationLease,
        entry_ip: usize,
        arity: u32,
        bifs: &BifTable,
    ) -> bool {
        let Some(service) = self.service.upgrade() else {
            return false;
        };
        // ABI 3.1 readiness is joined to this exact callable generation,
        // source head, and sealed artifact key. It never selects by MFA.
        if counter_loop_artifact_key(&service, callable, entry_ip, arity).is_some() {
            return true;
        }
        if service.term_entry_ready(callable, entry_ip, arity) {
            return true;
        }

        let term_product = dreamvm_native_code::NativeExecutionProduct::ScopedTermControlAbi30;
        if service.observe_cold_product_entry(callable, entry_ip, arity, term_product) {
            let declaration = service
                .inner
                .plan
                .limits()
                .artifact()
                .prebuild_declaration();
            let request = service.request_term_head(
                callable.module().module(),
                entry_ip,
                arity,
                bifs,
                declaration,
            );
            let ready = matches!(&request, NativeTextRequest::Owned)
                && service.term_entry_ready(callable, entry_ip, arity);
            let pending = matches!(&request, NativeTextRequest::Pending(_));
            service.observe_cold_product_result(callable, entry_ip, arity, &request, term_product);
            drop(request);
            if ready || pending {
                return ready;
            }
        }

        // The counter-loop product has its own cold row and permanent
        // NoDefinitions refusal. A declined ABI 3.0 source can therefore
        // reach this independent complete-region producer without repeating
        // either product's source preparation.
        let counter_product =
            dreamvm_native_code::NativeExecutionProduct::ScopedTermControlCounterLoopAbi31;
        if !service.observe_cold_product_entry(callable, entry_ip, arity, counter_product) {
            return false;
        }
        let declaration = service
            .inner
            .plan
            .limits()
            .artifact()
            .prebuild_declaration();
        let request = service.request_counter_loop_head(
            callable.module().module(),
            entry_ip,
            arity,
            bifs,
            declaration,
        );
        let ready = matches!(&request, NativeTextRequest::Owned)
            && counter_loop_artifact_key(&service, callable, entry_ip, arity).is_some();
        service.observe_cold_product_result(callable, entry_ip, arity, &request, counter_product);
        drop(request);
        ready
    }
    fn should_nominate(
        &self,
        callable: &dreamvm_code_server::CallableGenerationLease,
        entry_ip: usize,
        arity: u32,
        bifs: &BifTable,
    ) -> bool {
        if !(1..=2).contains(&arity) {
            return false;
        }
        let Some(service) = self.service.upgrade() else {
            return false;
        };
        if service.integer_entry_ready(callable, entry_ip, arity) {
            return true;
        }
        if !service.observe_cold_integer_entry(callable, entry_ip, arity) {
            return false;
        }
        let declaration = service
            .inner
            .plan
            .limits()
            .artifact()
            .prebuild_declaration();
        let request = service.request_module(callable.module().module(), bifs, declaration);
        let ready = matches!(&request, NativeTextRequest::Owned)
            && service.integer_entry_ready(callable, entry_ip, arity);
        service.observe_cold_request_result(callable, entry_ip, arity, &request);
        drop(request);
        ready
    }
}
impl SelectedNativeExecutor for Executor {
    fn execution_available(&self) -> bool {
        if !cfg!(all(
            target_arch = "x86_64",
            target_os = "linux",
            target_endian = "little"
        )) {
            return false;
        }
        let Some(service) = self.service.upgrade() else {
            return false;
        };
        let admitted = {
            let state = lock(&service.inner.state);
            state.lifecycle == ServiceLifecycle::Open
                && !state.bindings.is_empty()
                && !state.cold_entries.is_empty()
                && service._pairing.is_some()
        };
        admitted && lock(&service.sender).is_some()
    }

    fn enter<'store>(
        &self,
        mut lease: SelectedNativeRunLease<'store>,
        request: NativeLocalCallEntryRequest,
    ) -> SelectedNativeRunResult<'store> {
        let Some(service) = self.service.upgrade() else {
            return SelectedNativeRunResult::new(lease, SelectedNativeOutcome::ContinueBytecode);
        };
        #[cfg(feature = "scoped-term-control-jit")]
        if let Some(key) = counter_loop_artifact_key(
            &service,
            request.callable(),
            request.entry_ip(),
            request.arity(),
        ) {
            let binding = lease.with_native_binding(|server, _bifs| {
                service
                    .bind_counter_loop_callable_head(
                        server,
                        request.callable(),
                        request.entry_ip(),
                        request.arity(),
                        key,
                    )
                    .ok()
            });
            drop(service);
            return match binding {
                Some(binding) => run_counter_loop(lease, request, binding),
                None => {
                    SelectedNativeRunResult::new(lease, SelectedNativeOutcome::ContinueBytecode)
                }
            };
        }
        let binding = lease.with_native_binding(|server, bifs| {
            // An owned artifact has already completed preparation. Do not
            // rebuild its compiler Context on an ordinary native entry hit.
            if let Ok(binding) = service.bind_callable_head(
                server,
                request.callable(),
                Some((request.entry_ip(), request.arity())),
            ) {
                return Some(binding);
            }
            let declaration = service
                .inner
                .plan
                .limits()
                .artifact()
                .prebuild_declaration();
            match service.request_module(
                request.callable().module().module(),
                bifs.as_ref(),
                declaration,
            ) {
                NativeTextRequest::Owned => service
                    .bind_callable_head(
                        server,
                        request.callable(),
                        Some((request.entry_ip(), request.arity())),
                    )
                    .ok(),
                NativeTextRequest::Pending(waiter) => {
                    drop(waiter);
                    None
                }
                NativeTextRequest::Bypass(_) => None,
            }
        });
        drop(service);
        let Some(binding) = binding else {
            return SelectedNativeRunResult::new(lease, SelectedNativeOutcome::ContinueBytecode);
        };
        #[cfg(feature = "scoped-term-control-jit")]
        if binding
            .binding
            .artifact
            .as_ref()
            .is_some_and(|artifact| artifact.term_packet().is_some())
        {
            return run_term(lease, Box::new(TermContinuation { request, binding }));
        }
        let Some(scratch) = Scratch::new(&binding) else {
            return SelectedNativeRunResult::new(lease, SelectedNativeOutcome::ContinueBytecode);
        };
        run(
            lease,
            Box::new(Continuation {
                request,
                binding,
                scratch: Some(scratch),
                external: None,
            }),
        )
    }
}
struct Continuation {
    request: NativeLocalCallEntryRequest,
    binding: CodeBindingLease,
    scratch: Option<Scratch>,
    external: Option<PreparedNativeExternalCaller>,
}
impl SelectedNativeContinuation for Continuation {
    fn invocation(&self) -> &NativeLocalCallEntryRequest {
        &self.request
    }
    fn resume_in_scope(
        mut self: Box<Self>,
        mut scope: SelectedNativeRunScope<'_, '_>,
    ) -> SelectedNativeScopedRunResult {
        // A retained Yield already owns preadmitted scratch and any external
        // attachment. Cold preparation remains outside this lexical borrower.
        let result = {
            let Continuation {
                request,
                binding,
                scratch,
                ..
            } = self.as_mut();
            let Some(scratch) = scratch.as_mut() else {
                return SelectedNativeScopedRunResult::new(
                    SelectedNativeOutcome::ContinueBytecode,
                    Some(self),
                );
            };
            scope.with_native_local_call_entry(request, |mut loan| {
                execute(binding, request, scratch, &mut loan)
            })
        };
        #[cfg(test)]
        if matches!(result, Ok(Ok(_))) {
            observation::record_scoped_resume(
                self.request
                    .callable()
                    .module()
                    .module()
                    .metadata
                    .source_identity,
            );
        }
        if matches!(result, Ok(Ok(NativeExit::Yield | NativeExit::External))) {
            SelectedNativeScopedRunResult::new(finish_invocation(self, result), None)
        } else {
            let outcome = if matches!(result, Ok(Err(()))) {
                SelectedNativeOutcome::ProtocolFailure { displaced: None }
            } else {
                SelectedNativeOutcome::ContinueBytecode
            };
            SelectedNativeScopedRunResult::new(outcome, Some(self))
        }
    }
    fn resume<'store>(
        self: Box<Self>,
        lease: SelectedNativeRunLease<'store>,
    ) -> SelectedNativeRunResult<'store> {
        run(lease, self)
    }
}
fn run<'store>(
    mut lease: SelectedNativeRunLease<'store>,
    mut continuation: Box<Continuation>,
) -> SelectedNativeRunResult<'store> {
    if continuation.scratch.is_none() {
        continuation.scratch = Scratch::new(&continuation.binding);
        if continuation.scratch.is_none() {
            return SelectedNativeRunResult::new(lease, SelectedNativeOutcome::ContinueBytecode);
        }
    }
    let external_calls = continuation
        .binding
        .binding
        .artifact
        .as_ref()
        .and_then(|artifact| artifact.integer_packet())
        .is_some_and(|packet| packet.has_external_calls());
    if external_calls && continuation.external.is_none() {
        let Ok(prepared) = lease.prepare_external_caller(&continuation.request) else {
            return SelectedNativeRunResult::new(lease, SelectedNativeOutcome::ContinueBytecode);
        };
        continuation.external = Some(prepared);
    }
    let result = {
        let Continuation {
            request,
            binding,
            scratch,
            ..
        } = continuation.as_mut();
        lease.with_native_local_call_entry(request, |mut loan| {
            execute(
                binding,
                request,
                scratch.as_mut().expect("preadmitted scratch"),
                &mut loan,
            )
        })
    };
    SelectedNativeRunResult::new(lease, finish_invocation(continuation, result))
}
fn finish_invocation(
    mut continuation: Box<Continuation>,
    result: Result<Result<NativeExit, ()>, dreamvm_sched::SelectedNativeLoanRefusal>,
) -> SelectedNativeOutcome {
    match result {
        Ok(Ok(NativeExit::Yield)) => SelectedNativeOutcome::Yield(continuation),
        Ok(Ok(NativeExit::External)) => {
            // Canonical stacks now own every value. Park only inert control.
            drop(continuation.scratch.take());
            let prepared = continuation
                .external
                .take()
                .expect("preadmitted external control");
            SelectedNativeOutcome::ParkExternal(prepared.park(continuation))
        }
        Ok(Ok(NativeExit::Bytecode)) | Err(_) => SelectedNativeOutcome::ContinueBytecode,
        Ok(Err(())) => SelectedNativeOutcome::ProtocolFailure { displaced: None },
    }
}

struct Scratch {
    x: [u64; 2],
    y: [u64; 1],
    parents: Vec<u64>,
    typed_parents: Vec<NativeIntegerParent>,
    metadata: [u64; 4],
}
impl Scratch {
    fn new(binding: &CodeBindingLease) -> Option<Self> {
        let packet = binding.binding.artifact.as_ref()?.integer_packet()?;
        // This initial admission is a bounded capacity, not a claimed peak or
        // a semantic recursion limit. A full bank deopts before its next push.
        let capacity = usize::try_from(packet.maximum_parent_records())
            .ok()?
            .min(256);
        #[cfg(test)]
        let capacity = capacity.min(observation::capacity(
            binding
                .binding
                .generation
                .as_ref()?
                .admission
                .as_ref()?
                .module()
                .module()
                .metadata
                .source_identity,
        ));
        let mut parents = Vec::new();
        parents.try_reserve_exact(capacity.checked_mul(2)?).ok()?;
        parents.resize(capacity * 2, 0);
        let mut typed_parents = Vec::new();
        typed_parents.try_reserve_exact(capacity).ok()?;
        Some(Self {
            x: [0; 2],
            y: [0; 1],
            parents,
            typed_parents,
            metadata: [0; 4],
        })
    }
}
fn encode(slot: NativeIntegerSlot) -> Result<u64, ()> {
    let proof = execution_word_proof();
    let word = match slot {
        NativeIntegerSlot::Small(value) => proof.small(value).map_err(|_| ())?,
        NativeIntegerSlot::Nil => proof.nil(),
        NativeIntegerSlot::NonValue => proof.non_value(),
    };
    Ok(proof.execution_bits(word))
}
fn decode(bits: u64) -> Result<NativeIntegerSlot, ()> {
    match execution_word_proof().classify_raw(bits).map_err(|_| ())? {
        DecodedExecutionWord::Small(value) => Ok(NativeIntegerSlot::Small(value)),
        DecodedExecutionWord::Nil => Ok(NativeIntegerSlot::Nil),
        DecodedExecutionWord::NonValue => Ok(NativeIntegerSlot::NonValue),
        DecodedExecutionWord::Atom(_)
        | DecodedExecutionWord::Direct(_)
        | DecodedExecutionWord::External(_) => Err(()),
    }
}
#[derive(Clone, Copy)]
enum NativeExit {
    Bytecode,
    Yield,
    External,
}
fn execute(
    binding: &CodeBindingLease,
    request: &NativeLocalCallEntryRequest,
    scratch: &mut Scratch,
    loan: &mut NativeLocalCallLoan<'_, '_, dreamvm_sched::LatencyPolicy>,
) -> Result<NativeExit, ()> {
    if !binding.matches_activation(loan.callable()) {
        return Ok(NativeExit::Bytecode);
    }
    let artifact = binding.binding.artifact.as_ref().ok_or(())?;
    let packet = artifact.integer_packet().ok_or(())?;
    let module = request.callable().module().module();
    let Some(head) = module.functions.iter().find(|function| {
        module.label_offsets.get(&function.entry) == Some(&request.entry_ip())
            && function.arity == request.arity()
    }) else {
        return Ok(NativeExit::Bytecode);
    };
    let identity = dreamvm_native_code::NativeFunctionIdentity::new(
        head.entry.0,
        dreamvm_native_code::NativeFunctionRole::ExecutionWordIntegerEntry,
    );
    let Some(entry) = artifact
        .text
        .as_ref()
        .ok_or(())?
        .integer_entry_bytes(identity)
    else {
        return Ok(NativeExit::Bytecode);
    };
    let initial = match loan.frame() {
        Ok(frame) => frame,
        Err(_) => return Ok(NativeExit::Bytecode),
    };
    if initial.resume == 0
        && (initial.source.offset.index() != request.entry_ip()
            || initial.source.function.entry != head.entry
            || initial
                .x
                .iter()
                .take(request.arity() as usize)
                .any(|slot| !matches!(slot, NativeIntegerSlot::Small(_))))
    {
        return Ok(NativeExit::Bytecode);
    }
    let capacity = scratch.parents.len() / 2;
    if initial.parent_count > capacity || loan.prepare_parent_capacity(capacity).is_err() {
        return Ok(NativeExit::Bytecode);
    }
    scratch.x = [encode(initial.x[0])?, encode(initial.x[1])?];
    scratch.y = [encode(initial.y[0])?];
    scratch.typed_parents.clear();
    for index in 0..initial.parent_count {
        let parent = loan.parent(index).map_err(|_| ())?;
        scratch.parents[index * 2] = encode(parent.y0)?;
        scratch.parents[index * 2 + 1] = parent.return_coordinate;
        scratch.typed_parents.push(parent);
    }
    packet
        .verify_parent_records(
            &scratch.parents,
            initial.parent_count as u32,
            capacity as u32,
        )
        .map_err(|_| ())?;
    if initial.resume != 0 {
        let site = packet
            .verify_current_frame(initial.source, 2, 1)
            .map_err(|_| ())?;
        if initial.resume != initial.source.offset.index() as u64 + 1
            || initial.frame_words != site.frame_words()
        {
            return Err(());
        }
    }
    let original_x = scratch.x;
    let original_y = scratch.y;
    scratch.metadata = [
        i64::from(initial.reductions) as u64,
        initial.observed_epoch,
        initial.resume,
        initial.parent_count as u64,
    ];
    let original_metadata = scratch.metadata;
    let status = {
        let mut inputs = IntegerEntryInputs::new(
            loan.code_epoch(),
            &mut scratch.x,
            &mut scratch.y,
            &mut scratch.parents,
            &mut scratch.metadata,
            initial.reductions,
            initial.observed_epoch,
            initial.resume,
            initial.parent_count,
        )
        .ok_or(())?;
        let (runtime, code, frame) = inputs.contexts();
        // SAFETY: the sole loader sealed this exact nonempty role7 definition
        // and its closed local SystemV body. The exact generation binding and
        // original resident loan remain live. Actual adapter types borrow all
        // bounded banks and the original AtomicU64 for this synchronous call.
        // No generated pointer is retained or decoded as term ownership.
        unsafe {
            let entry: unsafe extern "C" fn(*const u8, *const u8, *mut u8) -> u32 =
                core::mem::transmute(entry.as_ptr());
            entry(runtime, code, frame)
        }
    };
    #[cfg(test)]
    observation::record(module.metadata.source_identity, initial.resume != 0, status);
    if status == 4 {
        let unchanged_parents = scratch
            .typed_parents
            .iter()
            .enumerate()
            .all(|(index, parent)| {
                encode(parent.y0).ok() == Some(scratch.parents[index * 2])
                    && parent.return_coordinate == scratch.parents[index * 2 + 1]
            });
        return if scratch.x == original_x
            && scratch.y == original_y
            && scratch.metadata == original_metadata
            && unchanged_parents
        {
            Ok(NativeExit::Bytecode)
        } else {
            Err(())
        };
    }
    let reductions = i32::try_from(scratch.metadata[0] as i64).map_err(|_| ())?;
    if reductions > initial.reductions || scratch.metadata[1] != initial.observed_epoch {
        return Err(());
    }
    let active = u32::try_from(scratch.metadata[3]).map_err(|_| ())?;
    let verified = packet
        .verify_parent_records(&scratch.parents, active, capacity as u32)
        .map_err(|_| ())?;
    if status == 0 {
        if active != 0 {
            return Err(());
        }
        let returned = packet
            .execution()
            .iter()
            .flat_map(|ir| ir.instructions())
            .find(|node| node.source.offset.index() as u64 + 1 == scratch.metadata[2])
            .ok_or(())?;
        if !matches!(
            module.instructions.get(returned.source.offset.index()),
            Some(dreamvm_ir::Instruction::Return)
        ) {
            return Err(());
        }
        loan.publish_return(decode(scratch.x[0])?, reductions)
            .map_err(|_| ())?;
        return Ok(NativeExit::Bytecode);
    }
    if !matches!(status, 1..=3) {
        return Err(());
    }
    let source_selector = scratch.metadata[2];
    let site = packet
        .sites()
        .iter()
        .find(|site| site.source().offset.index() as u64 + 1 == source_selector)
        .ok_or(())?;
    packet
        .verify_current_frame(site.source(), 2, 1)
        .map_err(|_| ())?;
    scratch.typed_parents.clear();
    for record in scratch.parents.chunks_exact(2).take(active as usize) {
        scratch.typed_parents.push(NativeIntegerParent {
            y0: decode(record[0])?,
            return_coordinate: record[1],
        });
    }
    let frame = NativeIntegerFrame {
        x: [decode(scratch.x[0])?, decode(scratch.x[1])?],
        y: [decode(scratch.y[0])?],
        frame_words: site.frame_words(),
        parent_count: active as usize,
        source: site.source(),
        resume: source_selector,
        reductions,
        observed_epoch: scratch.metadata[1],
    };
    loan.publish_before_instruction(
        frame,
        &scratch.typed_parents,
        verified.actions(),
        site.debit(),
        site,
    )
    .map_err(|_| ())?;
    // Interrupt deopts to ordinary bytecode, which processes changed code/trace
    // policy. Only an unchanged-epoch reduction yield retains native control.
    if status == 3
        && let Some(action) = packet.external_call(site.source())
    {
        loan.park_external_caller(action).map_err(|_| ())?;
        return Ok(NativeExit::External);
    }
    Ok(if status == 1 {
        NativeExit::Yield
    } else {
        NativeExit::Bytecode
    })
}

#[cfg(feature = "scoped-term-control-jit")]
struct TermContinuation {
    request: NativeLocalCallEntryRequest,
    binding: CodeBindingLease,
}
#[cfg(feature = "scoped-term-control-jit")]
impl SelectedNativeContinuation for TermContinuation {
    fn invocation(&self) -> &NativeLocalCallEntryRequest {
        &self.request
    }
    fn resume_in_scope(
        self: Box<Self>,
        mut scope: SelectedNativeRunScope<'_, '_>,
    ) -> SelectedNativeScopedRunResult {
        let result = {
            let Some(artifact) = self.binding.binding.artifact.as_ref() else {
                return SelectedNativeScopedRunResult::new(
                    SelectedNativeOutcome::ProtocolFailure { displaced: None },
                    Some(self),
                );
            };
            let Some(packet) = artifact.term_packet() else {
                return SelectedNativeScopedRunResult::new(
                    SelectedNativeOutcome::ProtocolFailure { displaced: None },
                    Some(self),
                );
            };
            scope.with_native_term_control_entry(&self.request, packet, |scope| {
                execute_term(
                    artifact,
                    packet,
                    scope,
                    self.request
                        .callable()
                        .module()
                        .module()
                        .metadata
                        .source_identity,
                )
            })
        };
        let (outcome, retained) = finish_term_invocation(result);
        if retained {
            SelectedNativeScopedRunResult::new(SelectedNativeOutcome::Yield(self), None)
        } else {
            SelectedNativeScopedRunResult::new(outcome, Some(self))
        }
    }
    fn resume<'store>(
        self: Box<Self>,
        lease: SelectedNativeRunLease<'store>,
    ) -> SelectedNativeRunResult<'store> {
        run_term(lease, self)
    }
}
#[cfg(feature = "scoped-term-control-jit")]
fn run_term<'store>(
    mut lease: SelectedNativeRunLease<'store>,
    continuation: Box<TermContinuation>,
) -> SelectedNativeRunResult<'store> {
    let result = {
        let Some(artifact) = continuation.binding.binding.artifact.as_ref() else {
            return SelectedNativeRunResult::new(
                lease,
                SelectedNativeOutcome::ProtocolFailure { displaced: None },
            );
        };
        let Some(packet) = artifact.term_packet() else {
            return SelectedNativeRunResult::new(
                lease,
                SelectedNativeOutcome::ProtocolFailure { displaced: None },
            );
        };
        lease.with_native_term_control_entry(&continuation.request, packet, |scope| {
            execute_term(
                artifact,
                packet,
                scope,
                continuation
                    .request
                    .callable()
                    .module()
                    .module()
                    .metadata
                    .source_identity,
            )
        })
    };
    let (outcome, retained) = finish_term_invocation(result);
    let outcome = if retained {
        SelectedNativeOutcome::Yield(continuation)
    } else {
        drop(continuation);
        outcome
    };
    SelectedNativeRunResult::new(lease, outcome)
}
#[cfg(feature = "scoped-term-control-jit")]
fn execute_term<'services, 'scope, 'loan, 'heap, 'plan>(
    artifact: &SelectedArtifactOwner,
    packet: &'plan dreamvm_native_statepoint::TermControlPlan,
    scope: &mut dreamvm_interp::NativeTermControlInvocationScope<
        'services,
        'scope,
        'loan,
        'heap,
        'plan,
        dreamvm_interp::LatencyPolicy,
    >,
    source: BeamSourceIdentity,
) -> crate::execution_word_lowering::term_invocation::TermInvocationResult {
    #[cfg(test)]
    let resumed = scope.source_ordinal() != Some(packet.entry());
    let result = crate::execution_word_lowering::term_invocation::invoke(
        artifact.text.as_deref(),
        packet,
        scope,
    );
    #[cfg(test)]
    observation::record_term(
        source,
        packet.sites()[packet.entry() as usize]
            .source
            .offset
            .index(),
        packet.execution().function.arity,
        resumed,
        result.status,
    );
    #[cfg(not(test))]
    let _ = source;
    result
}
#[cfg(feature = "scoped-term-control-jit")]
fn finish_term_invocation(
    result: Result<
        crate::execution_word_lowering::term_invocation::TermInvocationResult,
        dreamvm_sched::SelectedNativeLoanRefusal,
    >,
) -> (SelectedNativeOutcome, bool) {
    use dreamvm_interp::NativeTermControlResult as Result;
    let Ok(result) = result else {
        return (SelectedNativeOutcome::ContinueBytecode, false);
    };
    let (output, panic) = result
        .output
        .map_or((None, None), |escape| escape.into_parts());
    if let Some(payload) = panic {
        return (
            SelectedNativeOutcome::FrameworkPanic {
                payload,
                displaced: output,
            },
            false,
        );
    }
    match (result.status, output) {
        (0, Some(Result::Return(request))) => (SelectedNativeOutcome::Return(request), false),
        (1 | 2, Some(Result::Pending(error))) => (SelectedNativeOutcome::Pending(error), false),
        (5, Some(Result::BudgetBeforeInstruction)) => {
            (SelectedNativeOutcome::ContinueBytecode, true)
        }
        (6, Some(Result::EpochBeforeInstruction))
        | (4, Some(Result::BeforeInstructionDeopt))
        | (1, Some(Result::HeapCheckPending))
        | (7, None) => (SelectedNativeOutcome::ContinueBytecode, false),
        (_, displaced) => (SelectedNativeOutcome::ProtocolFailure { displaced }, false),
    }
}

#[cfg(feature = "scoped-term-control-jit")]
fn run_counter_loop<'store>(
    mut lease: SelectedNativeRunLease<'store>,
    request: NativeLocalCallEntryRequest,
    binding: CodeBindingLease,
) -> SelectedNativeRunResult<'store> {
    #[cfg(test)]
    COUNTER_LOOP_RUN_INVOCATIONS.set(COUNTER_LOOP_RUN_INVOCATIONS.get().saturating_add(1));
    let result = {
        let Some(artifact) = binding.binding.artifact.as_ref() else {
            return SelectedNativeRunResult::new(
                lease,
                SelectedNativeOutcome::ProtocolFailure { displaced: None },
            );
        };
        let Some(packet) = artifact.counter_loop_packet() else {
            return SelectedNativeRunResult::new(
                lease,
                SelectedNativeOutcome::ProtocolFailure { displaced: None },
            );
        };
        let Some(text) = artifact.text.as_deref() else {
            return SelectedNativeRunResult::new(
                lease,
                SelectedNativeOutcome::ProtocolFailure { displaced: None },
            );
        };
        lease.with_native_counter_loop_entry(
            &request,
            &packet.plan,
            packet.bif,
            |scope| {
                crate::execution_word_lowering::counter_loop_invocation::invoke(
                    Some(text), packet, scope,
                )
            },
        )
        .map(|(status, outcome, panic)| {
            crate::execution_word_lowering::counter_loop_invocation::CounterLoopInvocationResult {
                status,
                outcome,
                panic,
            }
        })
    };
    #[cfg(test)]
    if result.as_ref().is_ok_and(|result| {
        matches!(
            result.outcome.as_ref(),
            Some(dreamvm_interp::NativeCounterLoopOutcome::YieldAfterEffect)
        )
    }) {
        COUNTER_LOOP_AFTER_EFFECT_YIELDS
            .set(COUNTER_LOOP_AFTER_EFFECT_YIELDS.get().saturating_add(1));
    }
    #[cfg(test)]
    if result.as_ref().is_ok_and(|result| {
        matches!(
            result.outcome.as_ref(),
            Some(dreamvm_interp::NativeCounterLoopOutcome::Return(_))
        )
    }) {
        COUNTER_LOOP_NATIVE_RETURNS.set(COUNTER_LOOP_NATIVE_RETURNS.get().saturating_add(1));
    }
    #[cfg(test)]
    match &result {
        Ok(_) => {
            COUNTER_LOOP_SCOPE_SUCCESSES.set(COUNTER_LOOP_SCOPE_SUCCESSES.get().saturating_add(1))
        }
        Err(dreamvm_sched::SelectedNativeLoanRefusal::NotBeam) => {
            COUNTER_LOOP_SCOPE_REFUSAL.with(|slot| {
                slot.replace(Some("NotBeam".to_owned()));
            });
        }
        Err(dreamvm_sched::SelectedNativeLoanRefusal::Entry(refusal)) => {
            COUNTER_LOOP_SCOPE_REFUSAL.with(|slot| {
                slot.replace(Some(format!("Entry({refusal:?})")));
            });
        }
    }
    let outcome = finish_counter_loop_invocation(result);
    SelectedNativeRunResult::new(lease, outcome)
}

#[cfg(feature = "scoped-term-control-jit")]
fn finish_counter_loop_invocation(
    result: Result<
        crate::execution_word_lowering::counter_loop_invocation::CounterLoopInvocationResult,
        dreamvm_sched::SelectedNativeLoanRefusal,
    >,
) -> SelectedNativeOutcome {
    use dreamvm_interp::{NativeCounterLoopOutcome as Counter, NativeTermControlResult as Term};

    let Ok(result) = result else {
        return SelectedNativeOutcome::ContinueBytecode;
    };
    let displaced = result.outcome.map(|outcome| match outcome {
        Counter::BeforeEffect => Term::BeforeInstructionDeopt,
        Counter::YieldBeforeEffect | Counter::YieldAfterEffect => Term::BudgetBeforeInstruction,
        Counter::InterruptBeforeEffect | Counter::InterruptAfterEffect => {
            Term::EpochBeforeInstruction
        }
        Counter::Pending(error) => Term::Pending(error),
        Counter::Return(request) => Term::Return(request),
    });
    if let Some(payload) = result.panic {
        return SelectedNativeOutcome::FrameworkPanic { payload, displaced };
    }
    match (result.status, displaced) {
        (1, Some(Term::Return(request))) => SelectedNativeOutcome::Return(request),
        (1, Some(Term::Pending(error))) => SelectedNativeOutcome::Pending(error),
        (1, Some(Term::BudgetBeforeInstruction)) => SelectedNativeOutcome::ContinueBytecode,
        (1, Some(Term::EpochBeforeInstruction | Term::BeforeInstructionDeopt)) => {
            SelectedNativeOutcome::ContinueBytecode
        }
        (_, displaced) => SelectedNativeOutcome::ProtocolFailure { displaced },
    }
}

#[cfg(test)]
pub(super) mod observation {
    use super::*;
    #[derive(Clone, Copy, Debug)]
    pub(in crate::native_code_service) struct Counts {
        pub calls: u64,
        pub term_calls: u64,
        pub term_pending: u64,
        pub resumes: u64,
        pub scoped_resumes: u64,
        pub exits: [u64; 5],
    }
    #[derive(Clone, Copy)]
    struct Watch {
        source: Option<RawBeamSha256>,
        capacity: usize,
        term_head: Option<(usize, u32)>,
        counts: Counts,
    }
    std::thread_local! {
        static WATCH: std::cell::Cell<Watch> = const { std::cell::Cell::new(Watch {
            source:None,capacity:256,term_head:None,counts:Counts{calls:0,term_calls:0,term_pending:0,resumes:0,scoped_resumes:0,exits:[0;5]}
        }) };
    }
    pub(in crate::native_code_service) fn begin(source: RawBeamSha256, capacity: usize) {
        WATCH.set(Watch {
            source: Some(source),
            capacity,
            term_head: None,
            counts: Counts {
                calls: 0,
                term_calls: 0,
                term_pending: 0,
                resumes: 0,
                scoped_resumes: 0,
                exits: [0; 5],
            },
        });
    }
    pub(in crate::native_code_service) fn begin_term(
        source: RawBeamSha256,
        entry_ip: usize,
        arity: u32,
    ) {
        begin(source, 256);
        let mut watch = WATCH.get();
        watch.term_head = Some((entry_ip, arity));
        WATCH.set(watch);
    }
    pub(super) fn record_term(
        source: BeamSourceIdentity,
        entry_ip: usize,
        arity: u32,
        resumed: bool,
        status: u32,
    ) {
        record(source, resumed, status);
        let mut watch = WATCH.get();
        if matches!(source, BeamSourceIdentity::RawBeam(source) if Some(source) == watch.source)
            && watch.term_head == Some((entry_ip, arity))
            // Entry refusal also occurs before entering the retained machine
            // code. It cannot establish generated execution of this head.
            && status != 7
        {
            watch.counts.term_calls += 1;
            watch.counts.term_pending += u64::from(status == 1);
            WATCH.set(watch);
        }
    }
    pub(in crate::native_code_service) fn snapshot() -> Counts {
        WATCH.get().counts
    }
    pub(super) fn capacity(source: BeamSourceIdentity) -> usize {
        let watch = WATCH.get();
        if matches!(source,BeamSourceIdentity::RawBeam(source) if Some(source)==watch.source) {
            watch.capacity
        } else {
            256
        }
    }
    pub(super) fn record_scoped_resume(source: BeamSourceIdentity) {
        let mut watch = WATCH.get();
        if matches!(source,BeamSourceIdentity::RawBeam(source) if Some(source)==watch.source) {
            watch.counts.scoped_resumes += 1;
            WATCH.set(watch);
        }
    }
    pub(super) fn record(source: BeamSourceIdentity, resumed: bool, status: u32) {
        let mut watch = WATCH.get();
        if !matches!(source,BeamSourceIdentity::RawBeam(source) if Some(source)==watch.source) {
            return;
        }
        watch.counts.calls += 1;
        watch.counts.resumes += u64::from(resumed);
        if let Some(count) = watch.counts.exits.get_mut(status as usize) {
            *count += 1;
        }
        WATCH.set(watch);
    }
}
