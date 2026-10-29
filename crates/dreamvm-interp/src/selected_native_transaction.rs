//! Source-qualified operations for a scoped native transaction.
use super::*;

#[cfg(feature = "test-observability")]
thread_local! {
    static REFUSE_TRANSACTION_SUCCESSOR: std::cell::Cell<Option<dreamvm_ir::InstructionSource>> = const { std::cell::Cell::new(None) };
    static REFUSED_TRANSACTION_SUCCESSOR: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static FUSED_SCALAR_FRONTIER: std::cell::Cell<Option<dreamvm_ir::InstructionSource>> = const { std::cell::Cell::new(None) };
    static FUSED_SCALAR_QUALIFICATIONS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    static RETURN_CATCH_PLAN: std::cell::Cell<Option<[u8; 32]>> = const { std::cell::Cell::new(None) };
    static RETURN_CATCH_COMPLETION: std::cell::Cell<Option<(u32, u32, u32)>> = const { std::cell::Cell::new(None) };
    static REFERENCE_PLAN: std::cell::Cell<Option<[u8; 32]>> = const { std::cell::Cell::new(None) };
    static REFERENCE_COMPLETIONS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// Observe completed reference guards for one original transaction plan.
#[cfg(feature = "test-observability")]
#[doc(hidden)]
pub fn observe_transaction_reference(plan: [u8; 32]) {
    REFERENCE_PLAN.set(Some(plan));
    REFERENCE_COMPLETIONS.set(0);
}

/// Count completed canonical reference guards in the selected plan.
#[cfg(feature = "test-observability")]
#[doc(hidden)]
pub fn transaction_reference_completions() -> u32 {
    REFERENCE_COMPLETIONS.get()
}

/// Observe the original conditional catch completion for one retained plan.
#[cfg(feature = "test-observability")]
#[doc(hidden)]
pub fn observe_transaction_return_catch(plan: [u8; 32]) {
    RETURN_CATCH_PLAN.set(Some(plan));
    RETURN_CATCH_COMPLETION.set(None);
}

/// Return the exact originating call, landing and completed catch ordinal.
#[cfg(feature = "test-observability")]
#[doc(hidden)]
pub fn transaction_return_catch_completion() -> Option<(u32, u32, u32)> {
    RETURN_CATCH_COMPLETION.get()
}

/// Observe qualification of one original frontier after scalar publication.
#[cfg(feature = "test-observability")]
#[doc(hidden)]
pub fn observe_fused_scalar_frontier(source: dreamvm_ir::InstructionSource) {
    FUSED_SCALAR_FRONTIER.set(Some(source));
    FUSED_SCALAR_QUALIFICATIONS.set(0);
}

/// Count qualifications of the selected fused frontier.
#[cfg(feature = "test-observability")]
#[doc(hidden)]
pub fn fused_scalar_qualifications() -> u32 {
    FUSED_SCALAR_QUALIFICATIONS.get()
}

/// Arm a single post-effect successor refusal for a real transaction control.
#[cfg(feature = "test-observability")]
#[doc(hidden)]
pub fn refuse_transaction_successor_once(source: dreamvm_ir::InstructionSource) {
    REFUSE_TRANSACTION_SUCCESSOR.set(Some(source));
    REFUSED_TRANSACTION_SUCCESSOR.set(false);
}

/// Report whether the exact armed post-effect refusal occurred.
#[cfg(feature = "test-observability")]
#[doc(hidden)]
pub fn transaction_successor_was_refused() -> bool {
    REFUSED_TRANSACTION_SUCCESSOR.get()
}

#[cfg(feature = "test-observability")]
fn refuse_transaction_successor(source: dreamvm_ir::InstructionSource) -> bool {
    REFUSE_TRANSACTION_SUCCESSOR.with(|slot| {
        if slot.get() == Some(source) {
            slot.set(None);
            REFUSED_TRANSACTION_SUCCESSOR.set(true);
            true
        } else {
            false
        }
    })
}
use dreamvm_native_statepoint::TransactionFrontier as Frontier;

/// One fresh return offer, valid only with its current Dispatcher loan.
#[doc(hidden)]
#[derive(Debug)]
pub struct NativeTransactionEntryRequest {
    source: Option<dreamvm_ir::InstructionSource>,
    origin: NativeTransactionEntryOrigin,
    steps: u32,
}

/// Original handoff that permits this one transaction entry attempt.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeTransactionEntryOrigin {
    /// Canonical callee entry and its call postlude have completed.
    InitialHead {
        arity: u32,
        kind: Option<NativeLocalCallKind>,
    },
    /// A canonical source completed and its postlude published this successor.
    CompletedSource,
    /// A priority-queued service resumed with its original open allowance.
    ScheduledSource,
    /// A hinted original return frame restored this caller.
    Returning { call_ip: usize },
}

/// Original terminal control after a transaction lender ends.
#[doc(hidden)]
#[allow(
    clippy::large_enum_variant,
    reason = "the original pending request leaves the lender without allocation"
)]
pub enum NativeTransactionOutput {
    /// Normal termination retains its result in canonical X0.
    Finished,
    /// Original pending or terminal interpreter request.
    Pending(InterpError),
}

impl ProcessImpl {
    /// Capture the canonical current source after a completed scheduler effect.
    #[doc(hidden)]
    pub fn completed_transaction_source(&self) -> Option<dreamvm_ir::InstructionSource> {
        if self.pending_process_bif_completion.is_some()
            || self.has_resident_exception()
            || self.is_direct_tail_return_pending()
        {
            return None;
        }
        let module = self.current_dispatch_activated_module()?.module();
        let function = module.function_at_ip(self.ip)?;
        Some(dreamvm_ir::InstructionSource {
            function: dreamvm_ir::FunctionSourceIdentity {
                module: module.semantic_identity(),
                entry: function.entry,
            },
            offset: dreamvm_ir::InstructionOffset::new(self.ip),
        })
    }

    /// Read the normal terminal from the original canonical X0 root.
    #[doc(hidden)]
    pub fn native_transaction_terminal_word(&self) -> ProcessWord {
        self.x_regs[0]
    }
}

impl NativeTransactionEntryRequest {
    /// Exact restored caller source.
    pub fn source(&self) -> Option<dreamvm_ir::InstructionSource> {
        self.source
    }

    /// Distinguish a real callee head from a restored returning call.
    pub fn origin(&self) -> NativeTransactionEntryOrigin {
        self.origin
    }

    /// Original returning-call coordinate, when this is a return offer.
    pub fn call_ip(&self) -> Option<usize> {
        match self.origin {
            NativeTransactionEntryOrigin::InitialHead { .. }
            | NativeTransactionEntryOrigin::CompletedSource
            | NativeTransactionEntryOrigin::ScheduledSource => None,
            NativeTransactionEntryOrigin::Returning { call_ip } => Some(call_ip),
        }
    }

    /// Source steps already charged in this slot.
    pub fn steps(&self) -> u32 {
        self.steps
    }

    pub(crate) fn discard_on_owner_transfer(&mut self) {
        self.source = None;
    }
}

