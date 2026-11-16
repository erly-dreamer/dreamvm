//! Private selected entry under the original scheduler lease and typed loan.
use super::*;
use crate::execution_word_lowering::entry_adapter::IntegerEntryInputs;
use dreamvm_interp::{
    NativeIntegerFrame, NativeIntegerSlot, NativeLocalCallEntryProbe, NativeLocalCallEntryRequest,
    NativeLocalCallLoan,
};
use dreamvm_ir::{Instruction, Register};
use dreamvm_native_statepoint::{INTEGER_CURRENT_Y_WORDS, INTEGER_RUNNING_X_WORDS};
use dreamvm_sched::{
    PreparedNativeExternalCaller, SelectedNativeContinuation, SelectedNativeExecutor,
    SelectedNativeOutcome, SelectedNativeRunLease, SelectedNativeRunResult, SelectedNativeRunScope,
    SelectedNativeScopedRunResult, SelectedNativeServiceBackendFactory,
    SelectedNativeServiceConstruction, SelectedNativeServiceFactory,
};
use dreamvm_term::{DecodedExecutionWord, ExecutionWord, execution_word_proof};

#[cfg(feature = "nested-native-callers-consumer")]
mod nested_native_callers_consumer;
#[cfg(feature = "nested-native-callers-consumer")]
pub use nested_native_callers_consumer::run_nested_native_callers_benchmark as nested_native_callers_benchmark;
#[cfg(test)]
pub(super) mod deep_external_observation;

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
    build_selected_with_executor(plan, |service| Arc::new(Executor { service }))
}

#[cfg(test)]
pub(super) fn build_selected_integer(
    plan: VmNativeTextPlan,
) -> (SelectedNativeServiceConstruction, Weak<NativeCodeService>) {
    build_selected_with_executor(plan, |service| {
        Arc::new(IntegerAbi22Executor(Executor { service }))
    })
}

fn build_selected_with_executor(
    plan: VmNativeTextPlan,
    executor: impl FnOnce(Weak<NativeCodeService>) -> Arc<dyn SelectedNativeExecutor>,
) -> (SelectedNativeServiceConstruction, Weak<NativeCodeService>) {
    let handoff = Arc::new(Mutex::new(None));
    let owner = NativeCodeServiceFactory::new(LifecycleFactory(Arc::clone(&handoff))).build(plan);
    let service = lock(&handoff)
        .take()
        .expect("original lifecycle issues its weak provider");
    let construction = SelectedNativeServiceConstruction::new(owner, executor(service.clone()));
    (construction, service)
}

/// Test adapter for cases whose contract specifically exercises integer ABI
/// 2.2, independent of a feature-unified scoped-term product.
#[cfg(test)]
struct IntegerAbi22Executor(Executor);

#[cfg(test)]
impl NativeLocalCallEntryProbe for IntegerAbi22Executor {
    fn should_nominate(
        &self,
        callable: &dreamvm_code_server::CallableGenerationLease,
        entry_ip: usize,
        arity: u32,
        bifs: &BifTable,
        needs_word_transport: bool,
    ) -> bool {
        self.0
            .should_nominate(callable, entry_ip, arity, bifs, needs_word_transport)
    }

    fn ready_integer_entry(
        &self,
        callable: &dreamvm_code_server::CallableGenerationLease,
        entry_ip: usize,
        arity: u32,
        bifs: &BifTable,
        needs_word_transport: bool,
    ) -> bool {
        if !integer_entry_candidate_is_eligible(
            callable,
            entry_ip,
            arity,
            bifs,
            needs_word_transport,
        ) {
            return false;
        }
        // This test adapter selects only integer ABI 2.2, so the mixed
        // executor's higher-priority scoped-term refusal gate does not apply.
        self.0
            .service
            .upgrade()
            .is_some_and(|service| service.integer_entry_ready(callable, entry_ip, arity))
    }
}

#[cfg(test)]
impl SelectedNativeExecutor for IntegerAbi22Executor {
    fn execution_available(&self) -> bool {
        self.0.execution_available()
    }

    fn enter<'store>(
        &self,
        lease: SelectedNativeRunLease<'store>,
        request: NativeLocalCallEntryRequest,
    ) -> SelectedNativeRunResult<'store> {
        self.0.enter(lease, request)
    }

    fn enter_in_scope(
        &self,
        scope: SelectedNativeRunScope<'_, '_, '_, '_>,
        request: NativeLocalCallEntryRequest,
    ) -> Option<SelectedNativeScopedRunResult> {
        self.0.enter_in_scope(scope, request)
    }
}

struct Executor {
    service: Weak<NativeCodeService>,
}

fn integer_entry_candidate_is_eligible(
    callable: &dreamvm_code_server::CallableGenerationLease,
    entry_ip: usize,
    arity: u32,
    bifs: &BifTable,
    _needs_word_transport: bool,
) -> bool {
    if !(1..=2).contains(&arity) {
        return false;
    }
    let module = callable.module().module();
    let Some(head) = module.function_at_ip(entry_ip) else {
        return false;
    };
    let Some(range) = module.function_instruction_range(head) else {
        return false;
    };
    if integer_entry_is_declined_before_nomination(&module.instructions[range], bifs) {
        return false;
    }
    true
}

impl NativeLocalCallEntryProbe for Executor {
    fn nomination_is_terminal(
        &self,
        callable: &dreamvm_code_server::CallableGenerationLease,
        entry_ip: usize,
        arity: u32,
    ) -> bool {
        #[cfg(feature = "scoped-transaction-jit")]
        {
            let _ = (callable, entry_ip, arity);
            false
        }
        #[cfg(not(feature = "scoped-transaction-jit"))]
        {
            use dreamvm_native_code::NativeExecutionProduct as Product;
            let integer_done =
                !(1..=2).contains(&arity) || callable.module().module().jit_skip_get(entry_ip);
            #[cfg(feature = "scoped-term-control-jit")]
            let products = if integer_done {
                &[Product::ScopedTermControlAbi30][..]
            } else {
                &[
                    Product::ScopedTermControlAbi30,
                    Product::ExecutionWordIntegerScalarBinaryAbi22,
                ][..]
            };
            #[cfg(not(feature = "scoped-term-control-jit"))]
            let products = if integer_done {
                &[][..]
            } else {
                &[Product::ExecutionWordIntegerScalarBinaryAbi22][..]
            };
            callable
                .module()
                .native_nomination_products_are_refused(entry_ip, arity, products)
        }
    }

    fn ready_integer_entry(
        &self,
        callable: &dreamvm_code_server::CallableGenerationLease,
        entry_ip: usize,
        arity: u32,
        bifs: &BifTable,
        needs_word_transport: bool,
    ) -> bool {
        if !integer_entry_candidate_is_eligible(
            callable,
            entry_ip,
            arity,
            bifs,
            needs_word_transport,
        ) {
            return false;
        }
        self.service.upgrade().is_some_and(|service| {
            service.ready_integer_entry_without_nomination(callable, entry_ip, arity)
        })
    }