impl Dispatcher<'_, '_, '_> {
    /// Discard a fresh offer when the current slot must leave its owner.
    #[doc(hidden)]
    pub fn discard_native_transaction_entry_hint(&mut self) {
        self.transaction_entry_hint = None;
    }

    /// Preserve a completed scheduler-owned source through this dispatch prologue.
    #[doc(hidden)]
    pub fn prepare_completed_transaction_source(&mut self, source: dreamvm_ir::InstructionSource) {
        if source.offset.index() == self.process.ip
            && source.function.module == self.cur_module.semantic_identity()
            && self
                .cur_module
                .function_at_ip(self.process.ip)
                .is_some_and(|function| function.entry == source.function.entry)
        {
            self.transaction_entry_hint =
                Some(NativeTransactionEntryHint::CompletedSource { source });
        }
    }

    /// Withdraw the exact completed source after its prologue selects retirement.
    #[doc(hidden)]
    pub fn take_retiring_completed_transaction_source(
        &mut self,
    ) -> Option<dreamvm_ir::InstructionSource> {
        match self.transaction_entry_hint.take() {
            Some(NativeTransactionEntryHint::CompletedSource { source }) => Some(source),
            _ => None,
        }
    }

    /// Preserve a priority-queued service source for a ready-only entry.
    #[doc(hidden)]
    pub fn prepare_scheduled_transaction_source(&mut self, source: dreamvm_ir::InstructionSource) {
        if source.offset.index() == self.process.ip
            && source.function.module == self.cur_module.semantic_identity()
            && self
                .cur_module
                .function_at_ip(self.process.ip)
                .is_some_and(|function| function.entry == source.function.entry)
        {
            self.transaction_entry_hint =
                Some(NativeTransactionEntryHint::ScheduledSource { source });
        }
    }

    /// Offer a successor only after the original source and postlude complete.
    pub(super) fn offer_completed_transaction_source(&mut self, ip: usize, ready_only: bool) {
        if !self.transaction_entry_enabled
            || self.process.native_local_call.active.is_some()
            || self.process.native_local_call.pending_external.is_some()
        {
            return;
        }
        let ExecutionModuleOwnerKind::Callable(callable) = &self.cur_module.owner().record.kind
        else {
            return;
        };
        let module = callable.module().module();
        let Some(function) = module.function_at_ip(ip) else {
            return;
        };
        let Some(&head_ip) = module.label_offsets.get(&function.entry) else {
            return;
        };
        if callable.module().is_coverage_instrumented() {
            return;
        }
        let Some(probe) = self
            .proc_ctx
            .as_deref()
            .and_then(|ctx| ctx.native_local_entry_probe)
        else {
            return;
        };
        let ready = if ready_only {
            probe.ready_transaction_entry(callable, head_ip, function.arity)
        } else {
            probe.should_nominate_transaction(callable, head_ip, function.arity, self.bif_table)
        };
        if ready {
            let source = dreamvm_ir::InstructionSource {
                function: dreamvm_ir::FunctionSourceIdentity {
                    module: self.cur_module.semantic_identity(),
                    entry: function.entry,
                },
                offset: dreamvm_ir::InstructionOffset::new(ip),
            };
            self.transaction_entry_hint = Some(if ready_only {
                NativeTransactionEntryHint::ScheduledSource { source }
            } else {
                NativeTransactionEntryHint::CompletedSource { source }
            });
        }
    }

    /// Borrow the exact restored callable and existing binding services.
    /// The callback ends before the mutable transaction invocation begins.
    #[doc(hidden)]
    pub fn with_native_transaction_binding<R>(
        &mut self,
        request: &NativeTransactionEntryRequest,
        callback: impl FnOnce(
            &CallableGenerationLease,
            &mut dreamvm_code_server::CodeServer,
            &dreamvm_bif_erlang::BifTable,
        ) -> R,
    ) -> Option<R> {
        let source = request.source()?;
        if source.offset.index() != self.process.ip
            || request.steps() != self.slot_steps
            || source.function.module != self.cur_module.semantic_identity()
            || self
                .cur_module
                .function_at_ip(self.process.ip)
                .is_none_or(|function| function.entry != source.function.entry)
        {
            return None;
        }
        let ExecutionModuleOwnerKind::Callable(callable) = &self.cur_module.owner().record.kind
        else {
            return None;
        };
        let context = self.proc_ctx.as_deref_mut()?;
        let code_server = context.code_server?;
        let mut server = code_server
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Some(callback(callable, &mut server, self.bif_table))
    }

    /// Withdraw the one-shot offer after the original return postlude.
    /// The offer is usable only with this still-borrowed Dispatcher.
    #[doc(hidden)]
    pub fn take_native_transaction_entry_request(
        &mut self,
    ) -> Option<NativeTransactionEntryRequest> {
        let hint = self.transaction_entry_hint.take()?;
        let resume_ip = self.process.ip;
        let resume = self.cur_module.function_at_ip(resume_ip)?;
        let origin = match hint {
            NativeTransactionEntryHint::Head { ip, arity, kind } if ip == resume_ip => {
                NativeTransactionEntryOrigin::InitialHead { arity, kind }
            }
            NativeTransactionEntryHint::CompletedSource { source }
                if source.offset.index() == resume_ip
                    && source.function.module == self.cur_module.semantic_identity()
                    && source.function.entry == resume.entry =>
            {
                NativeTransactionEntryOrigin::CompletedSource
            }
            NativeTransactionEntryHint::ScheduledSource { source }
                if source.offset.index() == resume_ip
                    && source.function.module == self.cur_module.semantic_identity()
                    && source.function.entry == resume.entry =>
            {
                NativeTransactionEntryOrigin::ScheduledSource
            }
            NativeTransactionEntryHint::Return { call_ip } => {
                if call_ip.checked_add(1) != Some(resume_ip) {
                    return None;
                }
                let call = self.cur_module.instructions.get(call_ip)?;
                if !matches!(
                    call,
                    Instruction::Call { .. }
                        | Instruction::CallExt { .. }
                        | Instruction::CallFun { .. }
                        | Instruction::CallFun2 { .. }
                ) || self
                    .cur_module
                    .function_at_ip(call_ip)
                    .is_none_or(|caller| caller.entry != resume.entry)
                {
                    return None;
                }
                NativeTransactionEntryOrigin::Returning { call_ip }
            }
            _ => return None,
        };
        Some(NativeTransactionEntryRequest {
            source: Some(dreamvm_ir::InstructionSource {
                function: dreamvm_ir::FunctionSourceIdentity {
                    module: self.cur_module.semantic_identity(),
                    entry: resume.entry,
                },
                offset: dreamvm_ir::InstructionOffset::new(resume_ip),
            }),
            origin,
            steps: self.slot_steps,
        })
    }
}

/// Original Dispatcher and generation-bound operations for one native entry.
/// This lexical owner contains no alternate term roots or continuation.
#[doc(hidden)]
pub struct NativeTransactionInvocationScope<'scope, 'dispatch, 'ctx, 'term_scope, 'plan> {
    dispatcher: &'scope mut Dispatcher<'dispatch, 'ctx, 'term_scope>,
    owner: ExecutionModuleDispatchBorrow,
    plan: &'plan dreamvm_native_statepoint::TransactionPlan,
    operations: &'plan [Option<NativeTransactionOperation>],
    scalars: &'plan [Option<dreamvm_native_statepoint::TransactionScalarInterval>],
    return_path: Option<&'plan dreamvm_native_statepoint::TransactionReturnPath>,
    return_kinds: Option<&'plan [Option<dreamvm_native_statepoint::TransactionSiteKind>]>,
    epoch: &'scope std::sync::atomic::AtomicU64,
    observed_epoch: u64,
    ordinal: u32,
    escape: Option<InterpError>,
    terminal: bool,
    panic: Option<Box<dyn core::any::Any + Send>>,
}