    #[cfg(feature = "scoped-term-control-jit")]
    fn should_nominate_term_control(
        &self,
        callable: &dreamvm_code_server::CallableGenerationLease,
        entry_ip: usize,
        arity: u32,
        bifs: &BifTable,
    ) -> bool {
        if callable.module().native_nomination_is_refused(
            entry_ip,
            arity,
            dreamvm_native_code::NativeExecutionProduct::ScopedTermControlAbi30,
        ) {
            return false;
        }
        let Some(service) = self.service.upgrade() else {
            return false;
        };
        if service.selected_term_control_entry_ready(callable, entry_ip, arity) {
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
        false
    }
    #[cfg(feature = "scoped-transaction-jit")]
    fn ready_transaction_entry(
        &self,
        callable: &dreamvm_code_server::CallableGenerationLease,
        entry_ip: usize,
        arity: u32,
    ) -> bool {
        self.service
            .upgrade()
            .is_some_and(|service| service.transaction_entry_ready(callable, entry_ip, arity))
    }
    #[cfg(feature = "scoped-transaction-jit")]
    fn should_nominate_transaction(
        &self,
        callable: &dreamvm_code_server::CallableGenerationLease,
        entry_ip: usize,
        arity: u32,
        bifs: &BifTable,
    ) -> bool {
        let Some(service) = self.service.upgrade() else {
            return false;
        };
        if service.transaction_entry_ready(callable, entry_ip, arity) {
            return true;
        }
        let product = dreamvm_native_code::NativeExecutionProduct::ScopedTransactionAbi35;
        if !service.observe_cold_product_entry(callable, entry_ip, arity, product) {
            return false;
        }
        let declaration = service
            .inner
            .plan
            .limits()
            .artifact()
            .prebuild_declaration();
        let request = service.request_transaction_head(
            callable.module().module(),
            entry_ip,
            arity,
            bifs,
            declaration,
        );
        let ready = matches!(&request, NativeTextRequest::Owned)
            && service.transaction_entry_ready(callable, entry_ip, arity);
        service.observe_cold_product_result(callable, entry_ip, arity, &request, product);
        ready
    }

    fn should_nominate(
        &self,
        callable: &dreamvm_code_server::CallableGenerationLease,
        entry_ip: usize,
        arity: u32,
        bifs: &BifTable,
        _needs_word_transport: bool,
    ) -> bool {
        #[cfg(test)]
        deep_external_observation::record_integer_nomination(callable);
        if !(1..=2).contains(&arity) {
            return false;
        }
        if callable.module().native_nomination_is_refused(
            entry_ip,
            arity,
            crate::execution_word_lowering::entry_adapter::INTEGER_EXECUTION_PRODUCT,
        ) {
            return false;
        }
        {
            let module = callable.module().module();
            let Some(head) = module.function_at_ip(entry_ip) else {
                return false;
            };
            let Some(range) = module.function_instruction_range(head) else {
                return false;
            };
            let instructions = &module.instructions[range];
            if integer_entry_is_declined_before_nomination(instructions, bifs) {
                // A leading atom move or unsupported integer instruction deopts
                // or refuses regardless of argument word transport. Mark the
                // entry skip bitmap before locking the cold directory.
                module.jit_skip_mark(entry_ip);
                return false;
            }
        }
        let Some(service) = self.service.upgrade() else {
            return false;
        };
        match service.probe_integer_entry(callable, entry_ip, arity) {
            IntegerEntryProbe::Ready => return true,
            IntegerEntryProbe::Declined => return false,
            IntegerEntryProbe::DeclinedForGeneration => {
                // The decline is recorded for this callable generation, so the
                // interpreter stops asking the service at this entry. A newly
                // loaded generation is a new module with a fresh bitmap.
                callable.module().module().jit_skip_mark(entry_ip);
                return false;
            }
            IntegerEntryProbe::Request => {}
        }
        let declaration = service
            .inner
            .plan
            .limits()
            .artifact()
            .prebuild_declaration();
        let request = service.request_integer_head(
            callable.module().module(),
            entry_ip,
            arity,
            bifs,
            declaration,
        );
        let ready = matches!(&request, NativeTextRequest::Owned)
            && service.integer_entry_ready(callable, entry_ip, arity);
        service.observe_cold_integer_head_result(callable, entry_ip, arity, &request);
        drop(request);
        ready
    }
}

fn bind_requested_entry(
    service: &NativeCodeService,
    server: &mut dreamvm_code_server::CodeServer,
    bifs: &BifTable,
    request: &NativeLocalCallEntryRequest,
) -> Option<CodeBindingLease> {
    // A warming term head can coexist with a ready integer module. Direct
    // requests must bind the integer product they were nominated for, even
    // while the separate term product is still building.
    let product = (request.entry_mode() == dreamvm_interp::NativeLocalCallEntryMode::Direct)
        .then_some(crate::execution_word_lowering::entry_adapter::INTEGER_EXECUTION_PRODUCT);
    let bind = |server: &mut dreamvm_code_server::CodeServer| {
        service.bind_callable_product_head(
            server,
            request.callable(),
            Some((request.entry_ip(), request.arity())),
            product,
        )
    };
    if let Ok(binding) = bind(server) {
        return Some(binding);
    }
    let declaration = service
        .inner
        .plan
        .limits()
        .artifact()
        .prebuild_declaration();
    match service.request_integer_head(
        request.callable().module().module(),
        request.entry_ip(),
        request.arity(),
        bifs,
        declaration,
    ) {
        NativeTextRequest::Owned => bind(server).ok(),
        NativeTextRequest::Pending(waiter) => {
            drop(waiter);
            None
        }
        NativeTextRequest::Bypass(_) => None,
    }
}

#[cfg(feature = "scoped-transaction-jit")]
fn bind_requested_transaction(
    service: &NativeCodeService,
    server: &mut dreamvm_code_server::CodeServer,
    bifs: &BifTable,
    callable: &dreamvm_code_server::CallableGenerationLease,
    request: &dreamvm_interp::NativeTransactionEntryRequest,
) -> Option<CodeBindingLease> {
    let source = request.source()?;
    let module = callable.module().module();
    let head = module.function_at_ip(source.offset.index())?;
    if head.entry != source.function.entry {
        return None;
    }
    let head_ip = *module.label_offsets.get(&head.entry)?;
    let product = dreamvm_native_code::NativeExecutionProduct::ScopedTransactionAbi35;
    let bind = |server: &mut dreamvm_code_server::CodeServer| {
        service.bind_callable_product_head(
            server,
            callable,
            Some((head_ip, head.arity)),
            Some(product),
        )
    };
    let binding = match bind(server) {
        Ok(binding) => binding,
        Err(_)
            if matches!(
                request.origin(),
                dreamvm_interp::NativeTransactionEntryOrigin::ScheduledSource
            ) =>
        {
            return None;
        }
        Err(_) => {
            let declaration = service
                .inner
                .plan
                .limits()
                .artifact()
                .prebuild_declaration();
            match service.request_transaction_head(module, head_ip, head.arity, bifs, declaration) {
                NativeTextRequest::Owned => bind(server).ok()?,
                NativeTextRequest::Pending(waiter) => {
                    drop(waiter);
                    return None;
                }
                NativeTextRequest::Bypass(_) => return None,
            }
        }
    };
    if !binding.matches_activation(callable) {
        return None;
    }
    let (plan, costs, _) = binding.transaction_parts()?;
    let target = plan.ordinal(source)?;
    match request.origin() {
        dreamvm_interp::NativeTransactionEntryOrigin::InitialHead { .. } => {
            if target != plan.entry() || plan.source_entry(source) != Some(target) {
                return None;
            }
        }
        dreamvm_interp::NativeTransactionEntryOrigin::CompletedSource
        | dreamvm_interp::NativeTransactionEntryOrigin::ScheduledSource => {
            if plan.source_entry(source) != Some(target) {
                return None;
            }
        }
        dreamvm_interp::NativeTransactionEntryOrigin::Returning { call_ip } => {
            let site = plan
                .execution()
                .instruction(dreamvm_ir::InstructionOffset::new(call_ip))?;
            let call = plan.ordinal(site.source)?;
            let (path, kinds) = costs.return_certificate(call)?;
            if path.endpoints() != (call, target)
                || kinds.get(target as usize).copied().flatten().is_none()
            {
                return None;
            }
        }
    }
    Some(binding)
}

#[cfg(feature = "scoped-transaction-jit")]
fn finish_transaction_invocation(
    result: crate::execution_word_lowering::term_invocation::TransactionInvocationResult,
) -> SelectedNativeOutcome {
    use dreamvm_interp::NativeTransactionOutput as Output;
    use dreamvm_native_code::TransactionOperationResult as Status;
    use dreamvm_sched::SelectedNativeTransactionOutcome as TransactionOutcome;
    #[cfg(test)]
    if result.panic.is_some()
        && matches!(
            &result.output,
            Some(dreamvm_interp::NativeTransactionOutput::Pending(_))
        )
    {
        crate::execution_word_lowering::term_invocation::transaction_observation::record_displaced_pending();
    }
    let displaced = |output| match output {
        Some(Output::Pending(error)) => {
            Some(dreamvm_interp::NativeTermControlResult::Pending(error))
        }
        Some(Output::Finished) | None => None,
    };
    if let Some(payload) = result.panic {
        return SelectedNativeOutcome::Transaction(TransactionOutcome::FrameworkPanic {
            payload,
            displaced: displaced(result.output),
        });
    }
    let outcome = match (result.status, result.output) {
        (status, Some(Output::Finished)) if status == Status::Terminal as u32 => {
            TransactionOutcome::Finished
        }
        (status, Some(Output::Pending(error)))
            if status == Status::Pending as u32 || status == Status::Terminal as u32 =>
        {
            TransactionOutcome::Pending(error)
        }
        (status, None)
            if [
                Status::BeforeSourceDeopt as u32,
                Status::Yield as u32,
                Status::Interrupt as u32,
                Status::Handoff as u32,
                9,
            ]
            .contains(&status) =>
        {
            TransactionOutcome::ContinueBytecode
        }
        (_, output) => TransactionOutcome::FrameworkPanic {
            payload: Box::new("invalid scoped transaction result"),
            displaced: displaced(output),
        },
    };
    SelectedNativeOutcome::Transaction(outcome)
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
        lease: SelectedNativeRunLease<'store>,
        request: NativeLocalCallEntryRequest,
    ) -> SelectedNativeRunResult<'store> {
        assert_ne!(
            request.entry_mode(),
            dreamvm_interp::NativeLocalCallEntryMode::Direct,
            "Direct entry has only its in-slot Dispatcher consumer"
        );
        #[cfg(feature = "scoped-term-control-jit")]
        {
            let mut lease = lease;
            let Some(service) = self.service.upgrade() else {
                return SelectedNativeRunResult::new(
                    lease,
                    SelectedNativeOutcome::ContinueBytecode,
                );
            };
            let binding = lease.with_native_binding(|server, bifs| {
                bind_requested_entry(&service, server, bifs, &request)
            });
            drop(service);
            if let Some(binding) = binding
                && binding
                    .binding
                    .artifact
                    .as_ref()
                    .is_some_and(|artifact| artifact.term_packet().is_some())
            {
                return run_term(lease, Box::new(TermContinuation { request, binding }));
            }
            SelectedNativeRunResult::new(lease, SelectedNativeOutcome::ContinueBytecode)
        }
        #[cfg(not(feature = "scoped-term-control-jit"))]
        {
            let _ = request;
            SelectedNativeRunResult::new(lease, SelectedNativeOutcome::ContinueBytecode)
        }
    }

    #[cfg(feature = "scoped-transaction-jit")]
    fn enter_transaction_in_scope(
        &self,
        mut scope: SelectedNativeRunScope<'_, '_, '_, '_>,
        request: &dreamvm_interp::NativeTransactionEntryRequest,
    ) -> Option<SelectedNativeScopedRunResult> {
        let service = self.service.upgrade()?;
        let binding = scope
            .with_native_transaction_binding(request, |callable, server, bifs| {
                bind_requested_transaction(&service, server, bifs, callable, request)
            })
            .flatten()?;
        #[cfg(test)]
        if crate::execution_word_lowering::term_invocation::transaction_observation::take_entry_refusal() {
            return None;
        }
        let (plan, costs, operations) = binding.transaction_parts()?;
        let ordinal = plan.ordinal(request.source()?)?;
        let certificate = match request.origin() {
            dreamvm_interp::NativeTransactionEntryOrigin::InitialHead { .. }
            | dreamvm_interp::NativeTransactionEntryOrigin::CompletedSource
            | dreamvm_interp::NativeTransactionEntryOrigin::ScheduledSource => None,
            dreamvm_interp::NativeTransactionEntryOrigin::Returning { call_ip } => {
                let source = plan
                    .execution()
                    .instruction(dreamvm_ir::InstructionOffset::new(call_ip))?
                    .source;
                Some(costs.return_certificate(plan.ordinal(source)?)?)
            }
        };
        let entry = binding.binding.artifact.as_ref()?.transaction_entry()?;
        let epoch = scope.observed_code_epoch();
        let result = scope
            .with_native_transaction_entry(
                request,
                plan,
                operations,
                costs.scalar_certificates(),
                certificate.map(|(path, _)| path),
                certificate.map(|(_, kinds)| kinds),
                epoch,
                |lender| {
                    crate::execution_word_lowering::term_invocation::invoke_transaction(
                        entry, plan, lender, ordinal,
                    )
                },
            )
            .ok()?;
        if result.status == 9 && result.output.is_none() && result.panic.is_none() {
            return None;
        }
        #[cfg(test)]
        if matches!(
            request.origin(),
            dreamvm_interp::NativeTransactionEntryOrigin::CompletedSource
        ) && result.status != 9
            && result.status != u32::MAX
        {
            crate::execution_word_lowering::term_invocation::transaction_observation::completed_entry(
                plan.fingerprint(),
                ordinal,
            );
        }
        #[cfg(test)]
        if matches!(
            request.origin(),
            dreamvm_interp::NativeTransactionEntryOrigin::ScheduledSource
        ) && result.status != 9
            && result.status != u32::MAX
        {
            crate::execution_word_lowering::term_invocation::transaction_observation::scheduled_entry(
                plan.fingerprint(), ordinal,
            );
        }
        let outcome = finish_transaction_invocation(result);
        drop(binding);
        Some(SelectedNativeScopedRunResult::new(outcome, None))
    }

    fn enter_in_scope(
        &self,
        mut scope: SelectedNativeRunScope<'_, '_, '_, '_>,
        request: NativeLocalCallEntryRequest,
    ) -> Option<SelectedNativeScopedRunResult> {
        if request.entry_mode() == dreamvm_interp::NativeLocalCallEntryMode::Direct {
            if request.is_return_resume() {
                let continuation = scope.take_returned_caller(&request)?;
                return Some(continuation.resume_in_scope(scope));
            }
            let service = self.service.upgrade()?;
            let binding = scope.with_native_binding(|server, bifs| {
                bind_requested_entry(&service, server, bifs, &request)
            })??;
            drop(service);
            let scratch = Scratch::new(&binding)?;
            let external_calls = binding
                .binding
                .artifact
                .as_ref()
                .and_then(|artifact| artifact.integer_packet())
                .is_some_and(|packet| packet.has_external_calls());
            let external = if external_calls {
                Some(scope.prepare_external_caller(&request).ok()?)
            } else {
                None
            };
            let scalar_calls = prepare_scalar_calls_in_scope(&mut scope, &binding);
            let continuation = Box::new(Continuation {
                service: self.service.clone(),
                request,
                binding,
                #[cfg(test)]
                deep_entered: false,
                scratch: Some(scratch),
                external,
                scalar_calls,
            });
            return Some(continuation.resume_in_scope(scope));
        }
        #[cfg(feature = "scoped-term-control-jit")]
        {
            let mode = request.entry_mode();
            if mode != dreamvm_interp::NativeLocalCallEntryMode::TermControl {
                return None;
            }
            let service = self.service.upgrade()?;
            let binding = scope.with_native_binding(|server, bifs| {
                bind_requested_entry(&service, server, bifs, &request)
            });
            let binding = binding.flatten()?;
            drop(service);
            let term_entry = binding
                .binding
                .artifact
                .as_ref()
                .is_some_and(|artifact| artifact.term_packet().is_some());
            if !term_entry {
                return None;
            }
            Some(Box::new(TermContinuation { request, binding }).resume_in_scope(scope))
        }
        #[cfg(not(feature = "scoped-term-control-jit"))]
        {
            let _ = (scope, request);
            None
        }
    }
}

struct Continuation {
    service: Weak<NativeCodeService>,
    request: NativeLocalCallEntryRequest,
    binding: CodeBindingLease,
    #[cfg(test)]
    deep_entered: bool,
    scratch: Option<Scratch>,
    external: Option<PreparedNativeExternalCaller>,
    scalar_calls: Option<ScalarCalls>,
}

#[cfg(test)]
impl Drop for Continuation {
    fn drop(&mut self) {
        deep_external_observation::record_candidate_retirement(&self.request);
    }
}

// This owner exists only within one resume_in_scope machine loan. It is never
// a continuation field or a process frame until the entered receipt transfers it.
struct PreparedMachineChild {
    site: dreamvm_interp::NativeMachineChildSite,
    continuation: Box<Continuation>,
    receipt: crate::execution_word_lowering::entry_adapter::MachineChildReceipt,
}
impl PreparedMachineChild {
    fn prepare(
        scope: &mut SelectedNativeRunScope<'_, '_, '_, '_>,
        service: &Weak<NativeCodeService>,
        caller: &NativeLocalCallEntryRequest,
        caller_binding: &CodeBindingLease,
        parent_capacity: usize,
    ) -> (
        Option<Self>,
        Option<(dreamvm_ir::RawBeamSha256, usize, u32)>,
    ) {
        if !caller_binding.matches_activation(caller.callable()) {
            return (None, None);
        }
        let Some(packet) = caller_binding
            .binding
            .artifact
            .as_ref()
            .and_then(|artifact| artifact.integer_packet())
        else {
            return (None, None);
        };
        let mut sources = packet
            .sites()
            .iter()
            .filter_map(|site| packet.external_call(site.source()).map(|_| site.source()));
        let Some(source) = sources.next() else {
            return (None, None);
        };
        if sources.next().is_some() {
            return (None, None);
        }
        let Some((request, mut site)) = scope.prepare_native_machine_child(caller, packet, source)
        else {
            return (None, None);
        };
        let Some(owner) = service.upgrade() else {
            return (None, None);
        };
        let mut build_in_flight = false;
        let binding = scope.with_native_binding(|server, bifs| {
            // Readiness alone is not permission: this same original service
            // must still be Open when it issues the exact generation binding.
            if !owner.machine_child_integer_entry_ready(
                request.callable(),
                request.entry_ip(),
                request.arity(),
            ) {
                // Only pure source preparation is submitted. The existing
                // worker retains no callable request or invocation owner, and
                // the caller keeps its ordinary projection or CallOut path.
                let declaration = owner.inner.plan.limits().artifact().prebuild_declaration();
                let pending = owner.request_integer_head_for(
                    request.callable().module().module(),
                    request.entry_ip(),
                    request.arity(),
                    bifs,
                    declaration,
                    IntegerEntryPurpose::MachineChild,
                );
                match &pending {
                    NativeTextRequest::Pending(_) => {
                        build_in_flight = true;
                        drop(pending);
                        return None;
                    }
                    NativeTextRequest::Owned => {
                        drop(pending);
                        if !owner.machine_child_integer_entry_ready(
                            request.callable(),
                            request.entry_ip(),
                            request.arity(),
                        ) {
                            return None;
                        }
                    }
                    NativeTextRequest::Bypass(_) => {
                        drop(pending);
                        return None;
                    }
                }
            }
            owner
                .bind_callable_product_head(
                    server,
                    request.callable(),
                    Some((request.entry_ip(), request.arity())),
                    Some(crate::execution_word_lowering::entry_adapter::INTEGER_EXECUTION_PRODUCT),
                )
                .ok()
        });
        drop(owner);
        let Some(Some(binding)) = binding else {
            let pending_probe = if build_in_flight {
                match request
                    .callable()
                    .module()
                    .module()
                    .metadata
                    .source_identity
                {
                    dreamvm_ir::BeamSourceIdentity::RawBeam(child_source) => {
                        Some((child_source, request.entry_ip(), request.arity()))
                    }
                    _ => None,
                }
            } else {
                None
            };
            return (None, pending_probe);
        };
        if !binding.matches_activation(request.callable()) {
            return (None, None);
        }
        let Some(child_artifact) = binding.binding.artifact.as_ref() else {
            return (None, None);
        };
        let Some(scalar_sites) = child_artifact.scalar_binary_sites() else {
            return (None, None);
        };
        if !scalar_sites.is_empty() {
            #[cfg(test)]
            observation::record_scalar_child_refusal(
                request
                    .callable()
                    .module()
                    .module()
                    .metadata
                    .source_identity,
            );
            return (None, None);
        }
        let Some(child_packet) = child_artifact.integer_packet() else {
            return (None, None);
        };
        if child_packet.has_external_calls() {
            return (None, None);
        }
        let Some(head) = request
            .callable()
            .module()
            .module()
            .function_at_ip(request.entry_ip())
        else {
            return (None, None);
        };
        if head.arity != request.arity()
            || !child_packet
                .execution()
                .iter()
                .any(|member| member.source.entry == head.entry)
        {
            return (None, None);
        }
        let Some(scratch) = Scratch::new(&binding) else {
            return (None, None);
        };
        if scope
            .admit_native_machine_child(&mut site, parent_capacity, scratch.capacity)
            .is_err()
        {
            return (None, None);
        }
        (
            Some(Self {
                site,
                receipt: Default::default(),
                continuation: Box::new(Continuation {
                    service: service.clone(),
                    request,
                    binding,
                    #[cfg(test)]
                    deep_entered: false,
                    scratch: Some(scratch),
                    external: None,
                    scalar_calls: None,
                }),
            }),
            None,
        )
    }

    fn stopped(&self) -> Result<dreamvm_interp::NativeIntegerBankResume, ()> {
        let continuation = &self.continuation;
        let scratch = continuation.scratch.as_ref().ok_or(())?;
        let packet = continuation
            .binding
            .binding
            .artifact
            .as_ref()
            .and_then(|artifact| artifact.integer_packet())
            .ok_or(())?;
        if self.receipt.entered != 1
            || self.receipt.view != Arc::as_ptr(&continuation.binding.binding) as usize
            || !matches!(self.receipt.status, 1..=3)
            || scratch.metadata[1] != self.site.observed_epoch()
        {
            return Err(());
        }
        let reductions = i32::try_from(scratch.metadata[0] as i64).map_err(|_| ())?;
        let parent_count = usize::try_from(scratch.metadata[3]).map_err(|_| ())?;
        if parent_count > scratch.capacity {
            return Err(());
        }
        let site = packet
            .sites()
            .iter()
            .find(|site| site.source().offset.index() as u64 + 1 == scratch.metadata[2])
            .ok_or(())?;
        let (source, frame_words) = (site.source(), site.frame_words());
        Ok(dreamvm_interp::NativeIntegerBankResume {
            source,
            frame_words,
            parent_count,
            reductions,
            observed_epoch: scratch.metadata[1],
        })
    }

    fn freeze_entered(
        &self,
        caller_binding: &CodeBindingLease,
        caller_scratch: &Scratch,
        loan: &mut NativeLocalCallLoan<'_, '_>,
    ) -> Result<(), ()> {
        let stopped = self.stopped()?;
        let caller_packet = caller_binding
            .binding
            .artifact
            .as_ref()
            .and_then(|artifact| artifact.integer_packet())
            .ok_or(())?;
        let child_packet = self
            .continuation
            .binding
            .binding
            .artifact
            .as_ref()
            .and_then(|artifact| artifact.integer_packet())
            .ok_or(())?;
        if caller_scratch.metadata[2] != self.site.source().offset.index() as u64 + 1
            || caller_scratch.metadata[0] != i64::from(stopped.reductions) as u64
            || caller_scratch.metadata[1] != self.site.caller_observed_epoch()
        {
            return Err(());
        }
        let caller_site = caller_packet
            .verify_current_frame(
                self.site.source(),
                INTEGER_RUNNING_X_WORDS,
                INTEGER_CURRENT_Y_WORDS,
            )
            .map_err(|_| ())?;
        let (x, y) = loan
            .with_integer_bank(|bank| {
                let mut x = [NativeIntegerSlot::Nil; INTEGER_RUNNING_X_WORDS];
                let mut y = [NativeIntegerSlot::NonValue; INTEGER_CURRENT_Y_WORDS];
                for (slot, word) in x.iter_mut().zip(bank.x) {
                    *slot = decode(word)?;
                }
                for (slot, word) in y.iter_mut().zip(bank.y) {
                    *slot = decode(word)?;
                }
                Ok::<_, ()>((x, y))
            })
            .map_err(|_| ())??;
        let frame = NativeIntegerFrame {
            x,
            y,
            source: self.site.source(),
            frame_words: caller_site.frame_words(),
            parent_count: usize::try_from(caller_scratch.metadata[3]).map_err(|_| ())?,
            resume: caller_scratch.metadata[2],
            reductions: stopped.reductions,
            observed_epoch: caller_scratch.metadata[1],
        };
        loan.freeze_entered_native_machine_caller(
            &self.site,
            caller_packet,
            frame,
            &self.continuation.request,
            child_packet,
            stopped,
            self.receipt.status as u32,
        )
        .map_err(|_| ())
    }

    fn try_finish_quiet_return<'loan, 'ctx>(
        &mut self,
        caller_binding: &CodeBindingLease,
        caller_scratch: &mut Scratch,
        loan: &mut NativeLocalCallLoan<'loan, 'ctx>,
        quiet_poll: impl FnOnce(&mut NativeLocalCallLoan<'loan, 'ctx>, u64, usize, i32) -> Option<i32>,
    ) -> Option<Result<usize, ()>> {
        if self.receipt.entered != 1 || self.receipt.status != 1 {
            return None;
        }
        let stopped = self.stopped().ok()?;
        if stopped.parent_count != 0 || stopped.reductions > 0 {
            return None;
        }
        if !matches!(
            self.continuation
                .request
                .callable()
                .module()
                .module()
                .instructions
                .get(stopped.source.offset.index()),
            Some(Instruction::Return)
        ) {
            return None;
        }
        let caller_packet = caller_binding
            .binding
            .artifact
            .as_ref()
            .and_then(|artifact| artifact.integer_packet())?;
        let child_packet = self
            .continuation
            .binding
            .binding
            .artifact
            .as_ref()
            .and_then(|artifact| artifact.integer_packet())?;
        if caller_scratch.metadata[2] != self.site.source().offset.index() as u64 + 1
            || caller_scratch.metadata[0] != i64::from(stopped.reductions) as u64
            || caller_scratch.metadata[1] != self.site.caller_observed_epoch()
            || stopped.observed_epoch != self.site.observed_epoch()
        {
            return None;
        }
        let caller_parent_count = usize::try_from(caller_scratch.metadata[3]).ok()?;
        if caller_parent_count > caller_scratch.capacity {
            return None;
        }
        let caller_site = caller_packet
            .verify_current_frame(
                self.site.source(),
                INTEGER_RUNNING_X_WORDS,
                INTEGER_CURRENT_Y_WORDS,
            )
            .ok()?;
        let child_site = child_packet
            .verify_current_frame(
                stopped.source,
                INTEGER_RUNNING_X_WORDS,
                INTEGER_CURRENT_Y_WORDS,
            )
            .ok()?;
        let caller_frame = NativeIntegerFrame {
            x: [NativeIntegerSlot::Nil; INTEGER_RUNNING_X_WORDS],
            y: [NativeIntegerSlot::NonValue; INTEGER_CURRENT_Y_WORDS],
            source: self.site.source(),
            frame_words: caller_site.frame_words(),
            parent_count: caller_parent_count,
            resume: caller_scratch.metadata[2],
            reductions: stopped.reductions,
            observed_epoch: caller_scratch.metadata[1],
        };
        let caller_stack_words = loan
            .private_stack_words_before_instruction(&caller_frame, caller_site)
            .ok()?;
        let child_stack_words = caller_stack_words
            .checked_add(usize::from(stopped.frame_words))?
            .checked_add(usize::from(child_site.frame_open()))?;
        let quiet_allowed = loan
            .with_integer_machine_child_read_scope(&self.site, |_, _, reader| {
                reader.quiet_projected_call_allowed()
            })
            .ok()?;
        if !quiet_allowed
            || self
                .continuation
                .request
                .callable()
                .module()
                .module_epoch()
                .load(std::sync::atomic::Ordering::Acquire)
                != stopped.observed_epoch
        {
            return None;
        }
        let budget = quiet_poll(
            loan,
            caller_scratch.metadata[1],
            child_stack_words,
            stopped.reductions,
        )?;
        if budget <= 0 {
            return Some(Err(()));
        }
        let settled = loan
            .with_integer_machine_child_read_scope(&self.site, |parent_bank, child_bank, _| {
                let result_word = child_bank.x[0];
                decode(result_word)?;
                let nil = execution_word_proof().nil();
                let non_value = execution_word_proof().non_value();
                parent_bank.x[0] = result_word;
                parent_bank.x[1..].fill(nil);
                child_bank.x.fill(nil);
                child_bank.y.fill(non_value);
                for parent in &mut child_bank.parents {
                    parent.y0 = nil;
                    parent.return_coordinate = 0;
                }
                Ok::<_, ()>(())
            })
            .map_err(|_| ())
            .and_then(|inner| inner);
        if settled.is_err() {
            return Some(Err(()));
        }
        let Some(child_scratch) = self.continuation.scratch.as_mut() else {
            return Some(Err(()));
        };
        child_scratch.metadata = [0; 4];
        self.receipt = Default::default();
        caller_scratch.metadata = [
            i64::from(budget) as u64,
            self.site.caller_observed_epoch(),
            self.site.successor().offset.index() as u64 + 1,
            caller_parent_count as u64,
        ];
        Some(Ok(caller_parent_count))
    }
}

// Data projections of current exported arithmetic leaves, never callable owners.
// Epoch checks before each use preserve current-MFA and code/trace invalidation.
struct ScalarCalls {
    epoch: u64,
    calls: Vec<ScalarCall>,
}
struct ScalarCall {
    source: dreamvm_ir::InstructionSource,
    successor: usize,
    operation: ProjectedCallOperation,
    cost: i32,
}
enum ProjectedCallOperation {
    Binary {
        source: dreamvm_ir::InstructionSource,
    },
    Arithmetic {
        op: crate::compiler::InspectionIntegerOpcode,
        a: usize,
        b: usize,
        callee_epoch: std::sync::Arc<std::sync::atomic::AtomicU64>,
        expected_callee_epoch: u64,
    },
    Forward {
        bif: dreamvm_term::BifRef,
    },
    FixedCounter {
        bif: dreamvm_term::BifRef,
        result: dreamvm_term::ExecutionWord,
    },
}
fn scalar_leaf(
    module: &DreamModule,
    entry: usize,
    arity: u32,
    bifs: &BifTable,
) -> Option<(crate::compiler::InspectionIntegerOpcode, usize, usize, i32)> {
    use crate::compiler::InspectionIntegerOpcode as Op;
    let function = module.function_at_ip(entry)?;
    let (_, end) = crate::compiler::function_instruction_range(module, function);
    let mut operation = None;
    let mut cost = 0u32;
    let mut returned = false;
    for instruction in module.instructions.get(entry..end)? {
        cost = cost.checked_add(dreamvm_interp::StandardCost::cost(instruction))?;
        match instruction {
            Instruction::Label { .. } | Instruction::Line { .. } => {}
            Instruction::IsInteger {
                src: dreamvm_ir::Operand::Register(Register::X(index)),
                ..
            } if !returned && u32::from(*index) < arity => {}
            Instruction::GcBif2 {
                bif,
                a: dreamvm_ir::Operand::Register(Register::X(a)),
                b: dreamvm_ir::Operand::Register(Register::X(b)),
                dst: Register::X(0),
                ..
            }
            | Instruction::Bif2 {
                bif,
                a: dreamvm_ir::Operand::Register(Register::X(a)),
                b: dreamvm_ir::Operand::Register(Register::X(b)),
                dst: Register::X(0),
                ..
            } if !returned
                && operation.is_none()
                && u32::from(*a) < arity
                && u32::from(*b) < arity =>
            {
                let op = crate::compiler::inspection_integer_opcode(bifs, *bif)?;
                if !matches!(op, Op::Add | Op::Sub | Op::Mul) {
                    return None;
                }
                operation = Some((op, usize::from(*a), usize::from(*b)));
            }
            Instruction::Return if !returned && operation.is_some() => returned = true,
            _ => return None,
        }
    }
    let (op, a, b) = returned.then_some(operation).flatten()?;
    Some((op, a, b, cost.try_into().ok()?))
}
fn prepare_scalar_calls_in_scope(
    scope: &mut SelectedNativeRunScope<'_, '_, '_, '_>,
    binding: &CodeBindingLease,
) -> Option<ScalarCalls> {
    let caller_epoch = binding
        .binding
        .generation
        .as_ref()?
        .admission
        .as_ref()?
        .module()
        .module_epoch();
    let epoch = caller_epoch.load(std::sync::atomic::Ordering::Acquire);
    let calls =
        scope.with_native_binding(|server, bifs| project_scalar_calls(binding, server, bifs))??;
    (epoch == caller_epoch.load(std::sync::atomic::Ordering::Acquire))
        .then_some(ScalarCalls { epoch, calls })
}
fn project_scalar_calls(
    binding: &CodeBindingLease,
    server: &mut dreamvm_code_server::CodeServer,
    bifs: &BifTable,
) -> Option<Vec<ScalarCall>> {
    let packet = binding.binding.artifact.as_ref()?.integer_packet()?;
    let module = binding
        .binding
        .generation
        .as_ref()?
        .admission
        .as_ref()?
        .module()
        .module();
    let mut calls = Vec::new();
    for site in packet.sites() {
        let ip = site.source().offset.index();
        if matches!(
            module.instructions.get(ip),
            Some(
                Instruction::BsStartMatch3 { .. }
                    | Instruction::BsStartMatch4 { .. }
                    | Instruction::BsMatch { .. }
            )
        ) {
            let successor = ip.checked_add(1)?;
            // The emitter prepares these exact zero-debit reload targets
            // as it already does for an external-call successor. A source
            // marker has no cold exit and therefore no packet.sites row.
            calls.try_reserve(1).ok()?;
            calls.push(ScalarCall {
                source: site.source(),
                successor,
                operation: ProjectedCallOperation::Binary {
                    source: site.source(),
                },
                cost: 0,
            });
            continue;
        }
        let Some(action) = packet.external_call(site.source()) else {
            continue;
        };
        let dreamvm_ir::ControlFlowEdgeKind::CallReturn {
            target: dreamvm_ir::CallTarget::External { target },
        } = &action.kind
        else {
            continue;
        };
        if target.arity == 3
            && let Some(bif) = bifs.lookup(
                target.module.as_str(),
                target.function.as_str(),
                target.arity,
            )
            && bifs.is_selected_counters_add(bif)
        {
            let atom = bifs.selected_nonreplayable_fixed_return_atom(bif)?;
            let index = dreamvm_term::atom_registry::try_intern_atom(&atom).ok()?;
            let result = execution_word_proof().atom(index.index()).ok()?;
            calls.try_reserve(1).ok()?;
            calls.push(ScalarCall {
                source: site.source(),
                successor: action.target?.offset().index(),
                operation: ProjectedCallOperation::FixedCounter { bif, result },
                cost: 0,
            });
            continue;
        }
        if let Some(bif) = bifs.lookup(
            target.module.as_str(),
            target.function.as_str(),
            target.arity,
        ) && bifs.is_selected_argument_forwarding(bif)
        {
            calls.try_reserve(1).ok()?;
            calls.push(ScalarCall {
                source: site.source(),
                successor: action.target?.offset().index(),
                operation: ProjectedCallOperation::Forward { bif },
                cost: 0,
            });
            continue;
        }
        let Some(callee) = server.current_module(&target.module) else {
            continue;
        };
        let expected_callee_epoch = callee
            .module_epoch()
            .load(std::sync::atomic::Ordering::Acquire);
        let module = callee.module();
        let Some(entry) = module.resolve_exported_function(&target.function, target.arity) else {
            continue;
        };
        let Some((op, a, b, cost)) = scalar_leaf(module, entry, target.arity, bifs) else {
            continue;
        };
        calls.try_reserve(1).ok()?;
        calls.push(ScalarCall {
            source: site.source(),
            successor: action.target?.offset().index(),
            operation: ProjectedCallOperation::Arithmetic {
                op,
                a,
                b,
                callee_epoch: std::sync::Arc::clone(callee.module_epoch()),
                expected_callee_epoch,
            },
            cost,
        });
    }
    Some(calls)
}
fn materialize_frozen_integer_bank(
    binding: &CodeBindingLease,
    loan: &mut NativeLocalCallLoan<'_, '_>,
) -> Result<(), ()> {
    let packet = binding
        .binding
        .artifact
        .as_ref()
        .and_then(|artifact| artifact.integer_packet())
        .ok_or(())?;
    let frozen = loan.frozen_integer_bank_resume().ok_or(())?;
    let site = packet
        .verify_current_frame(
            frozen.source,
            INTEGER_RUNNING_X_WORDS,
            INTEGER_CURRENT_Y_WORDS,
        )
        .map_err(|_| ())?;
    let (x, y) = loan
        .with_integer_bank(|bank| {
            let mut x = [NativeIntegerSlot::Nil; INTEGER_RUNNING_X_WORDS];
            for (slot, word) in x.iter_mut().zip(bank.x) {
                *slot = decode(word)?;
            }
            Ok::<_, ()>((x, [decode(bank.y[0])?, decode(bank.y[1])?]))
        })
        .map_err(|_| ())??;
    loan.publish_integer_bank_before_instruction(
        packet,
        NativeIntegerFrame {
            x,
            y,
            frame_words: frozen.frame_words,
            parent_count: frozen.parent_count,
            source: frozen.source,
            resume: frozen.source.offset.index() as u64 + 1,
            reductions: frozen.reductions,
            observed_epoch: frozen.observed_epoch,
        },
        site,
    )
    .map_err(|_| ())
}