impl<'scope, 'dispatch, 'ctx, 'term_scope, 'plan>
    NativeTransactionInvocationScope<'scope, 'dispatch, 'ctx, 'term_scope, 'plan>
{
    /// Qualify the exact current owner, source and frame before native entry.
    /// Refusal leaves the original Dispatcher and source unchanged.
    #[doc(hidden)]
    #[allow(
        clippy::too_many_arguments,
        reason = "the lexical invocation borrows distinct existing owners"
    )]
    pub fn new(
        dispatcher: &'scope mut Dispatcher<'dispatch, 'ctx, 'term_scope>,
        request: &NativeTransactionEntryRequest,
        plan: &'plan dreamvm_native_statepoint::TransactionPlan,
        operations: &'plan [Option<NativeTransactionOperation>],
        scalars: &'plan [Option<dreamvm_native_statepoint::TransactionScalarInterval>],
        return_path: Option<&'plan dreamvm_native_statepoint::TransactionReturnPath>,
        return_kinds: Option<&'plan [Option<dreamvm_native_statepoint::TransactionSiteKind>]>,
        identity_runtime_owner: Option<&dreamvm_term::VmIdentityRuntimeOwner>,
        epoch: &'scope std::sync::atomic::AtomicU64,
        observed_epoch: u64,
        ordinal: u32,
    ) -> Result<Self, NativeLocalCallEntryRefusal> {
        let context_matches = dispatcher.proc_ctx.as_deref().is_some_and(|ctx| {
            let domain = ctx.services.identity_domain();
            ctx.current_process.as_ref().is_some_and(|current| {
                current.pid == &dispatcher.process.pid
                    && identity_runtime_owner.map_or_else(
                        || current.key.matches(domain, &dispatcher.process.pid),
                        |owner| owner.belongs_to_vm(domain),
                    )
            }) && dispatcher
                .cur_module
                .activated_module()
                .belongs_to_vm(domain)
                && ctx.resident_ops.identity_domain().same_vm(domain)
                && ctx.term_context.is_some()
                && ctx.lexical_semantics.is_some()
        });
        let return_matches = match (return_path, return_kinds) {
            (Some(path), Some(kinds)) if kinds.len() == plan.sites().len() => {
                let (call, landing) = path.endpoints();
                landing == ordinal
                    && plan
                        .sites()
                        .get(call as usize)
                        .is_some_and(|site| Some(site.source.offset.index()) == request.call_ip())
            }
            (None, None) => true,
            _ => false,
        };
        let initial = match return_path {
            Some(path) => path.source_initialization(plan, ordinal),
            None => plan
                .sites()
                .get(ordinal as usize)
                .and_then(|site| site.initialized),
        };
        let initial_kind = match return_kinds {
            Some(kinds) => kinds.get(ordinal as usize).copied().flatten(),
            None => plan.sites().get(ordinal as usize).and_then(|site| {
                (plan.source_entry(site.source) == Some(ordinal)).then_some(site.kind)
            }),
        };
        if operations.len() != plan.sites().len()
            || scalars.len() != plan.sites().len()
            || !return_matches
            || (matches!(
                request.origin(),
                NativeTransactionEntryOrigin::InitialHead { .. }
            ) && ordinal != plan.entry())
            || initial_kind.is_none()
            || (matches!(
                initial_kind,
                Some(dreamvm_native_statepoint::TransactionSiteKind::ConditionalCatchEnd)
            ) && dispatcher.process.caught_exception_pending)
            || request
                .source()
                .is_none_or(|source| plan.ordinal(source) != Some(ordinal))
            || request.steps() != dispatcher.slot_steps
            || !core::ptr::eq(epoch, dispatcher.process.code_load_epoch().as_atomic())
            || epoch.load(std::sync::atomic::Ordering::Acquire) != observed_epoch
            || dispatcher.process.native_local_call.active.is_some()
            || dispatcher.process.gates.bits() != 0
            || !context_matches
            || initial.is_none_or(|initialized| {
                !Dispatcher::transaction_source_shape_matches(
                    dispatcher.process,
                    &dispatcher.cur_module,
                    plan,
                    ordinal,
                    dispatcher.process.ip,
                    initialized,
                )
            })
        {
            return Err(NativeLocalCallEntryRefusal::Stale);
        }
        let owner = dispatcher.cur_module.owner().dispatch_borrow();
        Ok(Self {
            dispatcher,
            owner,
            plan,
            operations,
            scalars,
            return_path,
            return_kinds,
            epoch,
            observed_epoch,
            ordinal,
            escape: None,
            terminal: false,
            panic: None,
        })
    }

    fn source_kind(&self, ordinal: u32) -> Option<dreamvm_native_statepoint::TransactionSiteKind> {
        match self.return_kinds {
            Some(kinds) => kinds.get(ordinal as usize).copied().flatten(),
            None => self.plan.entry_kind(ordinal),
        }
    }

    fn source_qualifies(&self, ordinal: u32) -> bool {
        self.source_qualifies_at(ordinal, self.dispatcher.process.ip)
    }

    fn source_qualifies_at(&self, ordinal: u32, ip: usize) -> bool {
        if !self.owner.same_owner(self.dispatcher.cur_module.owner()) {
            return false;
        }
        let Some(kind) = self.source_kind(ordinal) else {
            return false;
        };
        self.source_kind_qualifies_at(ordinal, ip, kind)
    }

    fn source_kind_qualifies_at(
        &self,
        ordinal: u32,
        ip: usize,
        kind: dreamvm_native_statepoint::TransactionSiteKind,
    ) -> bool {
        if matches!(
            kind,
            dreamvm_native_statepoint::TransactionSiteKind::ConditionalCatchEnd
        ) && self.dispatcher.process.caught_exception_pending
        {
            return false;
        }
        let initialized = match self.return_path {
            Some(path) => path.source_initialization(self.plan, ordinal),
            None => self
                .plan
                .sites()
                .get(ordinal as usize)
                .and_then(|site| site.initialized),
        };
        initialized.is_some_and(|initialized| {
            Dispatcher::transaction_source_shape_matches(
                self.dispatcher.process,
                &self.dispatcher.cur_module,
                self.plan,
                ordinal,
                ip,
                initialized,
            )
        })
    }

    /// Whether the retained binding contains a scalar certificate here.
    #[doc(hidden)]
    pub fn can_prepare_scalar(&self, ordinal: u32) -> bool {
        self.scalars
            .get(ordinal as usize)
            .is_some_and(Option::is_some)
            && matches!(
                self.source_kind(ordinal),
                Some(dreamvm_native_statepoint::TransactionSiteKind::ArithmeticCandidate)
            )
    }

    /// Read both Small inputs without charging or publishing the source.
    /// A non-Small or unavailable input stays on its original bytecode path.
    #[doc(hidden)]
    pub fn prepare_scalar(
        &self,
        ordinal: u32,
    ) -> Result<Option<[i64; 2]>, NativeLocalCallEntryRefusal> {
        use dreamvm_native_statepoint::TransactionScalarInput;
        use dreamvm_term::DecodedExecutionWord;

        if self.escape.is_some()
            || self.terminal
            || self.panic.is_some()
            || self.ordinal != ordinal
            || !self.source_qualifies(ordinal)
        {
            return Err(NativeLocalCallEntryRefusal::Stale);
        }
        if !self.dispatcher.selected_small_arithmetic_ready() {
            return Ok(None);
        }
        let owner = &self.owner;
        let Some(interval) = self.scalars.get(ordinal as usize).copied().flatten() else {
            return Ok(None);
        };
        let site = self
            .plan
            .sites()
            .get(ordinal as usize)
            .ok_or(NativeLocalCallEntryRefusal::Publication)?;
        let bif = match owner.module().instructions.get(site.source.offset.index()) {
            Some(Instruction::Bif2 { bif, .. } | Instruction::GcBif2 { bif, .. }) => *bif,
            _ => return Err(NativeLocalCallEntryRefusal::Publication),
        };
        if self
            .dispatcher
            .bif_table
            .selected_small_arithmetic_operator(bif)
            .is_none()
        {
            return Ok(None);
        }
        let mut result = [0; 2];
        for (output, input) in result.iter_mut().zip(interval.inputs()) {
            *output = match input {
                TransactionScalarInput::Small(value)
                    if dreamvm_term::PortableImmediate::small(value).is_ok() =>
                {
                    value
                }
                TransactionScalarInput::Register(register) => {
                    let Ok(word) = self.dispatcher.process.resident_process_word(register) else {
                        return Ok(None);
                    };
                    match dreamvm_term::execution_word_proof().classify_public(word) {
                        Ok(DecodedExecutionWord::Small(value)) => value,
                        _ => return Ok(None),
                    }
                }
                TransactionScalarInput::Small(_) => return Ok(None),
            };
        }
        Ok(Some(result))
    }

    /// Publish a proven nonallocating prefix in its original source order.
    /// A preemption leaves the next source unpaid for canonical dispatch.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "canonical dispatch retains its move-only errors"
    )]
    pub fn publish_pure_prefix(
        &mut self,
        ordinal: u32,
    ) -> Result<(dreamvm_native_code::TransactionOperationResult, u32), NativeLocalCallEntryRefusal>
    {
        use dreamvm_native_code::TransactionOperationResult as ResultCode;

        if self.escape.is_some() || self.terminal || self.panic.is_some() || self.ordinal != ordinal
        {
            return Err(NativeLocalCallEntryRefusal::Stale);
        }
        let prefix = self
            .plan
            .pure_prefix(ordinal)
            .ok_or(NativeLocalCallEntryRefusal::Publication)?;
        let owner = &self.owner;
        for site in prefix {
            if self.epoch.load(std::sync::atomic::Ordering::Acquire) != self.observed_epoch {
                return Ok((ResultCode::Interrupt, self.ordinal));
            }
            if self.dispatcher.process.ip != site.source.offset.index()
                || self.dispatcher.process.gates.bits() != 0
                || !self.owner.same_owner(self.dispatcher.cur_module.owner())
            {
                return Ok((ResultCode::BeforeSourceDeopt, self.ordinal));
            }
            let instruction = owner
                .module()
                .instructions
                .get(site.source.offset.index())
                .ok_or(NativeLocalCallEntryRefusal::Publication)?;
            let destination_exists = |register: Register| match register {
                Register::X(index) => usize::from(index) < self.dispatcher.process.x_regs.len(),
                Register::Y(index) => usize::from(index) < self.dispatcher.process.y_top,
            };
            let nonallocating = match instruction {
                Instruction::Move {
                    src: Operand::Register(_),
                    dst,
                } => destination_exists(*dst),
                Instruction::Swap { a, b } => destination_exists(*a) && destination_exists(*b),
                Instruction::InitYregs { .. } => true,
                _ => return Err(NativeLocalCallEntryRefusal::Publication),
            };
            if !nonallocating {
                return Ok((ResultCode::BeforeSourceDeopt, self.ordinal));
            }
            let cost = self.dispatcher.selected_instruction_cost(
                instruction,
                owner,
                site.source.offset.index(),
            );
            let before = self.dispatcher.process.fcalls;
            let after = before.saturating_sub(cost as i32);
            let steps = self.dispatcher.slot_steps.saturating_add(site.source_steps);
            if self.dispatcher.preemptible
                && LatencyPolicy::ALLOW_PREEMPTION
                && ((cost != 0 && LatencyPolicy::should_yield(after))
                    || steps >= SLOT_STEP_CAP
                    || dreamvm_gc::young_alloc_pressure())
            {
                return Ok((ResultCode::BeforeSourceDeopt, self.ordinal));
            }
            let mut ip = self.dispatcher.process.ip;
            let mut fcalls = after;
            let result = match instruction {
                Instruction::Move { src, dst } if matches!(src, Operand::Register(_)) => {
                    self.dispatcher.op_move_local(src, dst, owner, &mut ip)
                }
                Instruction::Swap { a, b } => {
                    self.dispatcher
                        .with_canonical_dispatch(&mut ip, &mut fcalls, |s| {
                            s.op_swap(a, b, owner.module())
                        })
                }
                Instruction::InitYregs { regs } => {
                    self.dispatcher
                        .with_canonical_dispatch(&mut ip, &mut fcalls, |s| {
                            s.op_init_yregs(regs, owner.module())
                        })
                }
                _ => return Err(NativeLocalCallEntryRefusal::Publication),
            };
            self.dispatcher.slot_steps = steps;
            self.dispatcher.process.ip = ip;
            self.dispatcher.process.fcalls = fcalls;
            match result {
                Ok(()) => {}
                Err(DispatchStop::Error(error)) => {
                    self.escape = Some(error);
                    return Ok((ResultCode::Pending, self.ordinal));
                }
                Err(DispatchStop::Step(step)) => {
                    return match self.dispatcher.finalize_step(step) {
                        Ok(_) => {
                            self.terminal = true;
                            Ok((ResultCode::Terminal, self.ordinal))
                        }
                        Err(error) => {
                            self.escape = Some(error);
                            Ok((ResultCode::Pending, self.ordinal))
                        }
                    };
                }
            }
            self.ordinal = self
                .ordinal
                .checked_add(1)
                .ok_or(NativeLocalCallEntryRefusal::Publication)?;
            if let Err(error) = self
                .dispatcher
                .finish_successful_instruction_postlude(&mut ip, &mut fcalls)
            {
                self.dispatcher.process.ip = ip;
                self.dispatcher.process.fcalls = fcalls;
                self.escape = Some(error);
                return Ok((ResultCode::Pending, self.ordinal));
            }
            self.dispatcher.process.ip = ip;
            self.dispatcher.process.fcalls = fcalls;
        }
        Ok((ResultCode::Completed, self.ordinal))
    }

    /// Publish a selected Small result at its original arithmetic source.
    /// The result comes from the already-qualified selected native invocation.
    #[doc(hidden)]
    pub fn publish_scalar(
        &mut self,
        ordinal: u32,
        value: i64,
    ) -> Result<(dreamvm_native_code::TransactionOperationResult, u32), NativeLocalCallEntryRefusal>
    {
        use dreamvm_native_code::TransactionOperationResult as ResultCode;

        if self.epoch.load(std::sync::atomic::Ordering::Acquire) != self.observed_epoch {
            return Ok((ResultCode::Interrupt, self.ordinal));
        }
        if self.prepare_scalar(ordinal)?.is_none() {
            return Ok((ResultCode::BeforeSourceDeopt, self.ordinal));
        }
        let owner = &self.owner;
        let interval = self
            .scalars
            .get(ordinal as usize)
            .copied()
            .flatten()
            .ok_or(NativeLocalCallEntryRefusal::Publication)?;
        let (success, end) = interval.successors();
        let site = self
            .plan
            .sites()
            .get(ordinal as usize)
            .ok_or(NativeLocalCallEntryRefusal::Publication)?;
        let successor = self
            .plan
            .sites()
            .get(success as usize)
            .ok_or(NativeLocalCallEntryRefusal::Publication)?;
        if site.source.offset.index().checked_add(1) != Some(successor.source.offset.index()) {
            return Err(NativeLocalCallEntryRefusal::Publication);
        }
        let instruction = owner
            .module()
            .instructions
            .get(site.source.offset.index())
            .ok_or(NativeLocalCallEntryRefusal::Publication)?;
        let gc_live = match instruction {
            Instruction::GcBif2 { live, .. } => Some(*live),
            Instruction::Bif2 { .. } => None,
            _ => return Err(NativeLocalCallEntryRefusal::Publication),
        };
        let destination = interval.destination();
        let destination_exists = match destination {
            Register::X(index) => usize::from(index) < self.dispatcher.process.x_regs.len(),
            Register::Y(index) => usize::from(index) < self.dispatcher.process.y_top,
        };
        let word = self
            .dispatcher
            .proc_ctx
            .as_deref()
            .and_then(|context| context.term_context)
            .and_then(|terms| terms.small_word(value).ok());
        let Some(word) = word.filter(|_| destination_exists) else {
            return Ok((ResultCode::BeforeSourceDeopt, self.ordinal));
        };
        let cost = self.dispatcher.selected_instruction_cost(
            instruction,
            owner,
            site.source.offset.index(),
        );
        let before = self.dispatcher.process.fcalls;
        let after = before.saturating_sub(cost as i32);
        let steps = self.dispatcher.slot_steps.saturating_add(site.source_steps);
        if self.dispatcher.preemptible
            && LatencyPolicy::ALLOW_PREEMPTION
            && ((cost != 0 && LatencyPolicy::should_yield(after))
                || steps >= SLOT_STEP_CAP
                || dreamvm_gc::young_alloc_pressure())
        {
            return Ok((ResultCode::BeforeSourceDeopt, self.ordinal));
        }
        if let Some(live) = gc_live {
            self.dispatcher.process.record_gc_live(live);
        }
        self.dispatcher.process.fcalls = after;
        self.dispatcher.slot_steps = steps;
        if let Err(error) = self
            .dispatcher
            .process
            .write_process_word(destination, word)
        {
            self.escape = Some(error);
            return Ok((ResultCode::Pending, ordinal));
        }
        self.ordinal = success;
        self.dispatcher.process.ip = successor.source.offset.index();
        let mut ip = self.dispatcher.process.ip;
        let mut fcalls = self.dispatcher.process.fcalls;
        if let Err(error) = self
            .dispatcher
            .finish_successful_instruction_postlude(&mut ip, &mut fcalls)
        {
            self.dispatcher.process.ip = ip;
            self.dispatcher.process.fcalls = fcalls;
            self.escape = Some(error);
            return Ok((ResultCode::Pending, self.ordinal));
        }
        self.dispatcher.process.ip = ip;
        self.dispatcher.process.fcalls = fcalls;
        if success != end {
            return self.publish_pure_prefix(success);
        }
        Ok((ResultCode::Completed, success))
    }

    /// Observe the original slot state after a completed operation.
    #[doc(hidden)]
    pub fn slot_observations(&self) -> (i32, u32, bool, bool, u32) {
        (
            self.dispatcher.process.fcalls,
            self.dispatcher.slot_steps,
            self.dispatcher.preemptible && LatencyPolicy::ALLOW_PREEMPTION,
            dreamvm_gc::young_alloc_pressure(),
            SLOT_STEP_CAP,
        )
    }

    /// Exact source after the completed portion of this invocation.
    #[doc(hidden)]
    pub fn current_ordinal(&self) -> u32 {
        self.ordinal
    }

    /// Borrow the original code epoch used by this invocation.
    #[doc(hidden)]
    pub fn code_epoch(&self) -> &'scope std::sync::atomic::AtomicU64 {
        self.epoch
    }

    /// Observe the original trace generation and debugger attachment gate.
    #[doc(hidden)]
    pub fn trace_observations(
        &self,
    ) -> Option<(
        *const std::sync::atomic::AtomicU64,
        u64,
        *const std::sync::atomic::AtomicBool,
    )> {
        let vm = self.dispatcher.proc_ctx.as_deref()?.vm_registries?;
        let generation = &vm.selected_trace_pattern_generation;
        Some((
            generation,
            generation.load(std::sync::atomic::Ordering::Acquire),
            vm.debugger_attachment_gate_ptr(),
        ))
    }

    /// Publish control produced by the selected, fully verified invocation.
    /// Generated Jump leaves reductions and paid phase unchanged.
    ///
    /// # Errors
    /// Refuses a stale source, budget, frame or observer before mutation.
    #[doc(hidden)]
    pub fn sync_verified_control(
        &mut self,
        ordinal: u32,
        reductions: i32,
        steps: u32,
        paid_phase: u32,
    ) -> Result<(), NativeLocalCallEntryRefusal> {
        let current_steps = self.dispatcher.slot_steps;
        if self.escape.is_some()
            || self.terminal
            || self.panic.is_some()
            || paid_phase != 0
            || reductions != self.dispatcher.process.fcalls
            || steps < current_steps
            || (ordinal != self.ordinal && steps == current_steps)
            || (self.dispatcher.preemptible
                && LatencyPolicy::ALLOW_PREEMPTION
                && steps >= SLOT_STEP_CAP)
        {
            return Err(NativeLocalCallEntryRefusal::Stale);
        }
        let site = self
            .plan
            .sites()
            .get(ordinal as usize)
            .ok_or(NativeLocalCallEntryRefusal::Publication)?;
        let ip = site.source.offset.index();
        let kind = self.source_kind(ordinal);
        let cold_exit = kind.is_none_or(|kind| {
            matches!(
                kind,
                dreamvm_native_statepoint::TransactionSiteKind::ColdExit
            )
        });
        let original_source = self.owner.same_owner(self.dispatcher.cur_module.owner())
            && site.source.function.module == self.dispatcher.cur_module.semantic_identity()
            && site.source.function == self.plan.execution().source;
        if !original_source
            || (!cold_exit
                && !kind.is_some_and(|kind| self.source_kind_qualifies_at(ordinal, ip, kind)))
        {
            return Err(NativeLocalCallEntryRefusal::Stale);
        }
        self.dispatcher.process.ip = ip;
        self.dispatcher.slot_steps = steps;
        self.ordinal = ordinal;
        Ok(())
    }

    /// Retain a caught helper panic until the original lender has ended.
    ///
    /// # Errors
    /// Returns the original payload if another panic is already retained.
    #[doc(hidden)]
    pub fn retain_framework_panic(
        &mut self,
        payload: Box<dyn core::any::Any + Send>,
    ) -> Result<(), Box<dyn core::any::Any + Send>> {
        if self.panic.is_some() {
            return Err(payload);
        }
        self.dispatcher.transaction_entry_hint = None;
        self.panic = Some(payload);
        Ok(())
    }

    /// Execute one bound original primitive and settle its canonical outcome.
    #[doc(hidden)]
    pub fn execute_frontier(
        &mut self,
        ordinal: u32,
        observers: &NativeTransactionObservers<'_>,
    ) -> Result<(dreamvm_native_code::TransactionOperationResult, u32), NativeLocalCallEntryRefusal>
    {
        self.execute_frontier_inner(
            ordinal,
            observers,
            #[cfg(feature = "test-observability")]
            false,
        )
    }

    /// Publish an optional sealed prefix before its exact next frontier.
    /// A stop during publication never executes that frontier.
    #[doc(hidden)]
    pub fn execute_fused_frontier(
        &mut self,
        start: u32,
        frontier: u32,
        scalar_result: Option<i64>,
        observers: &NativeTransactionObservers<'_>,
    ) -> Result<(dreamvm_native_code::TransactionOperationResult, u32), NativeLocalCallEntryRefusal>
    {
        use dreamvm_native_code::TransactionOperationResult as ResultCode;

        #[cfg(feature = "test-observability")]
        let fused_scalar = scalar_result.is_some() && start != frontier;
        if self.ordinal != start {
            return Err(NativeLocalCallEntryRefusal::Stale);
        }
        if let Some(value) = scalar_result {
            let interval = self
                .scalars
                .get(start as usize)
                .copied()
                .flatten()
                .ok_or(NativeLocalCallEntryRefusal::Publication)?;
            if interval.successors().1 != frontier {
                return Err(NativeLocalCallEntryRefusal::Publication);
            }
            let (result, next) = self.publish_scalar(start, value)?;
            if result != ResultCode::Completed {
                return Ok((result, next));
            }
            if next != frontier {
                return Err(NativeLocalCallEntryRefusal::Publication);
            }
        } else if start != frontier {
            let prefix = self
                .plan
                .pure_prefix(start)
                .ok_or(NativeLocalCallEntryRefusal::Publication)?;
            let length = u32::try_from(prefix.len())
                .map_err(|_| NativeLocalCallEntryRefusal::Publication)?;
            if start.checked_add(length) != Some(frontier) {
                return Err(NativeLocalCallEntryRefusal::Publication);
            }
            let (result, next) = self.publish_pure_prefix(start)?;
            if result != ResultCode::Completed {
                return Ok((result, next));
            }
            if next != frontier {
                return Err(NativeLocalCallEntryRefusal::Publication);
            }
        }
        self.execute_frontier_inner(
            frontier,
            observers,
            #[cfg(feature = "test-observability")]
            fused_scalar,
        )
    }

    fn execute_frontier_inner(
        &mut self,
        ordinal: u32,
        observers: &NativeTransactionObservers<'_>,
        #[cfg(feature = "test-observability")] fused_scalar: bool,
    ) -> Result<(dreamvm_native_code::TransactionOperationResult, u32), NativeLocalCallEntryRefusal>
    {
        use dreamvm_native_code::TransactionOperationResult as ResultCode;

        if self.escape.is_some() || self.terminal || self.panic.is_some() || self.ordinal != ordinal
        {
            return Err(NativeLocalCallEntryRefusal::Stale);
        }
        if self.epoch.load(std::sync::atomic::Ordering::Acquire) != self.observed_epoch {
            return Ok((ResultCode::Interrupt, ordinal));
        }
        if self.dispatcher.process.gates.bits() != 0 || !self.source_qualifies(ordinal) {
            return Ok((ResultCode::BeforeSourceDeopt, ordinal));
        }
        #[cfg(feature = "test-observability")]
        if fused_scalar
            && FUSED_SCALAR_FRONTIER.get() == Some(self.plan.sites()[ordinal as usize].source)
        {
            FUSED_SCALAR_QUALIFICATIONS.set(FUSED_SCALAR_QUALIFICATIONS.get() + 1);
        }
        let site = self
            .plan
            .sites()
            .get(ordinal as usize)
            .ok_or(NativeLocalCallEntryRefusal::Publication)?;
        let operation = self
            .operations
            .get(ordinal as usize)
            .copied()
            .flatten()
            .ok_or(NativeLocalCallEntryRefusal::Publication)?;
        let owner = &self.owner;
        let instruction = owner
            .module()
            .instructions
            .get(site.source.offset.index())
            .ok_or(NativeLocalCallEntryRefusal::Publication)?;
        let expected_frontier = match self.source_kind(ordinal) {
            Some(dreamvm_native_statepoint::TransactionSiteKind::Frontier(frontier)) => {
                Some(frontier)
            }
            Some(dreamvm_native_statepoint::TransactionSiteKind::ConditionalCatchEnd) => {
                Some(Frontier::CatchEnd)
            }
            Some(dreamvm_native_statepoint::TransactionSiteKind::ArithmeticCandidate) => {
                match instruction {
                    Instruction::Bif2 { .. } => Some(Frontier::Bif2),
                    Instruction::GcBif2 { .. } => Some(Frontier::GcBif2),
                    _ => None,
                }
            }
            _ => None,
        };
        if expected_frontier != Some(operation.frontier) {
            return Err(NativeLocalCallEntryRefusal::Publication);
        }
        let cost = self.dispatcher.selected_instruction_cost(
            instruction,
            owner,
            site.source.offset.index(),
        );
        let before = self.dispatcher.process.fcalls;
        let after = before.saturating_sub(cost as i32);
        let steps = self.dispatcher.slot_steps.saturating_add(site.source_steps);
        let call_or_return = matches!(
            instruction,
            Instruction::Call { .. }
                | Instruction::CallOnly { .. }
                | Instruction::CallExt { .. }
                | Instruction::CallExtOnly { .. }
                | Instruction::CallFun { .. }
                | Instruction::CallFun2 { .. }
                | Instruction::CallFunLast { .. }
                | Instruction::CallFun2Last { .. }
                | Instruction::Return
        );
        if self.dispatcher.preemptible
            && LatencyPolicy::ALLOW_PREEMPTION
            && ((cost != 0 && LatencyPolicy::should_yield(after))
                || steps >= SLOT_STEP_CAP
                || dreamvm_gc::young_alloc_pressure()
                || (call_or_return && self.dispatcher.original_call_has_pending_controls()))
        {
            return Ok((ResultCode::BeforeSourceDeopt, ordinal));
        }
        let mut ip = self.dispatcher.process.ip;
        let mut fcalls = after;
        let caller_depth = self.dispatcher.process.call_stack.len();
        self.dispatcher.process.gates.expire_debugger_x_context();
        #[cfg(not(feature = "adjacent-tuple-projection"))]
        let _ = observers;
        #[cfg(feature = "adjacent-tuple-projection")]
        if let Some(terminal) = self.plan.adjacent_tuple_projection_terminal(ordinal)
            && let Some(ctx) = self.dispatcher.proc_ctx.as_deref_mut()
        {
            use std::sync::atomic::Ordering;
            let plan = self.plan;
            let return_path = self.return_path;
            let return_kinds = self.return_kinds;
            let epoch = self.epoch;
            let observed_epoch = self.observed_epoch;
            let current_module = &self.dispatcher.cur_module;
            let start_ip = ip;
            self.dispatcher.process.ip = ip;
            self.dispatcher.process.fcalls = fcalls;
            let walked = adjacent_tuple_projection::walk(
                self.dispatcher.process,
                ctx,
                owner,
                ip,
                steps,
                self.dispatcher.preemptible,
                #[cfg(feature = "test-observability")]
                true,
                |process, next_ip| {
                    let Some(delta) = next_ip
                        .checked_sub(start_ip)
                        .and_then(|n| u32::try_from(n).ok())
                    else {
                        return false;
                    };
                    let Some(next) = ordinal.checked_add(delta) else {
                        return false;
                    };
                    if next >= terminal
                        || epoch.load(Ordering::Acquire) != observed_epoch
                        || observers.trace_generation.load(Ordering::Acquire)
                            != observers.expected_trace_generation
                        || observers.debugger_attached.load(Ordering::Acquire)
                    {
                        return false;
                    }
                    let kind = match return_kinds {
                        Some(kinds) => kinds.get(next as usize).copied().flatten(),
                        None => plan.entry_kind(next),
                    };
                    if kind
                        != Some(dreamvm_native_statepoint::TransactionSiteKind::Frontier(
                            Frontier::GetTupleElement,
                        ))
                    {
                        return false;
                    }
                    let initialized = match return_path {
                        Some(path) => path.source_initialization(plan, next),
                        None => plan
                            .sites()
                            .get(next as usize)
                            .and_then(|site| site.initialized),
                    };
                    initialized.is_some_and(|initialized| {
                        Dispatcher::transaction_source_shape_matches(
                            process,
                            current_module,
                            plan,
                            next,
                            next_ip,
                            initialized,
                        )
                    })
                },
            );
            match walked {
                adjacent_tuple_projection::ProjectionWalk::Declined => {}
                adjacent_tuple_projection::ProjectionWalk::Continue {
                    ip: next_ip,
                    steps: next_steps,
                } => {
                    self.dispatcher.process.ip = next_ip;
                    self.dispatcher.process.fcalls = fcalls;
                    self.dispatcher.slot_steps = next_steps;
                    let next = ordinal
                        .checked_add(
                            u32::try_from(next_ip - start_ip)
                                .map_err(|_| NativeLocalCallEntryRefusal::Publication)?,
                        )
                        .ok_or(NativeLocalCallEntryRefusal::Publication)?;
                    self.ordinal = next;
                    if next != terminal || !self.source_qualifies(next) {
                        #[cfg(feature = "test-observability")]
                        adjacent_projection_observation::handoff(next_ip, next_steps, fcalls);
                        return Ok((ResultCode::Handoff, next));
                    }
                    return Ok((ResultCode::Completed, next));
                }
                adjacent_tuple_projection::ProjectionWalk::Action {
                    ip: next_ip,
                    steps: next_steps,
                    action,
                } => {
                    self.dispatcher.slot_steps = next_steps;
                    ip = next_ip;
                    let next = ordinal
                        .checked_add(
                            u32::try_from(next_ip - start_ip)
                                .map_err(|_| NativeLocalCallEntryRefusal::Publication)?,
                        )
                        .ok_or(NativeLocalCallEntryRefusal::Publication)?;
                    self.ordinal = next;
                    match self.dispatcher.settle_successful_instruction_action(
                        action,
                        &mut ip,
                        &mut fcalls,
                    ) {
                        Ok(_) => return Ok((ResultCode::Handoff, next)),
                        Err(error) => {
                            self.escape = Some(error);
                            return Ok((ResultCode::Pending, next));
                        }
                    }
                }
                adjacent_tuple_projection::ProjectionWalk::Error {
                    ip: failed,
                    steps: failed_steps,
                    error,
                } => {
                    self.dispatcher.slot_steps = failed_steps;
                    let failed_ordinal = ordinal
                        .checked_add(
                            u32::try_from(failed - start_ip)
                                .map_err(|_| NativeLocalCallEntryRefusal::Publication)?,
                        )
                        .ok_or(NativeLocalCallEntryRefusal::Publication)?;
                    self.ordinal = failed_ordinal;
                    let outcome = self.dispatcher.finish_original_instruction(
                        Err(DispatchStop::Error(error)),
                        owner,
                        failed,
                        fcalls,
                        before,
                        cost,
                        failed_steps,
                        false,
                        false,
                        false,
                        None,
                    );
                    match outcome {
                        Ok(DispatchInstructionOutcome::Continue {
                            ip: next_ip,
                            fcalls: next_fcalls,
                        }) => {
                            self.dispatcher.process.ip = next_ip;
                            self.dispatcher.process.fcalls = next_fcalls;
                            return Ok((ResultCode::Handoff, failed_ordinal));
                        }
                        Ok(DispatchInstructionOutcome::Finished(_)) => {
                            self.terminal = true;
                            return Ok((ResultCode::Terminal, failed_ordinal));
                        }
                        Err(error) => {
                            self.escape = Some(error);
                            return Ok((ResultCode::Pending, failed_ordinal));
                        }
                    }
                }
            }
        }
        let result = operation.invoke(
            self.dispatcher,
            instruction,
            owner,
            &mut ip,
            &mut fcalls,
            before,
        )?;
        if matches!(
            instruction,
            Instruction::Call { .. }
                | Instruction::CallExt { .. }
                | Instruction::CallFun { .. }
                | Instruction::CallFun2 { .. }
        ) && let Some(return_ip) = site.source.offset.index().checked_add(1)
            && let Some(frame) = self.dispatcher.process.call_stack.get_mut(caller_depth)
            && frame.return_ip == return_ip
            && frame.native_caller.is_none()
        {
            frame.transaction_caller = true;
        }
        self.dispatcher.slot_steps = steps;
        let outcome = self.dispatcher.finish_original_instruction(
            result, owner, ip, fcalls, before, cost, steps, false, false, false, None,
        );
        match outcome {
            Ok(DispatchInstructionOutcome::Continue {
                ip: next_ip,
                fcalls: next_fcalls,
            }) => {
                #[cfg(feature = "test-observability")]
                if REFERENCE_PLAN.get() == Some(*self.plan.fingerprint())
                    && matches!(instruction, Instruction::IsReference { .. })
                {
                    REFERENCE_COMPLETIONS.set(REFERENCE_COMPLETIONS.get().saturating_add(1));
                }
                #[cfg(feature = "test-observability")]
                if RETURN_CATCH_PLAN.get() == Some(*self.plan.fingerprint())
                    && self.source_kind(ordinal)
                        == Some(dreamvm_native_statepoint::TransactionSiteKind::ConditionalCatchEnd)
                    && let Some(path) = self.return_path
                {
                    let (call, landing) = path.endpoints();
                    RETURN_CATCH_COMPLETION.set(Some((call, landing, ordinal)));
                }
                self.dispatcher.process.ip = next_ip;
                self.dispatcher.process.fcalls = next_fcalls;
                if self.dispatcher.transaction_entry_hint.is_some() {
                    return Ok((ResultCode::Handoff, ordinal));
                }
                if !owner.same_owner(self.dispatcher.cur_module.owner()) {
                    return Ok((ResultCode::Handoff, ordinal));
                }
                let next = self.plan.successors(ordinal).find_map(|successor| {
                    successor.ordinal.filter(|next| {
                        self.plan
                            .sites()
                            .get(*next as usize)
                            .is_some_and(|site| site.source.offset.index() == next_ip)
                    })
                });
                let Some(next) = next else {
                    return Ok((ResultCode::Handoff, ordinal));
                };
                self.ordinal = next;
                #[cfg(feature = "test-observability")]
                if refuse_transaction_successor(self.plan.sites()[next as usize].source) {
                    return Ok((ResultCode::Handoff, next));
                }
                if !self.source_qualifies(next) {
                    return Ok((ResultCode::Handoff, next));
                }
                Ok((ResultCode::Completed, next))
            }
            Ok(DispatchInstructionOutcome::Finished(_)) => {
                self.dispatcher.transaction_entry_hint = None;
                self.terminal = true;
                Ok((ResultCode::Terminal, ordinal))
            }
            Err(error) => {
                self.dispatcher.transaction_entry_hint = None;
                self.escape = Some(error);
                Ok((ResultCode::Pending, ordinal))
            }
        }
    }

    /// Withdraw the original pending result while ending this lexical scope.
    #[doc(hidden)]
    pub fn into_output(
        self,
    ) -> (
        Option<NativeTransactionOutput>,
        Option<Box<dyn core::any::Any + Send>>,
    ) {
        let output = if self.terminal {
            Some(NativeTransactionOutput::Finished)
        } else {
            self.escape.map(NativeTransactionOutput::Pending)
        };
        (output, self.panic)
    }
}