impl SelectedNativeContinuation for Continuation {
    fn invocation(&self) -> &NativeLocalCallEntryRequest {
        &self.request
    }
    fn requires_process_term_context(&self) -> bool {
        true
    }
    fn frozen_parent_frames(
        &self,
        process: &dreamvm_interp::ProcessImpl,
        limit: usize,
    ) -> Option<(Vec<String>, usize)> {
        let packet = self.binding.binding.artifact.as_ref()?.integer_packet()?;
        let owner = self.request.callable().module();
        let module = owner.module();
        process
            .with_frozen_native_integer_parents(&self.request, |parents, active| {
                packet
                    .verify_parent_records(
                        parents,
                        u32::try_from(active).ok()?,
                        u32::try_from(parents.len()).ok()?,
                    )
                    .ok()?;
                let mut frames = Vec::new();
                frames.try_reserve_exact(active.min(limit)).ok()?;
                let name = owner
                    .atom(module.name)
                    .map(|atom| atom.atom().as_str())
                    .unwrap_or("<invalid-module-atom>");
                for parent in parents[..active].iter().rev().take(limit) {
                    let ip = usize::try_from(parent.return_coordinate.checked_sub(1)?).ok()?;
                    frames.push(match module.function_at_ip(ip) {
                        Some(shape) => match owner.atom(shape.name) {
                            Some(function) => {
                                format!("{name}:{}/{}", function.atom().as_str(), shape.arity)
                            }
                            None => "<invalid-function-atom>".to_owned(),
                        },
                        None => name.to_owned(),
                    });
                }
                Some((frames, active))
            })
            .flatten()
    }
    fn materialize_retained_for_frame_observer(
        &self,
        process: &mut dreamvm_interp::ProcessImpl,
        heap: &mut dreamvm_gc::ProcessTermScope<'_>,
    ) -> bool {
        let packet = self
            .binding
            .binding
            .artifact
            .as_ref()
            .and_then(|artifact| artifact.integer_packet())
            .expect("integer continuation retains its original packet");
        process.materialize_retained_native_caller(&self.request, packet, heap)
    }
    fn materialize_for_frame_observer(
        &self,
        process: &mut dreamvm_interp::ProcessImpl,
        heap: &mut dreamvm_gc::ProcessTermScope<'_>,
    ) {
        if !process.frozen_native_integer_bank_pending() {
            return;
        }
        process
            .with_native_local_call_entry(&self.request, heap, |mut loan| {
                materialize_frozen_integer_bank(&self.binding, &mut loan)
                    .expect("frozen bank has preadmitted canonical materialization");
            })
            .expect("frozen bank remains bound to the original resident source");
    }
    fn resume_in_scope(
        mut self: Box<Self>,
        mut scope: SelectedNativeRunScope<'_, '_, '_, '_>,
    ) -> SelectedNativeScopedRunResult {
        // Only an actual committed transfer continues this loop. Returns and
        // every candidate refusal end the scope with at most its one retired
        // Box, so no executable owner is overwritten or dropped under a loan.
        loop {
            #[cfg(test)]
            let resumed = std::mem::replace(&mut self.deep_entered, true);
            // Each returned external caller consumed the prior attachment. Admit
            // the next one before reopening the original executable loan.
            let external_calls = self
                .binding
                .binding
                .artifact
                .as_ref()
                .and_then(|artifact| artifact.integer_packet())
                .is_some_and(|packet| packet.has_external_calls());
            if external_calls && self.external.is_none() {
                let Ok(prepared) = scope.prepare_external_caller(&self.request) else {
                    let outcome = if scope.frozen_native_integer_bank_pending() {
                        match scope.with_native_local_call_entry(&self.request, |mut loan, _, _| {
                            materialize_frozen_integer_bank(&self.binding, &mut loan)
                        }) {
                            Ok(Ok(())) => SelectedNativeOutcome::ContinueBytecode,
                            _ => SelectedNativeOutcome::ProtocolFailure { displaced: None },
                        }
                    } else {
                        SelectedNativeOutcome::ContinueBytecode
                    };
                    return SelectedNativeScopedRunResult::new(outcome, Some(self));
                };
                self.external = Some(prepared);
            }
            #[cfg(test)]
            if deep_external_observation::watches(&self.request) {
                deep_external_observation::record(
                    &self.request,
                    resumed,
                    scope
                        .parked_external_caller_count()
                        .expect("original active Task"),
                    scope
                        .parked_external_caller_storage_count()
                        .expect("original parked storage"),
                );
            }
            // A refused loan cannot produce a ready edge. A successful loan
            // publishes its existing pre-loan snapshot for post-loan admission.
            let mut retirement_pending = true;
            let (mut machine_child, mut pending_machine_child) = match self.scratch.as_ref() {
                Some(scratch) => PreparedMachineChild::prepare(
                    &mut scope,
                    &self.service,
                    &self.request,
                    &self.binding,
                    scratch.capacity,
                ),
                None => (None, None),
            };
            let vm_epoch_at_entry = scope.observed_code_epoch();
            let mut result = {
                let Continuation {
                    service,
                    request,
                    binding,
                    scratch,
                    scalar_calls,
                    ..
                } = self.as_mut();
                let Some(scratch) = scratch.as_mut() else {
                    return SelectedNativeScopedRunResult::new(
                        SelectedNativeOutcome::ContinueBytecode,
                        Some(self),
                    );
                };
                scope.with_native_local_call_entry(request, |mut loan, quiet_poll, pending| {
                    retirement_pending = pending;
                    let mut private_resume = false;
                    loop {
                        #[cfg(test)]
                        let was_resumed =
                            private_resume || loan.frozen_integer_bank_resume().is_some();
                        let result = execute(
                            binding,
                            request,
                            scratch,
                            &mut loan,
                            scalar_calls.as_ref(),
                            private_resume,
                            true,
                            machine_child.as_mut(),
                        );
                        if let Some(child) = machine_child.as_mut()
                            && child.receipt.entered != 0
                        {
                            match child.try_finish_quiet_return(
                                binding,
                                scratch,
                                &mut loan,
                                |loan, caller_epoch, words, rem| {
                                    if loan.code_epoch().load(std::sync::atomic::Ordering::Acquire)
                                        != caller_epoch
                                    {
                                        return None;
                                    }
                                    quiet_poll(loan, vm_epoch_at_entry, words, rem)
                                },
                            ) {
                                Some(Ok(_parent_count)) => {
                                    #[cfg(test)]
                                    {
                                        let source_identity = request
                                            .callable()
                                            .module()
                                            .module()
                                            .metadata
                                            .source_identity;
                                        observation::record(source_identity, was_resumed, 1);
                                        observation::record_quiet_refill(
                                            source_identity,
                                            _parent_count,
                                        );
                                    }
                                    private_resume = true;
                                    continue;
                                }
                                Some(Err(())) => break Ok(NativeExit::PrivateInvariant),
                                None => {}
                            }
                            if child.freeze_entered(binding, scratch, &mut loan).is_err() {
                                break Ok(NativeExit::PrivateInvariant);
                            }
                            break Ok(NativeExit::External);
                        }
                        // A real budget yield retains the bank across scheduling.
                        // A later unchanged refusal or early binding decline must
                        // publish that exact frame before ordinary bytecode reads
                        // canonical X/Y and return records. A post-entry protocol
                        // error cannot replay the older frozen receipt.
                        let result = if loan.frozen_integer_bank_resume().is_some() {
                            match &result {
                                Ok(NativeExit::Bytecode | NativeExit::Declined) => {
                                    if materialize_frozen_integer_bank(binding, &mut loan).is_err()
                                    {
                                        Ok(NativeExit::PrivateInvariant)
                                    } else {
                                        result
                                    }
                                }
                                Err(()) => Ok(NativeExit::PrivateInvariant),
                                _ => result,
                            }
                        } else {
                            result
                        };
                        match result {
                            Ok(NativeExit::Quiet(quiet)) => {
                                let upgrade_machine_child = if external_calls
                                    && machine_child.is_none()
                                    && let Some((child_source, child_ip, child_arity)) =
                                        pending_machine_child
                                {
                                    match service.upgrade().and_then(|owner| {
                                        owner.pending_integer_head_settled(
                                            child_source,
                                            child_ip,
                                            child_arity,
                                        )
                                    }) {
                                        Some(true) => true,
                                        Some(false) => {
                                            pending_machine_child = None;
                                            false
                                        }
                                        None => false,
                                    }
                                } else {
                                    false
                                };
                                if upgrade_machine_child {
                                    // Exit the loan once when a newly compiled
                                    // machine-child artifact becomes ready.
                                    break freeze_quiet_frame(binding, &mut loan, quiet)
                                        .map(|_| NativeExit::Quiet(quiet))
                                        .or(Ok(NativeExit::PrivateInvariant));
                                }
                                if let Some(budget) =
                                    (loan.code_epoch().load(std::sync::atomic::Ordering::Acquire)
                                        == quiet.frame.observed_epoch)
                                        .then(|| {
                                            quiet_poll(
                                                &mut loan,
                                                vm_epoch_at_entry,
                                                quiet.stack_words,
                                                quiet.frame.reductions,
                                            )
                                        })
                                        .flatten()
                                {
                                    if budget <= 0 {
                                        break Ok(NativeExit::PrivateInvariant);
                                    }
                                    #[cfg(test)]
                                    observation::record_quiet_refill(
                                        request
                                            .callable()
                                            .module()
                                            .module()
                                            .metadata
                                            .source_identity,
                                        quiet.frame.parent_count,
                                    );
                                    scratch.metadata[0] = i64::from(budget) as u64;
                                    private_resume = true;
                                    continue;
                                }
                                break freeze_quiet_frame(binding, &mut loan, quiet)
                                    .or(Ok(NativeExit::PrivateInvariant));
                            }
                            Ok(NativeExit::QuietProjectedArithmetic(projected)) => {
                                if let Some(budget) =
                                    (loan.code_epoch().load(std::sync::atomic::Ordering::Acquire)
                                        == projected.quiet.frame.observed_epoch)
                                        .then(|| {
                                            quiet_poll(
                                                &mut loan,
                                                vm_epoch_at_entry,
                                                projected.quiet.stack_words,
                                                projected.poll_remaining,
                                            )
                                        })
                                        .flatten()
                                {
                                    if budget <= 0 || budget <= projected.post_refill_debit {
                                        break Ok(NativeExit::PrivateInvariant);
                                    }
                                    if loan
                                        .with_integer_bank_read_scope(|bank, _| {
                                            bank.x[0] = projected.result_word;
                                            bank.x[1..].fill(execution_word_proof().nil());
                                        })
                                        .is_err()
                                    {
                                        break Ok(NativeExit::PrivateInvariant);
                                    }
                                    #[cfg(test)]
                                    observation::record_quiet_refill(
                                        request
                                            .callable()
                                            .module()
                                            .module()
                                            .metadata
                                            .source_identity,
                                        projected.quiet.frame.parent_count,
                                    );
                                    scratch.metadata = [
                                        i64::from(budget - projected.post_refill_debit) as u64,
                                        projected.quiet.frame.observed_epoch,
                                        projected.successor_selector,
                                        projected.quiet.frame.parent_count as u64,
                                    ];
                                    private_resume = true;
                                    continue;
                                }
                                break finish_external_before_instruction_in_binding(
                                    binding,
                                    request,
                                    &mut loan,
                                    projected.quiet.frame,
                                    projected.quiet.site_index,
                                    scratch.capacity,
                                )
                                .or(Ok(NativeExit::PrivateInvariant));
                            }
                            Ok(NativeExit::PrivateDeopt(quiet)) => {
                                break publish_quiet_frame(binding, &mut loan, quiet)
                                    .or(Ok(NativeExit::PrivateInvariant));
                            }
                            Ok(NativeExit::Declined) | Err(()) if private_resume => {
                                break Ok(NativeExit::PrivateInvariant);
                            }
                            result => break result,
                        }
                    }
                })
            };
            if machine_child
                .as_ref()
                .is_some_and(|child| child.receipt.entered != 0)
            {
                let child = machine_child.take().expect("entered child owner");
                let stopped = child.stopped();
                #[cfg(test)]
                let observed_stop = stopped.as_ref().ok().map(|stopped| stopped.source);
                let status = child.receipt.status as u32;
                let PreparedMachineChild {
                    site, continuation, ..
                } = child;
                let packet = continuation
                    .binding
                    .binding
                    .artifact
                    .as_ref()
                    .and_then(|artifact| artifact.integer_packet());
                let committed = matches!(&result, Ok(Ok(NativeExit::External)))
                    && match (stopped, packet) {
                        (Ok(stopped), Some(packet)) => scope
                            .commit_entered_native_machine_child(
                                &self.request,
                                &continuation.request,
                                site,
                                packet,
                                stopped,
                                status,
                            )
                            .is_ok(),
                        _ => false,
                    };
                if !committed {
                    // The original spare still owns this control's retirement
                    // token. Terminal process cleanup marks it for the normal
                    // post-lease Task drain; do not drop the caller here.
                    let prepared = self
                        .external
                        .take()
                        .expect("preadmitted incident caller seat");
                    scope.park_ready_native_caller(prepared.park(self));
                    return SelectedNativeScopedRunResult::new(
                        SelectedNativeOutcome::FrameworkPanic {
                            payload: Box::new("entered native child publication is invalid"),
                            displaced: None,
                        },
                        Some(continuation),
                    );
                }
                #[cfg(test)]
                if let Some(source) = observed_stop {
                    observation::record_entered_child_stop(status, source);
                }
                let prepared = self
                    .external
                    .take()
                    .expect("preadmitted entered caller attachment");
                scope.park_ready_native_caller(prepared.park(self));
                self = continuation;
                continue;
            }
            // No unused exact child callable survives a Dispatcher operation,
            // quiet refill or the scope's original retirement boundary.
            drop(machine_child.take());
            if let Ok(Ok(NativeExit::Quiet(quiet))) = &result {
                let refill =
                    scope.with_native_local_call_entry(&self.request, |mut loan, poll, _| {
                        if loan.code_epoch().load(std::sync::atomic::Ordering::Acquire)
                            != quiet.frame.observed_epoch
                        {
                            return None;
                        }
                        poll(
                            &mut loan,
                            vm_epoch_at_entry,
                            quiet.stack_words,
                            quiet.frame.reductions,
                        )
                    });
                match refill {
                    Ok(Some(budget)) if budget > 0 => {
                        #[cfg(test)]
                        observation::record_quiet_refill(
                            self.request
                                .callable()
                                .module()
                                .module()
                                .metadata
                                .source_identity,
                            quiet.frame.parent_count,
                        );
                        // The same scope and RunLease remain active. Reopening
                        // only the original bank loan requalifies parents; no
                        // parent becomes an interpreter ReturnFrame here.
                        continue;
                    }
                    Ok(None) => result = Ok(Ok(NativeExit::Yield)),
                    _ => result = Ok(Ok(NativeExit::PrivateInvariant)),
                }
            }
            let frozen_loan_refusal = result.is_err() && scope.frozen_native_integer_bank_pending();
            #[cfg(test)]
            if matches!(&result, Ok(Ok(_))) {
                observation::record_scoped_entry(
                    self.request
                        .callable()
                        .module()
                        .module()
                        .metadata
                        .source_identity,
                );
            }
            if matches!(&result, Ok(Ok(NativeExit::External)))
                && self.external.is_some()
                && let Some((request, mut permit)) =
                    scope.prepare_ready_native_external_call(&self.request, retirement_pending)
                && let Some(service) = self.service.upgrade()
            {
                let binding = scope.with_native_binding(|server, _| {
                        service.bind_callable_product_head(server, request.callable(),
                            Some((request.entry_ip(), request.arity())),
                            Some(crate::execution_word_lowering::entry_adapter::INTEGER_EXECUTION_PRODUCT))
                            .ok()
                    }).flatten();
                drop(service);
                if let Some(binding) = binding {
                    // This real candidate is prepared before the original
                    // call effect. If anything later refuses, its Box owns
                    // the sole post-lease retirement seat and we stop.
                    let scratch = Scratch::new(&binding);
                    let mut candidate = Box::new(Continuation {
                        service: self.service.clone(),
                        request,
                        binding,
                        #[cfg(test)]
                        deep_entered: false,
                        scratch,
                        external: None,
                        scalar_calls: None,
                    });
                    let prepared = candidate.scratch.as_ref().and_then(|scratch| {
                        let packet = candidate
                            .binding
                            .binding
                            .artifact
                            .as_ref()?
                            .integer_packet()?;
                        scope
                            .admit_ready_native_external_call(
                                &mut permit,
                                scratch.capacity,
                                packet.has_external_calls(),
                            )
                            .ok()
                    });
                    if let Some(external) = prepared {
                        candidate.external = external;
                        candidate.scalar_calls =
                            prepare_scalar_calls_in_scope(&mut scope, &candidate.binding);
                        #[cfg(test)]
                        if deep_external_observation::record_ready_candidate(
                            &self.request,
                            &candidate.request,
                        ) {
                            scope.test_advance_native_code_epoch();
                            candidate
                                .request
                                .callable()
                                .module()
                                .module_epoch()
                                .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
                        }
                        if scope.commit_ready_native_external_call(
                            &self.request,
                            &candidate.request,
                            permit,
                        ) {
                            #[cfg(test)]
                            deep_external_observation::record_ready_transfer(&self.request);
                            let prepared = self.external.take().expect("ready caller attachment");
                            scope.park_ready_native_caller(prepared.park(self));
                            // No retirement seat is occupied on this sole
                            // continuation edge. Reopen a fresh loan only
                            // after the old machine loan has ended.
                            self = candidate;
                            continue;
                        }
                    }
                    #[cfg(test)]
                    deep_external_observation::record_ready_refusal(
                        &self.request,
                        &candidate.request,
                    );
                    let outcome = finish_invocation(self, result);
                    return SelectedNativeScopedRunResult::new(outcome, Some(candidate));
                }
            }
            return if matches!(&result, Ok(Ok(NativeExit::Yield | NativeExit::External))) {
                SelectedNativeScopedRunResult::new(finish_invocation(self, result), None)
            } else {
                let outcome = match result {
                    Err(_) if frozen_loan_refusal => SelectedNativeOutcome::FrameworkPanic {
                        payload: Box::new("frozen native frame refused its original entry loan"),
                        displaced: None,
                    },
                    Ok(Ok(NativeExit::PrivateInvariant | NativeExit::PrivateDeopt(_))) => {
                        SelectedNativeOutcome::FrameworkPanic {
                            payload: Box::new("private native frame could not be published"),
                            displaced: None,
                        }
                    }
                    Ok(Err(())) => SelectedNativeOutcome::ProtocolFailure { displaced: None },
                    Ok(Ok(NativeExit::CallbackProtocol)) => {
                        SelectedNativeOutcome::ProtocolFailure { displaced: None }
                    }
                    Ok(Ok(NativeExit::CallbackPanic(payload))) => {
                        SelectedNativeOutcome::FrameworkPanic {
                            payload,
                            displaced: None,
                        }
                    }
                    _ => SelectedNativeOutcome::ContinueBytecode,
                };
                SelectedNativeScopedRunResult::new(outcome, Some(self))
            };
        }
    }
    fn resume<'store>(
        self: Box<Self>,
        _lease: SelectedNativeRunLease<'store>,
    ) -> SelectedNativeRunResult<'store> {
        panic!("Direct continuation resumes only in its Dispatcher slot")
    }
}
fn finish_invocation(
    mut continuation: Box<Continuation>,
    result: Result<Result<NativeExit, ()>, dreamvm_sched::SelectedNativeLoanRefusal>,
) -> SelectedNativeOutcome {
    match result {
        Ok(Ok(NativeExit::Yield)) => SelectedNativeOutcome::Yield(continuation),
        Ok(Ok(NativeExit::External)) => {
            // Canonical stacks own every value. Scratch contains scalar slots
            // and return coordinates only; reentry reloads every active word.
            let prepared = continuation
                .external
                .take()
                .expect("preadmitted external control");
            SelectedNativeOutcome::ParkExternal(prepared.park(continuation))
        }
        Ok(Ok(NativeExit::Bytecode | NativeExit::Declined)) | Err(_) => {
            SelectedNativeOutcome::ContinueBytecode
        }
        Ok(Ok(
            NativeExit::Quiet(_)
            | NativeExit::QuietProjectedArithmetic(_)
            | NativeExit::PrivateDeopt(_)
            | NativeExit::PrivateInvariant,
        )) => {
            unreachable!("private quiet frames never leave the scoped dispatcher")
        }
        Ok(Err(())) => SelectedNativeOutcome::ProtocolFailure { displaced: None },
        Ok(Ok(NativeExit::CallbackProtocol)) => {
            SelectedNativeOutcome::ProtocolFailure { displaced: None }
        }
        Ok(Ok(NativeExit::CallbackPanic(payload))) => SelectedNativeOutcome::FrameworkPanic {
            payload,
            displaced: None,
        },
    }
}

struct Scratch {
    capacity: usize,
    metadata: [u64; 4],
}
impl Scratch {
    fn new(binding: &CodeBindingLease) -> Option<Self> {
        let packet = binding.binding.artifact.as_ref()?.integer_packet()?;
        // This initial admission is a bounded capacity, not a claimed peak or
        // a semantic recursion limit. A full bank deopts before its next push.
        // The sealed directory covers every emitted non-tail local push.
        // External caller attachments do not add rows to this activation.
        let capacity = if packet.parent_directory().is_empty() {
            0
        } else {
            usize::try_from(packet.maximum_parent_records())
                .ok()?
                .min(256)
        };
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
        Some(Self {
            capacity,
            metadata: [0; 4],
        })
    }
}
fn encode(slot: NativeIntegerSlot) -> Result<ExecutionWord, ()> {
    let proof = execution_word_proof();
    let word = match slot {
        NativeIntegerSlot::Small(value) => proof.small(value).map_err(|_| ())?,
        NativeIntegerSlot::Resident(word) => word,
        NativeIntegerSlot::Nil => proof.nil(),
        NativeIntegerSlot::NonValue => proof.non_value(),
    };
    Ok(word)
}
fn decode(word: ExecutionWord) -> Result<NativeIntegerSlot, ()> {
    match execution_word_proof().classify(word).map_err(|_| ())? {
        DecodedExecutionWord::Small(value) => Ok(NativeIntegerSlot::Small(value)),
        DecodedExecutionWord::Nil => Ok(NativeIntegerSlot::Nil),
        DecodedExecutionWord::NonValue => Ok(NativeIntegerSlot::NonValue),
        DecodedExecutionWord::EmptyTuple
        | DecodedExecutionWord::Atom(_)
        | DecodedExecutionWord::LocalPid { .. }
        | DecodedExecutionWord::Direct(_)
        | DecodedExecutionWord::External(_) => Ok(NativeIntegerSlot::Resident(word)),
    }
}
enum NativeExit {
    Bytecode,
    Declined,
    Yield,
    External,
    Quiet(QuietIntegerFrame),
    QuietProjectedArithmetic(QuietProjectedArithmetic),
    PrivateDeopt(QuietIntegerFrame),
    PrivateInvariant,
    CallbackProtocol,
    CallbackPanic(Box<dyn std::any::Any + Send>),
}

#[derive(Clone, Copy)]
struct QuietProjectedArithmetic {
    quiet: QuietIntegerFrame,
    poll_remaining: i32,
    post_refill_debit: i32,
    result_word: ExecutionWord,
    successor_selector: u64,
}

fn settle_scalar_binary_incident(
    incident: Option<crate::execution_word_lowering::scalar_binary_adapter::ScalarBinaryIncident>,
) -> NativeExit {
    use crate::execution_word_lowering::scalar_binary_adapter::ScalarBinaryIncident;
    match incident {
        Some(ScalarBinaryIncident::Protocol) => NativeExit::CallbackProtocol,
        Some(ScalarBinaryIncident::Panic(payload)) => NativeExit::CallbackPanic(payload),
        None => NativeExit::PrivateInvariant,
    }
}

#[cfg(test)]
mod scalar_binary_incident_tests {
    use super::*;
    use crate::execution_word_lowering::scalar_binary_adapter::ScalarBinaryIncident;

    #[test]
    fn protocol_panic_and_missing_reason_stay_distinct() {
        assert!(matches!(
            settle_scalar_binary_incident(Some(ScalarBinaryIncident::Protocol)),
            NativeExit::CallbackProtocol
        ));
        let result =
            settle_scalar_binary_incident(Some(ScalarBinaryIncident::Panic(Box::new(23_u32))));
        let NativeExit::CallbackPanic(payload) = result else {
            panic!("panic incident lost");
        };
        assert_eq!(payload.downcast_ref::<u32>(), Some(&23));
        assert!(matches!(
            settle_scalar_binary_incident(None),
            NativeExit::PrivateInvariant
        ));
    }
}

#[derive(Clone, Copy)]
struct QuietIntegerFrame {
    frame: NativeIntegerFrame,
    site_index: usize,
    stack_words: usize,
}

fn publish_quiet_frame(
    binding: &CodeBindingLease,
    loan: &mut NativeLocalCallLoan<'_, '_>,
    quiet: QuietIntegerFrame,
) -> Result<NativeExit, ()> {
    let packet = binding
        .binding
        .artifact
        .as_ref()
        .and_then(|artifact| artifact.integer_packet())
        .ok_or(())?;
    let site = packet.sites().get(quiet.site_index).ok_or(())?;
    loan.publish_integer_bank_before_instruction(packet, quiet.frame, site)
        .map_err(|_| ())?;
    Ok(NativeExit::Yield)
}

fn freeze_quiet_frame(
    binding: &CodeBindingLease,
    loan: &mut NativeLocalCallLoan<'_, '_>,
    quiet: QuietIntegerFrame,
) -> Result<NativeExit, ()> {
    let packet = binding
        .binding
        .artifact
        .as_ref()
        .and_then(|artifact| artifact.integer_packet())
        .ok_or(())?;
    let site = packet.sites().get(quiet.site_index).ok_or(())?;
    loan.freeze_integer_bank_before_instruction(packet, quiet.frame, site)
        .map_err(|_| ())?;
    Ok(NativeExit::Yield)
}