impl Dispatcher<'_, '_, '_> {
    /// Check the source-relative shape against the current canonical frame.
    /// An unprovable frame or handler keeps the original bytecode source.
    fn transaction_source_shape_matches(
        process: &ProcessImpl,
        current_module: &ActiveExecutionModule,
        plan: &dreamvm_native_statepoint::TransactionPlan,
        ordinal: u32,
        ip: usize,
        initialized: dreamvm_native_statepoint::InitializedIntegerWords,
    ) -> bool {
        use dreamvm_ir::FrameState;

        let Some(site) = plan.sites().get(ordinal as usize) else {
            return false;
        };
        let Some(state) = site.state else {
            return false;
        };
        if site.source.offset.index() != ip
            || site.source.function.module != current_module.semantic_identity()
            || site.source.function != plan.execution().source
            || process.catch_stack.len() != process.module_catch_stack.len()
        {
            return false;
        }

        let base = match process.call_stack.last() {
            Some(frame)
                if frame.return_ip == APPLY_FUN_RETURN_SENTINEL
                    || frame.return_ip == TAIL_TRACE_RETURN_SENTINEL =>
            {
                return false;
            }
            Some(frame) => frame.caller_y_top,
            None => 0,
        };
        let frame_words = match state.frame {
            FrameState::NoFrame => 0,
            FrameState::Open { slots } => usize::from(slots),
        };
        if base.checked_add(frame_words) != Some(process.y_top) {
            return false;
        }

        let (required_x, required_y) = initialized.required_register_extents();
        if required_x > process.x_regs.len() || required_y > frame_words {
            return false;
        }

        let depth = process.call_stack.len();
        let local_handler = process
            .catch_stack
            .last()
            .zip(process.module_catch_stack.last())
            .filter(|(frame, _)| frame.stack_depth as usize == depth);
        match (state.active_handler, local_handler) {
            (None, None) => true,
            (Some(expected), Some((frame, owner))) => {
                let saved_slot =
                    (frame.y_stack_depth as usize).checked_sub(1 + usize::from(owner.y_register));
                let current_slot = process.y_top.checked_sub(1 + usize::from(expected.tag));
                let restored_words = match expected.restore_frame {
                    FrameState::NoFrame => 0,
                    FrameState::Open { slots } => usize::from(slots),
                };
                owner.same_owner(current_module.owner())
                    && saved_slot.is_some()
                    && saved_slot == current_slot
                    && base.checked_add(restored_words) == Some(frame.y_stack_depth as usize)
                    && current_module
                        .label_offsets
                        .get(&Label(frame.label))
                        .copied()
                        == Some(expected.target.index())
            }
            _ => false,
        }
    }
}