#[cfg_attr(not(test), allow(unused_variables))]
fn finish_external_before_instruction_in_binding(
    binding: &CodeBindingLease,
    request: &NativeLocalCallEntryRequest,
    loan: &mut NativeLocalCallLoan<'_, '_>,
    frame: NativeIntegerFrame,
    site_index: usize,
    capacity: usize,
) -> Result<NativeExit, ()> {
    let packet = binding
        .binding
        .artifact
        .as_ref()
        .and_then(|artifact| artifact.integer_packet())
        .ok_or(())?;
    #[cfg(test)]
    let module = request.callable().module().module();
    let site = packet.sites().get(site_index).ok_or(())?;
    if let Some(action) = packet.external_call(site.source())
        && loan
            .retain_integer_external_caller(packet, frame, site, action)
            .map_err(|_| ())?
    {
        #[cfg(test)]
        if deep_external_observation::record_retention(request, frame.parent_count) {
            let (banks, parents, _, _) = loan.test_retained_native_integer_banks();
            deep_external_observation::record_epoch_census(banks, parents);
            loan.code_epoch()
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
        return Ok(NativeExit::External);
    }
    #[cfg(test)]
    if frame.parent_count == capacity
        && matches!(
            module.instructions.get(site.source().offset.index()),
            Some(Instruction::Call { .. })
        )
    {
        deep_external_observation::record_parent_capacity_refusal(request);
    }
    #[cfg(test)]
    if packet.external_call(site.source()).is_some() {
        deep_external_observation::record_external_publication(request, frame.parent_count);
    }
    loan.publish_integer_bank_before_instruction(packet, frame, site)
        .map_err(|_| ())?;
    if let Some(action) = packet.external_call(site.source()) {
        #[cfg(test)]
        observation::record_forward_fallback(
            module.metadata.source_identity,
            site.source().offset.index(),
        );
        loan.park_external_caller(action).map_err(|_| ())?;
        return Ok(NativeExit::External);
    }
    Ok(NativeExit::Bytecode)
}

#[allow(
    clippy::too_many_arguments,
    reason = "keep the exact binding, request and bank loan explicit beside entry policy and child custody"
)]
fn execute(
    binding: &CodeBindingLease,
    request: &NativeLocalCallEntryRequest,
    scratch: &mut Scratch,
    loan: &mut NativeLocalCallLoan<'_, '_>,
    scalar_calls: Option<&ScalarCalls>,
    private_resume: bool,
    quiet_enabled: bool,
    machine_child: Option<&mut PreparedMachineChild>,
) -> Result<NativeExit, ()> {
    if !binding.matches_activation(loan.callable()) {
        return Ok(NativeExit::Declined);
    }
    let artifact = binding.binding.artifact.as_ref().ok_or(())?;
    let packet = artifact.integer_packet().ok_or(())?;
    let module = request.callable().module().module();
    let Some(head) = module.function_at_ip(request.entry_ip()) else {
        return Ok(NativeExit::Declined);
    };
    if head.arity != request.arity()
        || module.label_offsets.get(&head.entry) != Some(&request.entry_ip())
    {
        return Ok(NativeExit::Declined);
    }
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
        return Ok(NativeExit::Declined);
    };
    let capacity = scratch.capacity;
    #[cfg(test)]
    observation::record_opaque_alias(
        module.metadata.source_identity,
        loan.test_native_integer_child_alias(),
    );
    #[cfg(test)]
    observation::record_opaque_return(loan.test_native_integer_return_alias());
    let (entry_reductions, observed_epoch, resume, parent_count) = if private_resume {
        let reductions = i32::try_from(scratch.metadata[0] as i64).map_err(|_| ())?;
        let parent_count = usize::try_from(scratch.metadata[3]).map_err(|_| ())?;
        if scratch.metadata[2] == 0 || parent_count > capacity {
            return Err(());
        }
        (
            reductions,
            scratch.metadata[1],
            scratch.metadata[2],
            parent_count,
        )
    } else {
        let initial = if let Some(frozen) = loan.frozen_integer_bank_resume() {
            if frozen.parent_count > capacity {
                return Err(());
            }
            NativeIntegerFrame {
                x: [NativeIntegerSlot::Nil; INTEGER_RUNNING_X_WORDS],
                y: [NativeIntegerSlot::NonValue; INTEGER_CURRENT_Y_WORDS],
                frame_words: frozen.frame_words,
                parent_count: frozen.parent_count,
                source: frozen.source,
                resume: frozen.source.offset.index() as u64 + 1,
                reductions: frozen.reductions,
                observed_epoch: frozen.observed_epoch,
            }
        } else {
            match loan.initialize_integer_bank(packet, capacity) {
                Ok(frame) => {
                    #[cfg(test)]
                    deep_external_observation::record_parent_recollection(
                        request,
                        frame.parent_count,
                    );
                    frame
                }
                Err(_) => return Ok(NativeExit::Declined),
            }
        };
        if initial.resume == 0
            && (initial.source.offset.index() != request.entry_ip()
                || initial.source.function.entry != head.entry)
        {
            return Ok(NativeExit::Declined);
        }
        if initial.resume != 0 {
            let site = packet
                .verify_current_frame(
                    initial.source,
                    INTEGER_RUNNING_X_WORDS,
                    INTEGER_CURRENT_Y_WORDS,
                )
                .map_err(|_| ())?;
            if initial.resume != initial.source.offset.index() as u64 + 1
                || initial.frame_words != site.frame_words()
            {
                return Err(());
            }
        }
        scratch.metadata = [
            i64::from(initial.reductions) as u64,
            initial.observed_epoch,
            initial.resume,
            initial.parent_count as u64,
        ];
        (
            initial.reductions,
            initial.observed_epoch,
            initial.resume,
            initial.parent_count,
        )
    };
    let (machine_site, mut machine_run) = match machine_child {
        Some(child) => (
            Some(&child.site),
            Some((&mut child.continuation, &mut child.receipt)),
        ),
        None => (None, None),
    };
    let mut run_bank =
        |bank: &mut dreamvm_interp::NativeIntegerBank,
         reader: dreamvm_interp::NativeLocalCallReader<'_, '_, '_>,
         _child_bank: Option<&mut dreamvm_interp::NativeIntegerBank>| {
            let bank = &mut **bank;
            let active = u32::try_from(parent_count).map_err(|_| ())?;
            let capacity = u32::try_from(capacity).map_err(|_| ())?;
            if active > capacity || bank.parents.len() != capacity as usize {
                return Err(());
            }
            if !private_resume {
                packet
                    .verify_parent_records(&bank.parents, active, capacity)
                    .map_err(|_| ())?;
            }
            // A private resume follows a verified machine exit and a successful
            // quiet budget refill under this same loan, packet and binding.
            // The refill changes accounting only; no parent coordinate changes.
            // First entry and every physical resume still verify the full bank.
            let mut child_configuration = match (machine_run.as_mut(), _child_bank, machine_site) {
                (Some((child, receipt)), Some(bank), Some(site)) => {
                    let bank = &mut **bank;
                    let Continuation {
                        request,
                        binding,
                        scratch,
                        ..
                    } = child.as_mut();
                    let scratch = scratch.as_mut().ok_or(())?;
                    let module = request.callable().module().module();
                    let head = module.function_at_ip(request.entry_ip()).ok_or(())?;
                    let identity = dreamvm_native_code::NativeFunctionIdentity::new(
                        head.entry.0,
                        dreamvm_native_code::NativeFunctionRole::ExecutionWordIntegerBody,
                    );
                    let body = binding
                        .binding
                        .artifact
                        .as_ref()
                        .and_then(|artifact| artifact.text.as_ref())
                        .and_then(|text| text.integer_body(identity))
                        .ok_or(())?;
                    let callee_epoch = request.callable().module().module_epoch().as_ref();
                    let callee_observed = site.observed_epoch();
                    scratch.metadata = [0, callee_observed, 0, 0];
                    let inputs = IntegerEntryInputs::new(
                        callee_epoch,
                        &mut bank.x,
                        &mut bank.y,
                        &mut bank.parents,
                        &mut scratch.metadata,
                        0,
                        callee_observed,
                        0,
                        0,
                        None,
                    )
                    .ok_or(())?;
                    Some((
                        body,
                        Arc::as_ptr(&binding.binding) as usize,
                        &mut **receipt,
                        inputs,
                        callee_epoch,
                    ))
                }
                (None, None, None) => None,
                _ => return Err(()),
            };
            let (child_body, child_view, child_receipt, mut child_inputs, callee_interrupt) =
                match child_configuration.take() {
                    Some((body, view, receipt, inputs, callee_interrupt)) => (
                        Some(body),
                        view,
                        Some(receipt),
                        Some(inputs),
                        Some(callee_interrupt),
                    ),
                    None => (None, 0, None, None, None),
                };
            let mut child_contexts = match child_inputs.as_mut() {
                Some(inputs) => {
                    if !inputs.refresh() || !inputs.private_body_geometry() {
                        return Err(());
                    }
                    Some(inputs.child_contexts())
                }
                None => None,
            };
            let target = match (
                machine_site,
                child_body,
                child_contexts.as_ref(),
                callee_interrupt,
            ) {
                (Some(site), Some(body), Some((code, _)), Some(callee_interrupt)) => Some(
                    crate::execution_word_lowering::entry_adapter::MachineChildTarget::new(
                        body,
                        code,
                        child_view,
                        site.caller_observed_epoch(),
                        site.observed_epoch(),
                        callee_interrupt,
                        site.source().offset.index() as u64 + 1,
                        site.successor().offset.index() as u64 + 1,
                        site.debit(),
                    )
                    .ok_or(())?,
                ),
                (None, None, None, None) => None,
                _ => return Err(()),
            };
            let mut child_receipt = child_receipt;
            let mut helper_scratch = [execution_word_proof().nil(); INTEGER_RUNNING_X_WORDS];
            let mut helper_invocation = if !artifact.scalar_binary_sites().ok_or(())?.is_empty() {
                Some(crate::execution_word_lowering::scalar_binary_adapter::ScalarBinaryInvocation::new(
                    binding, &reader, observed_epoch,
                ).ok_or(())?)
            } else {
                None
            };
            let helper_target = helper_invocation.as_mut().map(|invocation| {
                crate::execution_word_lowering::scalar_binary_adapter::ScalarBinaryHelperTarget::new(
                    invocation, &mut helper_scratch,
                )
            });
            let mut forwarding_target = None;
            let mut inputs = IntegerEntryInputs::new(
                reader.code_epoch(),
                &mut bank.x,
                &mut bank.y,
                &mut bank.parents,
                &mut scratch.metadata,
                entry_reductions,
                observed_epoch,
                resume,
                parent_count,
                forwarding_target.as_ref(),
            )
            .ok_or(())?;
            if let Some(helper) = helper_target.as_ref() {
                inputs = inputs.with_scalar_binary_target(helper.abi());
            }
            if target.is_some() && !inputs.private_body_geometry() {
                return Err(());
            }
            let entry_receipt = child_receipt.as_deref_mut();
            if let (Some(target), Some((_, frame)), Some(receipt)) =
                (target.as_ref(), child_contexts.as_mut(), entry_receipt)
            {
                inputs = inputs.with_machine_child(target, frame, receipt);
            }
            let mut quiet_projected: Option<(i32, i32, ExecutionWord, u64)>;
            let result = loop {
                quiet_projected = None;
                let (original_x, original_y, original_metadata) = {
                    let (x, y, _, metadata) = inputs.banks_mut();
                    (*x, *y, *metadata)
                };
                let status = {
                    if !inputs.refresh() {
                        return Err(());
                    }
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
                if let Some(receipt) = inputs.machine_child_receipt()
                    && receipt.entered != 0
                {
                    if receipt.entered != 1
                        || receipt.status != u64::from(status)
                        || !matches!(status, 1..=4)
                    {
                        return Err(());
                    }
                    break Ok((status, original_x, original_y, original_metadata));
                }
                #[cfg(test)]
                observation::record(
                    module.metadata.source_identity,
                    original_metadata[2] != 0,
                    status,
                );
                #[cfg(test)]
                deep_external_observation::record_parent_bank(request, capacity as usize);
                let (x, _, parents, metadata) = inputs.banks_mut();
                let reductions = i32::try_from(metadata[0] as i64).map_err(|_| ())?;
                if reductions > entry_reductions || metadata[1] != observed_epoch {
                    return Err(());
                }
                let active = u32::try_from(metadata[3]).map_err(|_| ())?;
                packet
                    .verify_parent_records(parents, active, capacity)
                    .map_err(|_| ())?;
                let source_selector = metadata[2];
                #[cfg(test)]
                if status == 3
                    && artifact.scalar_binary_sites().is_some_and(|sites| {
                        sites
                            .iter()
                            .any(|site| site.source().offset.index() as u64 + 1 == source_selector)
                    })
                {
                    observation::record_scalar_host_exit(module.metadata.source_identity);
                }
                if status == 3
                    && let Some(calls) = scalar_calls
                    && calls.epoch == observed_epoch
                    && reader
                        .code_epoch()
                        .load(std::sync::atomic::Ordering::Acquire)
                        == calls.epoch
                    && let Some(call) = calls
                        .calls
                        .iter()
                        .find(|call| call.source.offset.index() as u64 + 1 == source_selector)
                {
                    if let ProjectedCallOperation::Binary { source } = &call.operation {
                        let mut bank = [NativeIntegerSlot::Nil; INTEGER_RUNNING_X_WORDS];
                        for (slot, word) in bank.iter_mut().zip(*x) {
                            *slot = decode(word)?;
                        }
                        if let Some(step) = reader
                            .try_binary_operation(*source, &bank)
                            .map_err(|_| ())?
                        {
                            for (register, word) in step.writes.into_iter().take(step.write_count) {
                                let Register::X(index) = register else {
                                    return Err(());
                                };
                                x[usize::from(index)] = word;
                            }
                            metadata[2] = step.successor as u64 + 1;
                            continue;
                        }
                    }
                    let entry_cost = match call.operation {
                        ProjectedCallOperation::Binary { .. } => 0,
                        _ => reader
                            .external_call_entry_cost_for_owner(call.source)
                            .map_err(|_| ())?,
                    };
                    let body_budget = reductions.checked_sub(entry_cost).unwrap_or(i32::MIN);
                    let mut forwarding_binding = None;
                    let result = match &call.operation {
                        ProjectedCallOperation::Arithmetic {
                            op,
                            a,
                            b,
                            callee_epoch,
                            expected_callee_epoch,
                        } if callee_epoch.load(std::sync::atomic::Ordering::Acquire)
                            == *expected_callee_epoch =>
                        {
                            let projected_word = if let (
                                NativeIntegerSlot::Small(lhs),
                                NativeIntegerSlot::Small(rhs),
                            ) = (decode(x[*a])?, decode(x[*b])?)
                            {
                                use crate::compiler::InspectionIntegerOpcode as Op;
                                let value = match op {
                                    Op::Add => lhs.checked_add(rhs),
                                    Op::Sub => lhs.checked_sub(rhs),
                                    Op::Mul => lhs.checked_mul(rhs),
                                    _ => None,
                                };
                                value
                                    .filter(|value| {
                                        (dreamvm_term::fixnum::FIXNUM_MIN
                                            ..=dreamvm_term::fixnum::FIXNUM_MAX)
                                            .contains(value)
                                    })
                                    .and_then(|value| encode(NativeIntegerSlot::Small(value)).ok())
                            } else {
                                None
                            };
                            if let Some(word) = projected_word {
                                if body_budget > call.cost {
                                    Some((Ok(word), call.cost.saturating_add(entry_cost)))
                                } else if quiet_enabled
                                    && reductions > 0
                                    && (0..=16).contains(&call.cost)
                                    && reader.quiet_projected_call_allowed()
                                {
                                    let (poll_remaining, post_refill_debit) = if body_budget <= 0 {
                                        (body_budget, call.cost)
                                    } else {
                                        (body_budget - call.cost, 0)
                                    };
                                    quiet_projected = Some((
                                        poll_remaining,
                                        post_refill_debit,
                                        word,
                                        call.successor as u64 + 1,
                                    ));
                                    None
                                } else {
                                    None
                                }
                            } else {
                                None
                            }
                        }
                        ProjectedCallOperation::Forward { bif }
                            if reader.argument_forwarding_observers_current() =>
                        {
                            let projection = reader
                                .probe_argument_forwarding(*bif, [decode(x[0])?, decode(x[1])?])
                                .map_err(|_| ())?;
                            projection.and_then(|projection| {
                                let body_debit = i32::try_from(projection.body_debit()).ok()?;
                                #[cfg(test)]
                                observation::record_forward_budget(
                                    module.metadata.source_identity,
                                    call.source.offset.index(),
                                    body_budget,
                                    body_debit,
                                );
                                if body_budget <= body_debit
                                    || !reader.argument_forwarding_observers_current()
                                {
                                    return None;
                                }
                                if projection.has_constant_cost() {
                                    forwarding_binding =
                                        Some(reader.qualify_argument_forwarding_binding(
                                            call.source,
                                            call.successor,
                                            projection,
                                            entry_cost,
                                            observed_epoch,
                                        )?);
                                }
                                Some((
                                    Ok(x[projection.ordinal()]),
                                    body_debit.saturating_add(entry_cost),
                                ))
                            })
                        }
                        ProjectedCallOperation::Forward { .. } => None,
                        ProjectedCallOperation::FixedCounter { bif, result } => reader
                            .try_fixed_counter_add_words(
                                *bif,
                                [x[0], x[1], x[2]],
                                *result,
                                body_budget,
                            )
                            .map_err(|_| ())?
                            .map(|remaining| (Ok(*result), reductions.saturating_sub(remaining))),
                        _ => None,
                    };
                    #[cfg(test)]
                    if result.is_none()
                        && matches!(&call.operation, ProjectedCallOperation::Forward { .. })
                    {
                        observation::record_forward_miss(
                            module.metadata.source_identity,
                            call.source.offset.index(),
                        );
                    }
                    if let Some((value, cost)) = result {
                        let value = value?;
                        #[cfg(test)]
                        let projected_forward =
                            matches!(&call.operation, ProjectedCallOperation::Forward { .. });
                        #[cfg(test)]
                        let forwarding_bound = forwarding_binding.is_some();
                        x[0] = value;
                        x[1..].fill(dreamvm_term::execution_word_proof().nil());
                        metadata[0] = i64::from(reductions.saturating_sub(cost)) as u64;
                        metadata[2] = call.successor as u64 + 1;
                        if let Some(binding) = forwarding_binding {
                            #[allow(
                                clippy::drop_non_drop,
                                reason = "end the adapter's bank and target borrows before replacing the forwarding permission"
                            )]
                            drop(inputs);
                            forwarding_target = Some(
                                crate::execution_word_lowering::entry_adapter::ArgumentForwardingTarget::from_binding(binding),
                            );
                            inputs = IntegerEntryInputs::new(
                                reader.code_epoch(),
                                &mut bank.x,
                                &mut bank.y,
                                &mut bank.parents,
                                &mut scratch.metadata,
                                entry_reductions,
                                observed_epoch,
                                resume,
                                parent_count,
                                forwarding_target.as_ref(),
                            )
                            .ok_or(())?;
                            if let Some(helper) = helper_target.as_ref() {
                                inputs = inputs.with_scalar_binary_target(helper.abi());
                            }
                            if let (Some(target), Some((_, frame)), Some(receipt)) = (
                                target.as_ref(),
                                child_contexts.as_mut(),
                                child_receipt.as_deref_mut(),
                            ) {
                                inputs = inputs.with_machine_child(target, frame, receipt);
                            }
                        }
                        #[cfg(test)]
                        if projected_forward {
                            observation::record_forward_projection(
                                module.metadata.source_identity,
                                call.source.offset.index(),
                                entry_cost,
                                cost,
                            );
                        }
                        #[cfg(test)]
                        if forwarding_bound {
                            observation::pause_after_forward_binding();
                        }
                        continue;
                    }
                }
                break Ok((status, original_x, original_y, original_metadata));
            };
            let entered = inputs
                .machine_child_receipt()
                .is_some_and(|receipt| receipt.entered != 0);
            #[allow(
                clippy::drop_non_drop,
                reason = "end the parent context's bank and child-frame borrows before resetting unused child inputs"
            )]
            drop(inputs);
            if !entered && let Some(inputs) = child_inputs.as_mut() {
                let (x, y, parents, metadata) = inputs.banks_mut();
                x.fill(execution_word_proof().nil());
                y.fill(execution_word_proof().non_value());
                for parent in parents {
                    parent.y0 = execution_word_proof().nil();
                    parent.return_coordinate = 0;
                }
                *metadata = [0; 4];
            }
            {
                #[allow(
                    clippy::drop_non_drop,
                    reason = "end the target loans before consuming the incident"
                )]
                drop(helper_target);
                let incident = helper_invocation
                    .as_mut()
                    .and_then(|helper| helper.take_incident());
                result.map(|(status, x, y, metadata)| {
                    (status, x, y, metadata, incident, quiet_projected)
                })
            }
        };
    let result = if let Some(site) = machine_site {
        loan.with_integer_machine_child_read_scope(site, |parent, child, reader| {
            run_bank(parent, reader, Some(child))
        })
    } else {
        loan.with_integer_bank_read_scope(|bank, reader| run_bank(bank, reader, None))
    };
    let (status, original_x, original_y, original_metadata, helper_incident, quiet_projected) =
        result.map_err(|_| ())??;
    if status != 5 && helper_incident.is_some() {
        return Ok(NativeExit::PrivateInvariant);
    }
    if machine_run
        .as_ref()
        .is_some_and(|(_, receipt)| receipt.entered == 1)
    {
        return Ok(NativeExit::External);
    }
    let private_deopt = status == 4 && private_resume;
    if status == 4 {
        if scratch.metadata[2] == u64::MAX {
            return Ok(NativeExit::PrivateInvariant);
        }
        // Ordinary input refusal leaves all original words and scalars
        // unchanged. Candidate late defensive failures carry the impossible
        // source marker above and cannot become interpreter fallback.
        let unchanged = loan
            .with_integer_bank(|bank| bank.x == original_x && bank.y == original_y)
            .map_err(|_| ())?
            && scratch.metadata == original_metadata;
        if !unchanged {
            return Err(());
        }
        if !private_deopt {
            return Ok(NativeExit::Bytecode);
        }
    }
    let reductions = i32::try_from(scratch.metadata[0] as i64).map_err(|_| ())?;
    if reductions > entry_reductions || scratch.metadata[1] != observed_epoch {
        return Err(());
    }
    let active = u32::try_from(scratch.metadata[3]).map_err(|_| ())?;
    loan.with_integer_bank(|bank| {
        packet
            .verify_parent_records(&bank.parents, active, capacity as u32)
            .map(|_| ())
    })
    .map_err(|_| ())?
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
        let result = loan
            .with_integer_bank(|bank| decode(bank.x[0]))
            .map_err(|_| ())??;
        loan.publish_return(result, reductions).map_err(|_| ())?;
        return Ok(NativeExit::Bytecode);
    }
    let helper_incident_exit = status == 5;
    if !matches!(status, 1..=3) && !private_deopt && !helper_incident_exit {
        return Err(());
    }
    let source_selector = scratch.metadata[2];
    // A projected leaf already names its exact sealed source and successor.
    // Full frame publication needs the site only when the operation parks.
    let site_index = packet
        .sites()
        .iter()
        .position(|site| site.source().offset.index() as u64 + 1 == source_selector)
        .ok_or(())?;
    let site = &packet.sites()[site_index];
    let (x, y) = loan
        .with_integer_bank(|bank| {
            let mut x = [NativeIntegerSlot::Nil; INTEGER_RUNNING_X_WORDS];
            for (slot, word) in x.iter_mut().zip(bank.x) {
                *slot = decode(word)?;
            }
            Ok::<_, ()>((x, [decode(bank.y[0])?, decode(bank.y[1])?]))
        })
        .map_err(|_| ())??;
    let frame = NativeIntegerFrame {
        x,
        y,
        frame_words: site.frame_words(),
        parent_count: active as usize,
        source: site.source(),
        resume: source_selector,
        reductions,
        observed_epoch: scratch.metadata[1],
    };
    if status == 3
        && quiet_enabled
        && let Some((poll_remaining, post_refill_debit, result_word, successor_selector)) =
            quiet_projected
    {
        let stack_words = loan
            .private_stack_words_before_instruction(&frame, site)
            .map_err(|_| ())?;
        return Ok(NativeExit::QuietProjectedArithmetic(
            QuietProjectedArithmetic {
                quiet: QuietIntegerFrame {
                    frame,
                    site_index,
                    stack_words,
                },
                poll_remaining,
                post_refill_debit,
                result_word,
                successor_selector,
            },
        ));
    }
    if (status == 1 && quiet_enabled) || private_deopt {
        let stack_words = loan
            .private_stack_words_before_instruction(&frame, site)
            .map_err(|_| ())?;
        let quiet = QuietIntegerFrame {
            frame,
            site_index,
            stack_words,
        };
        return Ok(if private_deopt {
            NativeExit::PrivateDeopt(quiet)
        } else {
            NativeExit::Quiet(quiet)
        });
    }
    if status == 3
        && let Some(action) = packet.external_call(site.source())
        && loan
            .retain_integer_external_caller(packet, frame, site, action)
            .map_err(|_| ())?
    {
        #[cfg(test)]
        if deep_external_observation::record_retention(request, frame.parent_count) {
            let (banks, parents, _, _) = loan.test_retained_native_integer_banks();
            deep_external_observation::record_epoch_census(banks, parents);
            loan.code_epoch()
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
        return Ok(NativeExit::External);
    }
    #[cfg(test)]
    if status == 3
        && frame.parent_count == capacity
        && matches!(
            module.instructions.get(site.source().offset.index()),
            Some(Instruction::Call { .. })
        )
    {
        deep_external_observation::record_parent_capacity_refusal(request);
    }
    #[cfg(test)]
    if status == 3 && packet.external_call(site.source()).is_some() {
        deep_external_observation::record_external_publication(request, frame.parent_count);
    }
    if helper_incident_exit {
        #[cfg(test)]
        observation::record_scalar_incident(
            module.metadata.source_identity,
            helper_incident.as_ref(),
        );
        let outcome = settle_scalar_binary_incident(helper_incident);
        let published = loan.publish_integer_bank_before_instruction(packet, frame, site);
        // Preserve the first panic even if publishing the already-terminal
        // frame encounters another framework error.
        return match (published, outcome) {
            (_, NativeExit::CallbackPanic(payload)) => Ok(NativeExit::CallbackPanic(payload)),
            (_, NativeExit::CallbackProtocol) => Ok(NativeExit::CallbackProtocol),
            (Ok(()), outcome) => Ok(outcome),
            (Err(_), _) => Err(()),
        };
    }
    loan.publish_integer_bank_before_instruction(packet, frame, site)
        .map_err(|_| ())?;
    // Interrupt deopts to ordinary bytecode, which processes changed code/trace
    // policy. Only an unchanged-epoch reduction yield retains native control.
    if status == 3
        && let Some(action) = packet.external_call(site.source())
    {
        #[cfg(test)]
        observation::record_forward_fallback(
            module.metadata.source_identity,
            site.source().offset.index(),
        );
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
    fn requires_process_term_context(&self) -> bool {
        true
    }
    fn resume_in_scope(
        self: Box<Self>,
        mut scope: SelectedNativeRunScope<'_, '_, '_, '_>,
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
fn execute_term<'services, 'scope, 'loan, 'heap, 'dispatch, 'term_scope, 'plan>(
    artifact: &SelectedArtifactOwner,
    packet: &'plan dreamvm_native_statepoint::TermControlPlan,
    scope: &mut dreamvm_interp::NativeTermControlInvocationScope<
        'services,
        'scope,
        'loan,
        'heap,
        'dispatch,
        'term_scope,
        'plan,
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
            // The next slot must borrow its actual Dispatcher. An executable
            // continuation's context-free resume cannot perform process effects.
            // The original unpaid source remains in ProcessImpl and offers one
            // fresh scoped admission before its next ordinary instruction.
            match result.resume_ip {
                Some(resume_ip) => (
                    SelectedNativeOutcome::Pending(dreamvm_interp::InterpError::Yielded {
                        resume_ip,
                    }),
                    false,
                ),
                None => (
                    SelectedNativeOutcome::ProtocolFailure { displaced: None },
                    false,
                ),
            }
        }
        (6, Some(Result::EpochBeforeInstruction))
        | (4, Some(Result::BeforeInstructionDeopt))
        | (1, Some(Result::HeapCheckPending))
        | (7, None) => (SelectedNativeOutcome::ContinueBytecode, false),
        (
            8,
            Some(Result::AfterEffectHandoff {
                pending: Some(error),
            }),
        ) => (SelectedNativeOutcome::Pending(error), false),
        (8, Some(Result::AfterEffectHandoff { pending: None })) => {
            (SelectedNativeOutcome::ContinueBytecode, false)
        }
        (_, displaced) => (SelectedNativeOutcome::ProtocolFailure { displaced }, false),
    }
}

#[cfg(test)]
pub(crate) mod observation {
    use super::*;
    #[derive(Clone, Copy, Debug)]
    pub(in crate::native_code_service) struct Counts {
        pub entered_child_stop: Option<(u32, dreamvm_ir::InstructionSource)>,
        pub calls: u64,
        pub term_calls: u64,
        pub term_pending: u64,
        pub term_returns: u64,
        pub resumes: u64,
        pub scoped_entries: u64,
        pub quiet_refills: u64,
        pub quiet_refill_parent_records: u64,
        pub opaque_alias_observations: u64,
        pub opaque_aliases_valid: bool,
        pub opaque_root_relocated: bool,
        pub opaque_return_alias: Option<bool>,
        pub forward_projections: u64,
        pub forward_source_debits: i64,
        pub forward_bif_debits: i64,
        pub forward_equal_budget_refusals: u64,
        pub forward_misses: u64,
        pub forward_fallbacks: u64,
        pub scalar_start_success: u64,
        pub scalar_match_success: u64,
        pub scalar_match_mismatch: u64,
        pub scalar_match_before: u64,
        pub scalar_host_exits: u64,
        pub scalar_child_refusals: u64,
        pub scalar_before_cursor_preserved: u64,
        pub scalar_before_cursor_failed: u64,
        pub scalar_mismatch_cursor_preserved: u64,
        pub scalar_mismatch_cursor_failed: u64,
        pub scalar_protocol_incidents: u64,
        pub scalar_panic_incidents: u64,
        pub exits: [u64; 5],
    }
    #[derive(Clone, Copy)]
    struct Watch {
        source: Option<RawBeamSha256>,
        capacity: usize,
        term_head: Option<(usize, u32)>,
        forward_source_offset: Option<usize>,
        opaque_identity: Option<u64>,
        counts: Counts,
    }
    std::thread_local! {
        static WATCH: std::cell::Cell<Watch> = const { std::cell::Cell::new(Watch {
            source:None,capacity:256,term_head:None,forward_source_offset:None,opaque_identity:None,counts:Counts{entered_child_stop:None,calls:0,term_calls:0,term_pending:0,term_returns:0,resumes:0,scoped_entries:0,quiet_refills:0,quiet_refill_parent_records:0,opaque_alias_observations:0,opaque_aliases_valid:true,opaque_root_relocated:false,opaque_return_alias:None,forward_projections:0,forward_source_debits:0,forward_bif_debits:0,forward_equal_budget_refusals:0,forward_misses:0,forward_fallbacks:0,scalar_start_success:0,scalar_match_success:0,scalar_match_mismatch:0,scalar_match_before:0,scalar_host_exits:0,scalar_child_refusals:0,scalar_before_cursor_preserved:0,scalar_before_cursor_failed:0,scalar_mismatch_cursor_preserved:0,scalar_mismatch_cursor_failed:0,scalar_protocol_incidents:0,scalar_panic_incidents:0,exits:[0;5],}
        }) };
    }
    std::thread_local! {
        static AFTER_FORWARD_BINDING: std::cell::RefCell<Option<ForwardBindingPause>> = const { std::cell::RefCell::new(None) };
    }
    struct ForwardBindingPause {
        qualified: std::sync::mpsc::SyncSender<()>,
        observer_updated: std::sync::mpsc::Receiver<Result<(), String>>,
    }
    pub(in crate::native_code_service) fn begin(source: RawBeamSha256, capacity: usize) {
        WATCH.set(Watch {
            source: Some(source),
            capacity,
            term_head: None,
            forward_source_offset: None,
            opaque_identity: None,
            counts: Counts {
                entered_child_stop: None,
                calls: 0,
                term_calls: 0,
                term_pending: 0,
                term_returns: 0,
                resumes: 0,
                scoped_entries: 0,
                quiet_refills: 0,
                quiet_refill_parent_records: 0,
                opaque_alias_observations: 0,
                opaque_aliases_valid: true,
                opaque_root_relocated: false,
                opaque_return_alias: None,
                forward_projections: 0,
                forward_source_debits: 0,
                forward_bif_debits: 0,
                forward_equal_budget_refusals: 0,
                forward_misses: 0,
                forward_fallbacks: 0,
                scalar_start_success: 0,
                scalar_match_success: 0,
                scalar_match_mismatch: 0,
                scalar_match_before: 0,
                scalar_host_exits: 0,
                scalar_child_refusals: 0,
                scalar_before_cursor_preserved: 0,
                scalar_before_cursor_failed: 0,
                scalar_mismatch_cursor_preserved: 0,
                scalar_mismatch_cursor_failed: 0,
                scalar_protocol_incidents: 0,
                scalar_panic_incidents: 0,
                exits: [0; 5],
            },
        });
    }
    pub(in crate::native_code_service) fn begin_forward(source: RawBeamSha256, call_offset: usize) {
        begin(source, 256);
        let mut watch = WATCH.get();
        watch.forward_source_offset = Some(call_offset);
        WATCH.set(watch);
    }
    pub(in crate::native_code_service) fn pause_on_next_forward_binding(
        qualified: std::sync::mpsc::SyncSender<()>,
        observer_updated: std::sync::mpsc::Receiver<Result<(), String>>,
    ) {
        AFTER_FORWARD_BINDING.with(|slot| {
            *slot.borrow_mut() = Some(ForwardBindingPause {
                qualified,
                observer_updated,
            });
        });
    }
    pub(super) fn pause_after_forward_binding() {
        let pause = AFTER_FORWARD_BINDING.with(|slot| slot.borrow_mut().take());
        if let Some(pause) = pause {
            pause
                .qualified
                .send(())
                .expect("observer updater remains at the forwarding frontier");
            match pause
                .observer_updated
                .recv_timeout(std::time::Duration::from_secs(5))
            {
                Ok(Ok(())) => {}
                Ok(Err(error)) => panic!("observer update failed at forwarding frontier: {error}"),
                Err(error) => panic!("observer update missed forwarding frontier: {error}"),
            }
        }
    }
    pub(super) fn record_opaque_alias(source: BeamSourceIdentity, evidence: Option<(bool, u64)>) {
        let mut watch = WATCH.get();
        if !matches!(source, BeamSourceIdentity::RawBeam(source) if Some(source) == watch.source) {
            return;
        }
        let Some((aliased, identity)) = evidence else {
            return;
        };
        watch.counts.opaque_alias_observations += 1;
        watch.counts.opaque_aliases_valid &= aliased;
        if let Some(original) = watch.opaque_identity {
            watch.counts.opaque_root_relocated |= original != identity;
        } else {
            watch.opaque_identity = Some(identity);
        }
        WATCH.set(watch);
    }