type OperationFn =
    for<'a, 'b, 'c> fn(
        &mut Dispatcher<'a, 'b, 'c>,
        &Instruction,
        &ExecutionModuleDispatchBorrow,
        &mut usize,
        &mut i32,
        i32,
    ) -> Result<Result<(), DispatchStop>, NativeLocalCallEntryRefusal>;

/// Original invocation observer values used between adjacent fields.
#[doc(hidden)]
pub struct NativeTransactionObservers<'a> {
    /// The live trace-generation authority for this invocation.
    pub trace_generation: &'a std::sync::atomic::AtomicU64,
    /// The generation captured at invocation admission.
    pub expected_trace_generation: u64,
    /// The live debugger attachment gate.
    pub debugger_attached: &'a std::sync::atomic::AtomicBool,
}

/// One original primitive selected while binding a transaction source.
#[doc(hidden)]
#[derive(Clone, Copy)]
pub struct NativeTransactionOperation {
    frontier: Frontier,
    run: OperationFn,
}

impl NativeTransactionOperation {
    fn invoke(
        self,
        dispatcher: &mut Dispatcher<'_, '_, '_>,
        instruction: &Instruction,
        module: &ExecutionModuleDispatchBorrow,
        ip: &mut usize,
        fcalls: &mut i32,
        before: i32,
    ) -> Result<Result<(), DispatchStop>, NativeLocalCallEntryRefusal> {
        (self.run)(dispatcher, instruction, module, ip, fcalls, before)
    }
}

// Each invocation validates only its already-selected variant. The full
// frontier match occurs once during binding, before native execution.
macro_rules! transaction_operations {
    ($( $frontier:ident, $name:ident, $pattern:pat =>
       |$dispatcher:ident, $module:ident, $ip:ident, $fcalls:ident, $before:ident| $body:expr; )*) => {
        $(
            #[allow(unused_variables, clippy::result_large_err, reason = "canonical operations retain their move-only errors")]
            fn $name(
                $dispatcher: &mut Dispatcher<'_, '_, '_>, instruction: &Instruction,
                $module: &ExecutionModuleDispatchBorrow, $ip: &mut usize,
                $fcalls: &mut i32, $before: i32,
            ) -> Result<Result<(), DispatchStop>, NativeLocalCallEntryRefusal> {
                let $pattern = instruction else {
                    return Err(NativeLocalCallEntryRefusal::Publication);
                };
                Ok($body)
            }
        )*

        /// Bind one source to its exact canonical primitive before entry.
        #[doc(hidden)]
        #[allow(unused_variables)]
        pub fn bind_native_transaction_operation(
            frontier: Frontier, instruction: &Instruction,
        ) -> Option<NativeTransactionOperation> {
            let run: OperationFn = match (frontier, instruction) {
                $((Frontier::$frontier, $pattern) => $name,)*
                _ => return None,
            };
            Some(NativeTransactionOperation { frontier, run })
        }
    }
}