    pub(super) fn record_entered_child_stop(status: u32, source: dreamvm_ir::InstructionSource) {
        let mut watch = WATCH.get();
        watch.counts.entered_child_stop = Some((status, source));
        WATCH.set(watch);
    }

    pub(super) fn record_opaque_return(evidence: Option<bool>) {
        let mut watch = WATCH.get();
        if watch.counts.opaque_alias_observations == 0 {
            return;
        }
        if let Some(aliased) = evidence {
            watch.counts.opaque_return_alias =
                Some(watch.counts.opaque_return_alias.unwrap_or(true) && aliased);
            WATCH.set(watch);
        }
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
            watch.counts.term_returns += u64::from(status == 0);
            WATCH.set(watch);
        }
    }
    pub(super) fn record_forward_projection(
        source: BeamSourceIdentity,
        call_offset: usize,
        source_debit: i32,
        total_debit: i32,
    ) {
        let mut watch = WATCH.get();
        if matches!(source, BeamSourceIdentity::RawBeam(source) if Some(source) == watch.source)
            && watch.forward_source_offset == Some(call_offset)
        {
            watch.counts.forward_projections += 1;
            watch.counts.forward_source_debits += i64::from(source_debit);
            watch.counts.forward_bif_debits += i64::from(total_debit) - i64::from(source_debit);
            WATCH.set(watch);
        }
    }
    pub(super) fn record_forward_budget(
        source: BeamSourceIdentity,
        call_offset: usize,
        remaining_body_budget: i32,
        body_debit: i32,
    ) {
        let mut watch = WATCH.get();
        if matches!(source, BeamSourceIdentity::RawBeam(source) if Some(source) == watch.source)
            && watch.forward_source_offset == Some(call_offset)
            && remaining_body_budget == body_debit
        {
            watch.counts.forward_equal_budget_refusals += 1;
            WATCH.set(watch);
        }
    }
    pub(super) fn record_forward_miss(source: BeamSourceIdentity, call_offset: usize) {
        let mut watch = WATCH.get();
        if matches!(source, BeamSourceIdentity::RawBeam(source) if Some(source) == watch.source)
            && watch.forward_source_offset == Some(call_offset)
        {
            watch.counts.forward_misses += 1;
            WATCH.set(watch);
        }
    }
    pub(super) fn record_forward_fallback(source: BeamSourceIdentity, call_offset: usize) {
        let mut watch = WATCH.get();
        if matches!(source, BeamSourceIdentity::RawBeam(source) if Some(source) == watch.source)
            && watch.forward_source_offset == Some(call_offset)
        {
            watch.counts.forward_fallbacks += 1;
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
    pub(super) fn record_scoped_entry(source: BeamSourceIdentity) {
        let mut watch = WATCH.get();
        if matches!(source,BeamSourceIdentity::RawBeam(source) if Some(source)==watch.source) {
            watch.counts.scoped_entries += 1;
            WATCH.set(watch);
        }
    }
    pub(super) fn record_quiet_refill(source: BeamSourceIdentity, parents: usize) {
        let mut watch = WATCH.get();
        if matches!(source,BeamSourceIdentity::RawBeam(source) if Some(source)==watch.source) {
            watch.counts.quiet_refills += 1;
            watch.counts.quiet_refill_parent_records += parents as u64;
            WATCH.set(watch);
        }
    }
    pub(crate) fn record_scalar_binary(
        site: &dreamvm_interp::NativeScalarBinarySite,
        status: u32,
        has_context: bool,
    ) {
        let _ = WATCH.try_with(|watch| {
            let mut current = watch.get();
            if !matches!(site.source().function.module.source(), BeamSourceIdentity::RawBeam(source) if Some(source) == current.source) {
                return;
            }
            if site.is_fused_start_and_match() {
                match status {
                    0 => {
                        current.counts.scalar_start_success =
                            current.counts.scalar_start_success.saturating_add(1);
                        current.counts.scalar_match_success =
                            current.counts.scalar_match_success.saturating_add(1);
                    }
                    1 => {
                        current.counts.scalar_start_success =
                            current.counts.scalar_start_success.saturating_add(1);
                        current.counts.scalar_match_mismatch =
                            current.counts.scalar_match_mismatch.saturating_add(1);
                    }
                    2 if has_context => {
                        current.counts.scalar_start_success =
                            current.counts.scalar_start_success.saturating_add(1);
                        current.counts.scalar_match_before =
                            current.counts.scalar_match_before.saturating_add(1);
                    }
                    _ => return,
                }
                watch.set(current);
                return;
            }
            let counter = match (site.failure().is_some(), status) {
                (false, 0) => &mut current.counts.scalar_start_success,
                (true, 0) => &mut current.counts.scalar_match_success,
                (true, 1) => &mut current.counts.scalar_match_mismatch,
                (true, 2) => &mut current.counts.scalar_match_before,
                _ => return,
            };
            *counter = counter.saturating_add(1);
            watch.set(current);
        });
    }

    #[cfg(feature = "test-observability")]
    pub(crate) fn record_scalar_rollback(
        site: &dreamvm_interp::NativeScalarBinarySite,
        outcome: dreamvm_interp::NativeScalarBinaryOutcome,
        before: Option<u64>,
        after: Option<u64>,
    ) {
        use dreamvm_interp::NativeScalarBinaryOutcome;
        let _ = WATCH.try_with(|watch| {
            let mut current = watch.get();
            if !matches!(site.source().function.module.source(), BeamSourceIdentity::RawBeam(source) if Some(source) == current.source) {
                return;
            }
            if let Some(before) = before {
                let preserved = after == Some(before);
                let counter = match (outcome, preserved) {
                    (NativeScalarBinaryOutcome::BeforeInstruction, true) => &mut current.counts.scalar_before_cursor_preserved,
                    (NativeScalarBinaryOutcome::BeforeInstruction, false) => &mut current.counts.scalar_before_cursor_failed,
                    (NativeScalarBinaryOutcome::Mismatch, true) => &mut current.counts.scalar_mismatch_cursor_preserved,
                    (NativeScalarBinaryOutcome::Mismatch, false) => &mut current.counts.scalar_mismatch_cursor_failed,
                    (NativeScalarBinaryOutcome::Success, _) => return,
                };
                *counter = counter.saturating_add(1);
                watch.set(current);
            }
        });
    }

    pub(super) fn record_scalar_incident(
        source: BeamSourceIdentity,
        incident: Option<
            &crate::execution_word_lowering::scalar_binary_adapter::ScalarBinaryIncident,
        >,
    ) {
        use crate::execution_word_lowering::scalar_binary_adapter::ScalarBinaryIncident;
        let _ = WATCH.try_with(|watch| {
            let mut current = watch.get();
            if !matches!(source, BeamSourceIdentity::RawBeam(source) if Some(source) == current.source) {
                return;
            }
            let counter = match incident {
                Some(ScalarBinaryIncident::Protocol) => &mut current.counts.scalar_protocol_incidents,
                Some(ScalarBinaryIncident::Panic(_)) => &mut current.counts.scalar_panic_incidents,
                None => return,
            };
            *counter = counter.saturating_add(1);
            watch.set(current);
        });
    }

    pub(super) fn record_scalar_child_refusal(source: BeamSourceIdentity) {
        let _ = WATCH.try_with(|watch| {
            let mut current = watch.get();
            if matches!(source, BeamSourceIdentity::RawBeam(source) if Some(source) == current.source) {
                current.counts.scalar_child_refusals = current.counts.scalar_child_refusals.saturating_add(1);
                watch.set(current);
            }
        });
    }

    pub(super) fn record_scalar_host_exit(source: BeamSourceIdentity) {
        let _ = WATCH.try_with(|watch| {
            let mut current = watch.get();
            if matches!(source, BeamSourceIdentity::RawBeam(source) if Some(source) == current.source) {
                current.counts.scalar_host_exits = current.counts.scalar_host_exits.saturating_add(1);
                watch.set(current);
            }
        });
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