transaction_operations! {
    Bif2, transaction_bif2, Instruction::Bif2 { fail, bif, a, b, dst } => |dispatcher, module, ip, fcalls, before| {
        dispatcher.with_canonical_dispatch(ip, fcalls, |s| s.op_bif2(fail, bif, a, b, dst, module))
    };
    GcBif2, transaction_gc_bif2, Instruction::GcBif2 { fail, live, bif, a, b, dst } => |dispatcher, module, ip, fcalls, before| {
        dispatcher.with_canonical_dispatch(ip, fcalls, |s| s.op_gc_bif2(fail, live, bif, a, b, dst, module))
    };
    Label, transaction_label, Instruction::Label { .. } => |dispatcher, module, ip, fcalls, before| {
        dispatcher.op_label_local(module, ip, fcalls)
    };
    Line, transaction_line, Instruction::Line { .. } => |dispatcher, module, ip, fcalls, before| {
        dispatcher.op_line_marker(module, ip)
    };
    DebugLine, transaction_debug_line, Instruction::DebugLine { live, .. } => |dispatcher, module, ip, fcalls, before| {
        dispatcher.with_canonical_dispatch(ip, fcalls, |s| s.op_debug_line(module, *live))
    };
    Allocate, transaction_allocate, Instruction::Allocate { stack_need, live } => |dispatcher, module, ip, fcalls, before| {
                dispatcher.op_allocate_local(stack_need, live, ip)
            };
    AllocateHeap, transaction_allocate_heap, Instruction::AllocateHeap {
                    stack_need,
                    heap_need,
                    live,
                } => |dispatcher, module, ip, fcalls, before| dispatcher.op_allocate_heap_local(stack_need, heap_need, live, ip);
    Deallocate, transaction_deallocate, Instruction::Deallocate { n } => |dispatcher, module, ip, fcalls, before| {
                dispatcher.op_deallocate_local(n, module, ip)
            };
    TestHeap, transaction_test_heap, Instruction::TestHeap { heap_need, live } => |dispatcher, module, ip, fcalls, before| {
                dispatcher.op_test_heap_local(heap_need, live, ip)
            };
    IsEqExact, transaction_is_eq_exact, Instruction::IsEqExact { fail, a, b } => |dispatcher, module, ip, fcalls, before| {
                dispatcher.op_is_eq_exact_local(fail, a, b, module, ip, fcalls)
            };
    IsNeExact, transaction_is_ne_exact, Instruction::IsNeExact { fail, a, b } => |dispatcher, module, ip, fcalls, before| {
                dispatcher.op_is_ne_exact_local(fail, a, b, module, ip, fcalls)
            };
    IsGe, transaction_is_ge, Instruction::IsGe { fail, a, b } => |dispatcher, module, ip, fcalls, before| {
                dispatcher.op_is_ge_local(fail, a, b, module, ip, fcalls)
            };
    IsLt, transaction_is_lt, Instruction::IsLt { fail, a, b } => |dispatcher, module, ip, fcalls, before| {
                dispatcher.op_is_lt_local(fail, a, b, module, ip, fcalls)
            };
    IsInteger, transaction_is_integer, Instruction::IsInteger { fail, src } => |dispatcher, module, ip, fcalls, before| {
                dispatcher.op_is_integer_local(fail, src, module, ip)
            };
    IsNil, transaction_is_nil, Instruction::IsNil { fail, src } => |dispatcher, module, ip, fcalls, before| {
                dispatcher.op_is_nil_local(fail, src, module, ip)
            };
    IsNonemptyList, transaction_is_nonempty_list, Instruction::IsNonemptyList { fail, src } => |dispatcher, module, ip, fcalls, before| {
                dispatcher.op_is_nonempty_list_local(fail, src, module, ip)
            };
    CallExt, transaction_call_ext, Instruction::CallExt { arity, dest } => |dispatcher, module, ip, fcalls, before| {
                dispatcher.op_call_ext_local(arity, dest, module, ip, fcalls)
            };
    Return, transaction_return, Instruction::Return => |dispatcher, module, ip, fcalls, before| {
                dispatcher.with_canonical_dispatch(ip, fcalls, |s| s.op_return())
            };
    Call, transaction_call, Instruction::Call { arity, label } => |dispatcher, module, ip, fcalls, before| {
                dispatcher.with_canonical_dispatch(ip, fcalls, |s| s.op_call(arity, label, module))
            };
    CallOnly, transaction_call_only, Instruction::CallOnly { arity, label } => |dispatcher, module, ip, fcalls, before| {
                dispatcher.with_canonical_dispatch(ip, fcalls, |s| s.op_call_only(arity, label, module))
            };
    CallExtOnly, transaction_call_ext_only, Instruction::CallExtOnly { arity, dest } => |dispatcher, module, ip, fcalls, before| dispatcher
                .with_canonical_dispatch(ip, fcalls, |s| s.op_call_ext_only(arity, dest, module));
    IsAtom, transaction_is_atom, Instruction::IsAtom { fail, src } => |dispatcher, module, ip, fcalls, before| {
                dispatcher.with_canonical_dispatch(ip, fcalls, |s| s.op_is_atom(fail, src, module))
            };
    IsPid, transaction_is_pid, Instruction::IsPid { fail, src } => |dispatcher, module, ip, fcalls, before| {
                dispatcher.with_canonical_dispatch(ip, fcalls, |s| s.op_is_pid(fail, src, module))
            };
    IsReference, transaction_is_reference, Instruction::IsReference { fail, src } => |dispatcher, module, ip, fcalls, before| {
                dispatcher.with_canonical_dispatch(ip, fcalls, |s| s.op_is_reference(fail, src, module))
            };
    IsTuple, transaction_is_tuple, Instruction::IsTuple { fail, src } => |dispatcher, module, ip, fcalls, before| {
                dispatcher.with_canonical_dispatch(ip, fcalls, |s| s.op_is_tuple(fail, src, module))
            };
    IsTaggedTuple, transaction_is_tagged_tuple, Instruction::IsTaggedTuple {
                    fail,
                    src,
                    arity,
                    tag,
                } => |dispatcher, module, ip, fcalls, before| dispatcher.with_canonical_dispatch(ip, fcalls, |s| {
                s.op_is_tagged_tuple(fail, src, arity, tag, module)
            });
    TestArity, transaction_test_arity, Instruction::TestArity { fail, src, arity } => |dispatcher, module, ip, fcalls, before| dispatcher
                .with_canonical_dispatch(ip, fcalls, |s| s.op_test_arity(fail, src, arity, module));
    GetList, transaction_get_list, Instruction::GetList { src, hd, tl } => |dispatcher, module, ip, fcalls, before| {
                dispatcher.with_canonical_dispatch(ip, fcalls, |s| s.op_get_list(src, hd, tl, module))
            };
    GetTl, transaction_get_tl, Instruction::GetTl { src, dst } => |dispatcher, module, ip, fcalls, before| {
                dispatcher.with_canonical_dispatch(ip, fcalls, |s| s.op_get_tl(src, dst, module))
            };
    GetTupleElement, transaction_get_tuple_element, Instruction::GetTupleElement { src, index, dst } => |dispatcher, module, ip, fcalls, before| dispatcher
                .with_canonical_dispatch(ip, fcalls, |s| {
                    s.op_get_tuple_element(src, index, dst, module)
                });
    SelectVal, transaction_select_val, Instruction::SelectVal { src, fail, cases } => |dispatcher, module, ip, fcalls, before| dispatcher
                .with_canonical_dispatch(ip, fcalls, |s| s.op_select_val(src, fail, cases, module));
    SelectTupleArity, transaction_select_tuple_arity, Instruction::SelectTupleArity { src, fail, cases } => |dispatcher, module, ip, fcalls, before| {
                dispatcher.with_canonical_dispatch(ip, fcalls, |s| {
                    s.op_select_tuple_arity(src, fail, cases, module)
                })
            };
    PutList, transaction_put_list, Instruction::PutList { head, tail, dst } => |dispatcher, module, ip, fcalls, before| dispatcher
                .with_canonical_dispatch(ip, fcalls, |s| {
                    s.op_put_list(head, tail, dst, module, before)
                });
    PutTuple, transaction_put_tuple, Instruction::PutTuple { dst, elements } => |dispatcher, module, ip, fcalls, before| dispatcher
                .with_canonical_dispatch(ip, fcalls, |s| {
                    s.op_put_tuple(dst, elements, module, before)
                });
    Trim, transaction_trim, Instruction::Trim { words, .. } => |dispatcher, module, ip, fcalls, before| {
                dispatcher.with_canonical_dispatch(ip, fcalls, |s| s.op_trim(words, module))
            };
    Send, transaction_send, Instruction::Send => |dispatcher, module, ip, fcalls, before| {
                dispatcher.with_canonical_dispatch(ip, fcalls, |s| s.op_send(module))
            };
    LoopRec, transaction_loop_rec, Instruction::LoopRec { fail, dst } => |dispatcher, module, ip, fcalls, before| {
                dispatcher.with_canonical_dispatch(ip, fcalls, |s| s.op_loop_rec(fail, dst, module))
            };
    LoopRecEnd, transaction_loop_rec_end, Instruction::LoopRecEnd { start } => |dispatcher, module, ip, fcalls, before| {
                dispatcher.with_canonical_dispatch(ip, fcalls, |s| s.op_loop_rec_end(start, module))
            };
    RemoveMessage, transaction_remove_message, Instruction::RemoveMessage => |dispatcher, module, ip, fcalls, before| {
                dispatcher.with_canonical_dispatch(ip, fcalls, |s| s.op_remove_message(module))
            };
    Wait, transaction_wait, Instruction::Wait { start } => |dispatcher, module, ip, fcalls, before| {
                dispatcher.with_canonical_dispatch(ip, fcalls, |s| s.op_wait(start, module))
            };
    WaitTimeout, transaction_wait_timeout, Instruction::WaitTimeout { start, timeout } => |dispatcher, module, ip, fcalls, before| dispatcher
                .with_canonical_dispatch(ip, fcalls, |s| s.op_wait_timeout(start, timeout, module));
    Timeout, transaction_timeout, Instruction::Timeout => |dispatcher, module, ip, fcalls, before| {
                dispatcher.with_canonical_dispatch(ip, fcalls, |s| s.op_timeout(module))
            };
    Catch, transaction_catch, Instruction::Catch { y, fail } => |dispatcher, module, ip, fcalls, before| {
                dispatcher.with_canonical_dispatch(ip, fcalls, |s| s.op_catch(y, fail, module))
            };
    CatchEnd, transaction_catch_end, Instruction::CatchEnd { y } => |dispatcher, module, ip, fcalls, before| {
                dispatcher.with_canonical_dispatch(ip, fcalls, |s| s.op_catch_end(y, module))
            };
    Try, transaction_try, Instruction::Try { y, fail } => |dispatcher, module, ip, fcalls, before| {
                dispatcher.with_canonical_dispatch(ip, fcalls, |s| s.op_try(y, fail, module))
            };
    TryCase, transaction_try_case, Instruction::TryCase { y } => |dispatcher, module, ip, fcalls, before| {
                dispatcher.with_canonical_dispatch(ip, fcalls, |s| s.op_try_case(y, module))
            };
    TryEnd, transaction_try_end, Instruction::TryEnd { y } => |dispatcher, module, ip, fcalls, before| {
                dispatcher.with_canonical_dispatch(ip, fcalls, |s| s.op_try_end(y, module))
            };
    RecvMarkerReserve, transaction_recv_marker_reserve, Instruction::RecvMarkerReserve { dst } => |dispatcher, module, ip, fcalls, before| {
                dispatcher.with_canonical_dispatch(ip, fcalls, |s| s.op_recv_marker_reserve(dst, module))
            };
    RecvMarkerBind, transaction_recv_marker_bind, Instruction::RecvMarkerBind { marker, reference } => |dispatcher, module, ip, fcalls, before| dispatcher
                .with_canonical_dispatch(ip, fcalls, |s| {
                    s.op_recv_marker_bind(marker, reference, module)
                });
    RecvMarkerClear, transaction_recv_marker_clear, Instruction::RecvMarkerClear { reference } => |dispatcher, module, ip, fcalls, before| dispatcher
                .with_canonical_dispatch(ip, fcalls, |s| s.op_recv_marker_clear(reference, module));
    RecvMarkerUse, transaction_recv_marker_use, Instruction::RecvMarkerUse { reference } => |dispatcher, module, ip, fcalls, before| dispatcher
                .with_canonical_dispatch(ip, fcalls, |s| s.op_recv_marker_use(reference, module));
    CallFun, transaction_call_fun, Instruction::CallFun { arity } => |dispatcher, module, ip, fcalls, before| {
                dispatcher.with_canonical_dispatch(ip, fcalls, |s| s.op_call_fun(arity, module))
            };
    CallFun2, transaction_call_fun2, Instruction::CallFun2 { arity, fun_reg } => |dispatcher, module, ip, fcalls, before| {
                dispatcher.with_canonical_dispatch(ip, fcalls, |s| s.op_call_fun2(arity, fun_reg, module))
            };
    CallFunLast, transaction_call_fun_last, Instruction::CallFunLast { arity, dealloc } => |dispatcher, module, ip, fcalls, before| dispatcher
                .with_canonical_dispatch(ip, fcalls, |s| {
                    s.op_call_fun_last(arity, dealloc, module)
                });
    CallFun2Last, transaction_call_fun2_last, Instruction::CallFun2Last {
                    arity,
                    fun_reg,
                    dealloc,
                } => |dispatcher, module, ip, fcalls, before| dispatcher.with_canonical_dispatch(ip, fcalls, |s| {
                s.op_call_fun2_last(arity, fun_reg, dealloc, module)
            });
    LiteralMove, transaction_literal_move, Instruction::Move { src, dst } => |dispatcher, module, ip, fcalls, before| {
                dispatcher.op_move_local(src, dst, module, ip)
            };
    Bif0, transaction_bif0, Instruction::Bif0 { dest, dst } => |dispatcher, module, ip, fcalls, before| {
                dispatcher.with_canonical_dispatch(ip, fcalls, |s| s.op_bif0(dest, dst, module))
            };
    Bif1, transaction_bif1, Instruction::Bif1 { fail, bif, a, dst } => |dispatcher, module, ip, fcalls, before| {
                dispatcher.with_canonical_dispatch(ip, fcalls, |s| s.op_bif1(fail, bif, a, dst, module))
            };
    GcBif1, transaction_gc_bif1, Instruction::GcBif1 {
                    fail,
                    live,
                    bif,
                    a,
                    dst,
                } => |dispatcher, module, ip, fcalls, before| dispatcher.with_canonical_dispatch(ip, fcalls, |s| {
                s.op_gc_bif1(fail, live, bif, a, dst, module)
            });
    GcBif3, transaction_gc_bif3, Instruction::GcBif3 {
                    fail,
                    live,
                    bif,
                    a,
                    b,
                    c,
                    dst,
                } => |dispatcher, module, ip, fcalls, before| dispatcher.with_canonical_dispatch(ip, fcalls, |s| {
                s.op_gc_bif3(fail, live, bif, a, b, c, dst, module)
            });
    MakeFun3, transaction_make_fun3, Instruction::MakeFun3(args) => |dispatcher, module, ip, fcalls, before| {
                dispatcher.with_canonical_dispatch(ip, fcalls, |s| {
                    s.op_make_fun3(
                        &args.module,
                        &args.function,
                        &args.arity,
                        &args.fun_label,
                        &args.num_free,
                        &args.dst,
                        &args.env,
                        &args.index,
                        &args.old_index,
                        &args.old_uniq,
                        module,
                    )
                })
            };
    Badmatch, transaction_badmatch, Instruction::Badmatch { src } => |dispatcher, module, ip, fcalls, before| {
                dispatcher.with_canonical_dispatch(ip, fcalls, |s| s.op_badmatch(src, module))
            };
    CaseEnd, transaction_case_end, Instruction::CaseEnd { src } => |dispatcher, module, ip, fcalls, before| {
                dispatcher.with_canonical_dispatch(ip, fcalls, |s| s.op_case_end(src, module))
            };
    BuildStacktrace, transaction_build_stacktrace, Instruction::BuildStacktrace => |dispatcher, module, ip, fcalls, before| {
                dispatcher.with_canonical_dispatch(ip, fcalls, |s| s.op_build_stacktrace(module))
            };
    Raise, transaction_raise, Instruction::Raise { trace, reason } => |dispatcher, module, ip, fcalls, before| {
                dispatcher.with_canonical_dispatch(ip, fcalls, |s| s.op_raise(trace, reason, module))
            };
}
