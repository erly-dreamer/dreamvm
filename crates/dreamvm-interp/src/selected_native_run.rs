//! Lexical ownership for one canonical-state native run.
//!
//! The Dispatcher never remains borrowed across a generated call. Each narrow
//! helper takes the one capability and restores it, including during unwind.

use super::*;

impl Dispatcher<'_, '_, '_> {
    fn reconcile_canonical_run_transition(&mut self, result: &Result<DispatchStep, InterpError>) {
        self.retire_paid_call_source_after_transition();
        self.process.retire_uncommitted_native_external_caller(
            self.cur_module.0.as_ref(),
            matches!(
                result,
                Err(
                    InterpError::ResidentExceptionMaterializationRequested { .. }
                        | InterpError::ResidentExceptionUnwindRequested { .. }
                )
            ),
        );
    }
}

#[cfg(feature = "test-observability")]
thread_local! {
    static RUN_LEAF_REFUSAL: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
}

/// Read the last narrow run-leaf refusal for a focused runtime control.
#[cfg(feature = "test-observability")]
#[doc(hidden)]
pub fn test_canonical_run_leaf_refusal() -> u8 {
    RUN_LEAF_REFUSAL.get()
}

/// The original terminal retained until the lexical Dispatcher loan ends.
#[doc(hidden)]
#[allow(
    clippy::large_enum_variant,
    reason = "the original pending request leaves the lender without allocation"
)]
pub enum NativeCanonicalRunOutput {
    /// The process reached its ordinary terminal boundary.
    Finished,
    /// The original scheduler or interpreter owner must settle this effect.
    Pending(InterpError),
}

/// Scalar source and budget receipts exchanged with verified generated code.
#[derive(Clone, Copy, Debug)]
#[doc(hidden)]
pub struct NativeCanonicalRunReceipt {
    /// Original function source ordinal.
    pub source_ordinal: u32,
    /// Original module instruction coordinate.
    pub source_ip: u32,
    /// Canonical debit phase, zero before an unpaid source.
    pub paid_phase: u32,
    /// Original signed remaining reduction budget.
    pub reductions: i32,
    /// Original dispatched source count in the current slot.
    pub instruction_steps: u32,
}

/// The unique Dispatcher capability for one synchronous native run.
///
/// This carries no term bank, return stack, heap root or persistent owner.
/// A machine child receives this same capability, but never a live Rust borrow.
#[doc(hidden)]
pub struct NativeCanonicalRunScope<'scope, 'dispatch, 'ctx, 'heap> {
    dispatcher: Option<&'scope mut Dispatcher<'dispatch, 'ctx, 'heap>>,
    epoch: &'scope std::sync::atomic::AtomicU64,
    expected_epoch: u64,
    output: Option<NativeCanonicalRunOutput>,
    panic: Option<Box<dyn core::any::Any + Send>>,
}

struct DispatcherLoan<'loan, 'scope, 'dispatch, 'ctx, 'heap> {
    seat: &'loan mut Option<&'scope mut Dispatcher<'dispatch, 'ctx, 'heap>>,
    dispatcher: Option<&'scope mut Dispatcher<'dispatch, 'ctx, 'heap>>,
}

impl<'loan, 'scope, 'dispatch, 'ctx, 'heap> DispatcherLoan<'loan, 'scope, 'dispatch, 'ctx, 'heap> {
    fn take(
        seat: &'loan mut Option<&'scope mut Dispatcher<'dispatch, 'ctx, 'heap>>,
    ) -> Option<Self> {
        let dispatcher = seat.take()?;
        Some(Self {
            seat,
            dispatcher: Some(dispatcher),
        })
    }

    fn dispatcher(&mut self) -> &mut Dispatcher<'dispatch, 'ctx, 'heap> {
        self.dispatcher
            .as_deref_mut()
            .expect("the unique run loan retains its Dispatcher")
    }
}

impl Drop for DispatcherLoan<'_, '_, '_, '_, '_> {
    fn drop(&mut self) {
        let dispatcher = self.dispatcher.take().expect("the run loan returns once");
        assert!(
            self.seat.replace(dispatcher).is_none(),
            "the run Dispatcher seat remains vacant"
        );
    }
}

impl<'scope, 'dispatch, 'ctx, 'heap> NativeCanonicalRunScope<'scope, 'dispatch, 'ctx, 'heap> {
    /// Borrow the current Dispatcher for one synchronous selected run.
    #[doc(hidden)]
    pub fn new(
        dispatcher: &'scope mut Dispatcher<'dispatch, 'ctx, 'heap>,
        plan: &dreamvm_native_statepoint::TransactionPlan,
        ordinal: u32,
        identity_runtime_owner: Option<&dreamvm_term::VmIdentityRuntimeOwner>,
        epoch: &'scope std::sync::atomic::AtomicU64,
        expected_epoch: u64,
    ) -> Result<Self, NativeLocalCallEntryRefusal> {
        use std::sync::atomic::Ordering;
        let source = plan.sites().get(ordinal as usize);
        if source.is_none_or(|site| {
            plan.entry_kind(ordinal).is_none()
                || site.initialized.is_none_or(|initialized| {
                    !dispatcher.transaction_source_shape_matches(
                        plan,
                        ordinal,
                        dispatcher.process.ip,
                        initialized,
                    )
                })
        }) || !core::ptr::eq(epoch, dispatcher.process.code_load_epoch().as_atomic())
            || epoch.load(Ordering::Acquire) != expected_epoch
            || dispatcher.process.gates.bits() != 0
            || dispatcher.process.native_local_call.active.is_some()
            || dispatcher.proc_ctx.as_deref().is_none_or(|context| {
                let domain = context.services.identity_domain();
                context.term_context.is_none()
                    || context.lexical_semantics.is_none()
                    || !context.resident_ops.identity_domain().same_vm(domain)
                    || !dispatcher
                        .cur_module
                        .activated_module()
                        .belongs_to_vm(domain)
                    || context.current_process.as_ref().is_none_or(|current| {
                        current.pid != &dispatcher.process.pid
                            || !identity_runtime_owner.map_or_else(
                                || current.key.matches(domain, &dispatcher.process.pid),
                                |owner| owner.belongs_to_vm(domain),
                            )
                    })
            })
        {
            return Err(NativeLocalCallEntryRefusal::Stale);
        }
        Ok(Self {
            dispatcher: Some(dispatcher),
            epoch,
            expected_epoch,
            output: None,
            panic: None,
        })
    }

    fn with_dispatcher<R>(
        &mut self,
        operation: impl FnOnce(&mut Dispatcher<'dispatch, 'ctx, 'heap>) -> R,
    ) -> Option<R> {
        if self.output.is_some() || self.panic.is_some() {
            return None;
        }
        let mut loan = DispatcherLoan::take(&mut self.dispatcher)?;
        Some(operation(loan.dispatcher()))
    }

    /// Publish the verified unpaid source after every generated frame unwinds.
    /// The invocation separately qualifies the active code view and callable
    /// binding against the current child before calling this method.
    #[doc(hidden)]
    pub fn publish_before_source(&mut self, receipt: NativeCanonicalRunReceipt) -> bool {
        self.with_dispatcher(|dispatcher| {
            if receipt.paid_phase != 0
                || receipt.reductions != dispatcher.process.fcalls
                || receipt.instruction_steps < dispatcher.slot_steps
                || (dispatcher.preemptible
                    && LatencyPolicy::ALLOW_PREEMPTION
                    && receipt.instruction_steps >= SLOT_STEP_CAP)
            {
                return false;
            }
            dispatcher.process.ip = receipt.source_ip as usize;
            dispatcher.slot_steps = receipt.instruction_steps;
            true
        })
        .unwrap_or(false)
    }

    /// Borrow the existing epoch authority for this lexical invocation.
    #[doc(hidden)]
    pub fn code_epoch(&self) -> &'scope std::sync::atomic::AtomicU64 {
        self.epoch
    }

    /// Observe the original budget and scheduler policy without copying roots.
    #[doc(hidden)]
    pub fn slot_observations(&mut self) -> Option<(i32, u32, bool, bool, u32)> {
        self.with_dispatcher(|dispatcher| {
            (
                dispatcher.process.fcalls,
                dispatcher.slot_steps,
                dispatcher.preemptible,
                dreamvm_gc::young_alloc_pressure(),
                SLOT_STEP_CAP,
            )
        })
    }

    /// Borrow the original trace and debugger observation authorities.
    #[doc(hidden)]
    pub fn trace_observations(
        &mut self,
    ) -> Option<(
        *const std::sync::atomic::AtomicU64,
        u64,
        *const std::sync::atomic::AtomicBool,
    )> {
        use std::sync::atomic::Ordering;
        self.with_dispatcher(|dispatcher| {
            let vm = dispatcher.proc_ctx.as_deref()?.vm_registries?;
            let generation = &vm.selected_trace_pattern_generation;
            Some((
                generation as *const _,
                generation.load(Ordering::Acquire),
                vm.debugger_attachment_gate_ptr(),
            ))
        })
        .flatten()
    }

    /// Borrow the exact current callable and code service for a local target.
    /// The callback may retain only its own admitted binding, never this loan.
    #[doc(hidden)]
    pub fn with_local_call_target<R>(
        &mut self,
        receipt: NativeCanonicalRunReceipt,
        label: u32,
        arity: u32,
        callback: impl FnOnce(
            &CallableGenerationLease,
            &mut dreamvm_code_server::CodeServer,
            &dreamvm_bif_erlang::BifTable,
            usize,
            u32,
            usize,
        ) -> R,
    ) -> Option<R> {
        if !self.publish_before_source(receipt) {
            return None;
        }
        self.with_dispatcher(|dispatcher| {
            let target = resolve_label(&dispatcher.cur_module, Label(label)).ok()?;
            if dispatcher
                .cur_module
                .function_at_ip(target)
                .is_none_or(|function| function.arity != arity)
            {
                return None;
            }
            let ExecutionModuleOwnerKind::Callable(callable) =
                &dispatcher.cur_module.owner().record.kind
            else {
                return None;
            };
            let context = dispatcher.proc_ctx.as_deref_mut()?;
            let server = context.code_server?;
            let mut server = server
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            Some(callback(
                callable,
                &mut server,
                dispatcher.bif_table,
                target,
                arity,
                dispatcher.process.call_stack.len(),
            ))
        })
        .flatten()
    }

    /// Commit one already-bound local call before entering its machine child.
    /// The caller retains the admitted target and reserves machine depth first.
    #[doc(hidden)]
    pub fn commit_local_call(
        &mut self,
        receipt: &mut NativeCanonicalRunReceipt,
        label: u32,
        arity: u32,
        target_ip: usize,
        tail: bool,
    ) -> dreamvm_native_code::CanonicalRunOutcome {
        use dreamvm_native_code::CanonicalRunOutcome as Outcome;
        if !self.publish_before_source(*receipt) {
            return Outcome::ProtocolError;
        }
        let result = self.with_dispatcher(|dispatcher| {
            if dispatcher.process.gates.bits() != 0
                || resolve_label(&dispatcher.cur_module, Label(label)).ok() != Some(target_ip)
                || dispatcher
                    .local_public_bif(arity, Label(label), target_ip)
                    .is_some()
                || (arity == 1 && dispatcher.cur_module.module_name().as_str() == "code")
                || (arity == 3 && dispatcher.cur_module.module_name().as_str() == "erts_internal")
                || (!tail && dispatcher.process.try_reserve_return_frames(1).is_err())
            {
                return (Outcome::BeforeSource, None);
            }
            let steps = receipt.instruction_steps.saturating_add(1);
            if dispatcher.preemptible
                && LatencyPolicy::ALLOW_PREEMPTION
                && (steps >= SLOT_STEP_CAP || dreamvm_gc::young_alloc_pressure())
            {
                return (Outcome::BeforeSource, None);
            }
            let before = dispatcher.process.fcalls;
            dispatcher.process.fcalls = before.saturating_sub(1);
            dispatcher.slot_steps = steps;
            receipt.instruction_steps = steps;
            receipt.reductions = dispatcher.process.fcalls;
            dispatcher.process.gates.expire_debugger_x_context();
            #[cfg(feature = "test-observability")]
            dispatch_observation::note_instruction();
            let owner = dispatcher.cur_module.owner().dispatch_borrow();
            let step = if tail {
                dispatcher
                    .op_call_only_with_nomination(&arity, &Label(label), &owner, None, false)
                    .map(|step| match step {
                        NativeTermCallOnlyStep::Dispatch(step) => step,
                        _ => unreachable!("the canonical tail does not request term-loop entry"),
                    })
            } else {
                dispatcher.perform_local_call(&arity, &Label(label), &owner, false)
            };
            dispatcher.reconcile_canonical_run_transition(&step);
            let mut ip = dispatcher.process.ip;
            let mut fcalls = dispatcher.process.fcalls;
            let stopped = match step {
                Ok(DispatchStep::Continue) => {
                    return match dispatcher
                        .finish_successful_instruction_postlude(&mut ip, &mut fcalls)
                    {
                        Ok(_) => {
                            dispatcher.process.ip = ip;
                            dispatcher.process.fcalls = fcalls;
                            receipt.reductions = fcalls;
                            if ip == target_ip && owner.same_owner(dispatcher.cur_module.owner()) {
                                (Outcome::CallReady, None)
                            } else {
                                (Outcome::Handoff, None)
                            }
                        }
                        Err(error) => (
                            Outcome::Pending,
                            Some(NativeCanonicalRunOutput::Pending(error)),
                        ),
                    };
                }
                Ok(step) => DispatchStop::Step(step),
                Err(error) => DispatchStop::Error(error),
            };
            match dispatcher.finish_original_instruction(
                Err(stopped),
                &owner,
                ip,
                fcalls,
                before,
                1,
                steps,
                false,
                false,
                false,
                None,
            ) {
                Ok(DispatchInstructionOutcome::Continue { ip, fcalls }) => {
                    dispatcher.process.ip = ip;
                    dispatcher.process.fcalls = fcalls;
                    receipt.reductions = fcalls;
                    (Outcome::Handoff, None)
                }
                Ok(DispatchInstructionOutcome::Finished(_)) => {
                    (Outcome::Terminal, Some(NativeCanonicalRunOutput::Finished))
                }
                Err(error) => (
                    Outcome::Pending,
                    Some(NativeCanonicalRunOutput::Pending(error)),
                ),
            }
        });
        match result {
            Some((status, output)) => {
                self.output = output;
                status
            }
            None => Outcome::ProtocolError,
        }
    }

    /// Bind and commit an exact resolved external BEAM call in one loan.
    /// The callback retains text separately and cannot retain this Dispatcher.
    #[doc(hidden)]
    #[allow(
        clippy::too_many_arguments,
        reason = "the exact call source and bound target retain their original receipts"
    )]
    pub fn commit_external_call<R: Copy>(
        &mut self,
        receipt: &mut NativeCanonicalRunReceipt,
        coordinate: u32,
        arity: u32,
        tail: bool,
        observers_current: impl FnOnce() -> bool,
        bind: impl FnOnce(
            &CallableGenerationLease,
            &mut dreamvm_code_server::CodeServer,
            usize,
            u32,
            usize,
        ) -> Option<R>,
    ) -> (dreamvm_native_code::CanonicalRunOutcome, Option<R>) {
        use dreamvm_native_code::CanonicalRunOutcome as Outcome;
        if coordinate != receipt.source_ip || !self.publish_before_source(*receipt) {
            return (Outcome::ProtocolError, None);
        }
        let result = self.with_dispatcher(|dispatcher| {
            let owner = dispatcher.cur_module.owner().dispatch_borrow();
            let ip = dispatcher.process.ip;
            let Some(instruction) = owner.module().instructions.get(ip) else {
                return (Outcome::BeforeSource, None, None);
            };
            let (original_arity, dest) = match instruction {
                Instruction::CallExt { arity, dest } if !tail => (arity, dest),
                Instruction::CallExtOnly { arity, dest } if tail => (arity, dest),
                _ => return (Outcome::BeforeSource, None, None),
            };
            if *original_arity != arity
                || dest.arity != arity
                || dispatcher.process.gates.bits() != 0
                || (!tail && dispatcher.process.try_reserve_return_frames(1).is_err())
            {
                return (Outcome::BeforeSource, None, None);
            }
            let target_module = owner.atom(dest.module);
            let target_function = owner.atom(dest.function);
            let Some(context) = dispatcher.proc_ctx.as_ref() else {
                return (Outcome::BeforeSource, None, None);
            };
            let Some(server) = context.code_server else {
                return (Outcome::BeforeSource, None, None);
            };
            let resolution = resolve_direct_mfa_target(
                &dispatcher.cur_module,
                ip,
                context.module_table,
                dispatcher.process.code_load_epoch(),
                Some(server.as_ref()),
                DirectCallTarget {
                    dest,
                    module: target_module,
                    function: target_function,
                },
            );
            let DirectMfaTargetResolution::CurrentExport {
                owner: target_owner,
                entry_ip,
            } = resolution
            else {
                return (Outcome::BeforeSource, None, None);
            };
            let ExecutionModuleOwnerKind::Callable(callable) = &target_owner.record.kind else {
                return (Outcome::BeforeSource, None, None);
            };
            let frame_depth = dispatcher.process.call_stack.len();
            let Some(target) = bind(
                callable,
                &mut server
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner),
                entry_ip,
                arity,
                frame_depth,
            ) else {
                return (Outcome::BeforeSource, None, None);
            };
            if !observers_current() {
                return (Outcome::Interrupt, Some(target), None);
            }
            let cost = dispatcher.selected_instruction_cost(instruction, &owner, ip);
            let before = dispatcher.process.fcalls;
            let after = before.saturating_sub(cost as i32);
            let steps = receipt.instruction_steps.saturating_add(1);
            if dispatcher.preemptible
                && LatencyPolicy::ALLOW_PREEMPTION
                && (steps >= SLOT_STEP_CAP || dreamvm_gc::young_alloc_pressure())
            {
                return (Outcome::BeforeSource, Some(target), None);
            }
            dispatcher.process.fcalls = after;
            dispatcher.slot_steps = steps;
            receipt.instruction_steps = steps;
            receipt.reductions = after;
            let mut settlement_before = before;
            let mut settlement_cost = cost;
            if dispatcher.preemptible
                && LatencyPolicy::ALLOW_PREEMPTION
                && (LatencyPolicy::should_yield(after)
                    || dispatcher.original_call_has_pending_controls())
            {
                *dispatcher.process.gates.paid_call_source_mut() = Some(PaidCallSource {
                    owner: Arc::clone(&dispatcher.cur_module.owner().record),
                    ip,
                });
                settlement_before = after;
                settlement_cost = 0;
            }
            dispatcher.process.gates.expire_debugger_x_context();
            #[cfg(feature = "test-observability")]
            dispatch_observation::note_instruction();
            let target_identity = Arc::as_ptr(&target_owner.record);
            let outcome = dispatcher.dispatch_resolved_mfa_after_preflight(
                target_module.atom(),
                target_function.atom(),
                arity,
                if tail {
                    DispatchSite::CallExtOnly
                } else {
                    DispatchSite::CallExt
                },
                MfaDispatchHints {
                    static_bif: dest.bif_ref(),
                    process_bif: dest.process_bif_index(),
                },
                None,
            );
            let (step, entered) = match outcome {
                MfaDispatchOutcome::Handled(step) => (step, false),
                MfaDispatchOutcome::FallThrough => (
                    if tail {
                        dispatcher.commit_resolved_user_module_tail_with_nomination(
                            target_owner,
                            entry_ip,
                            arity,
                            false,
                        )
                    } else {
                        dispatcher.commit_resolved_user_module_call_with_nomination(
                            target_owner,
                            entry_ip,
                            arity,
                            None,
                            None,
                            false,
                        )
                    },
                    true,
                ),
            };
            if parked_call_requires_register_publication(&step) {
                dispatcher
                    .process
                    .record_saved_otp_argument_register_count(arity as usize);
            }
            dispatcher.reconcile_canonical_run_transition(&step);
            let mut next_ip = dispatcher.process.ip;
            let mut fcalls = dispatcher.process.fcalls;
            let stopped = match step {
                Ok(DispatchStep::Continue) => {
                    return match dispatcher
                        .finish_successful_instruction_postlude(&mut next_ip, &mut fcalls)
                    {
                        Ok(_) => {
                            dispatcher.process.ip = next_ip;
                            dispatcher.process.fcalls = fcalls;
                            receipt.reductions = fcalls;
                            let matching = entered
                                && next_ip == entry_ip
                                && Arc::as_ptr(&dispatcher.cur_module.owner().record)
                                    == target_identity;
                            (
                                if matching {
                                    if tail {
                                        Outcome::TailReady
                                    } else {
                                        Outcome::CallReady
                                    }
                                } else {
                                    Outcome::Handoff
                                },
                                Some(target),
                                None,
                            )
                        }
                        Err(error) => (
                            Outcome::Pending,
                            Some(target),
                            Some(NativeCanonicalRunOutput::Pending(error)),
                        ),
                    };
                }
                Ok(step) => DispatchStop::Step(step),
                Err(error) => DispatchStop::Error(error),
            };
            let settled = dispatcher.finish_original_instruction(
                Err(stopped),
                &owner,
                next_ip,
                fcalls,
                settlement_before,
                settlement_cost,
                steps,
                false,
                false,
                false,
                None,
            );
            match settled {
                Ok(DispatchInstructionOutcome::Continue { ip, fcalls }) => {
                    dispatcher.process.ip = ip;
                    dispatcher.process.fcalls = fcalls;
                    (Outcome::Handoff, Some(target), None)
                }
                Ok(DispatchInstructionOutcome::Finished(_)) => (
                    Outcome::Terminal,
                    Some(target),
                    Some(NativeCanonicalRunOutput::Finished),
                ),
                Err(error) => (
                    Outcome::Pending,
                    Some(target),
                    Some(NativeCanonicalRunOutput::Pending(error)),
                ),
            }
        });
        match result {
            Some((status, target, output)) => {
                self.output = output;
                (status, target)
            }
            None => (Outcome::ProtocolError, None),
        }
    }

    /// Bind the exact fun generation before committing its canonical frame.
    #[doc(hidden)]
    pub fn commit_fun<R: Copy>(
        &mut self,
        receipt: &mut NativeCanonicalRunReceipt,
        fun: Register,
        arity: u32,
        observers_current: impl FnOnce() -> bool,
        bind: impl FnOnce(
            &CallableGenerationLease,
            &mut dreamvm_code_server::CodeServer,
            usize,
            u32,
            usize,
        ) -> Option<R>,
    ) -> (dreamvm_native_code::CanonicalRunOutcome, Option<R>) {
        use dreamvm_native_code::CanonicalRunOutcome as Outcome;
        if !self.publish_before_source(*receipt) {
            return (Outcome::ProtocolError, None);
        }
        let result = self.with_dispatcher(|dispatcher| {
            let owner = dispatcher.cur_module.owner().dispatch_borrow();
            let ip = dispatcher.process.ip;
            let Some(instruction @ Instruction::CallFun2 { .. }) =
                owner.module().instructions.get(ip)
            else {
                return (Outcome::BeforeSource, None, None);
            };
            if dispatcher.process.gates.bits() != 0
                || dispatcher.process.try_reserve_return_frames(1).is_err()
            {
                return (Outcome::BeforeSource, None, None);
            }
            // Keep no term word across the binding callback. The original
            // source register is re-read only after that short loan ends.
            let metadata = match dispatcher.read_selected_fun_metadata(fun, arity) {
                Ok((_, Some(actual), Some(metadata))) if actual == arity => metadata,
                _ => return (Outcome::BeforeSource, None, None),
            };
            let local = metadata.kind == dreamvm_term::FunKind::Local;
            if local {
                let Some(env_top) = (arity as usize).checked_add(metadata.environment_len) else {
                    return (Outcome::BeforeSource, None, None);
                };
                let additional_x = env_top.saturating_sub(dispatcher.process.x_regs.len());
                if env_top > X_REG_COUNT
                    || dispatcher.process.x_regs.try_reserve(additional_x).is_err()
                {
                    return (Outcome::BeforeSource, None, None);
                }
            }
            let Some(server) = dispatcher
                .proc_ctx
                .as_ref()
                .and_then(|context| context.code_server)
            else {
                return (Outcome::BeforeSource, None, None);
            };
            let (target_owner, metadata, entry_ip) = if local {
                let LocalFunGeneration::Callable(owner) =
                    acquire_selected_local_fun_generation(&metadata, Some(server.as_ref()))
                else {
                    return (Outcome::BeforeSource, None, None);
                };
                let Some(metadata) =
                    resolve_selected_wire_local_fun(metadata, owner.activated_module())
                else {
                    return (Outcome::BeforeSource, None, None);
                };
                let Ok(ip) = resolve_label(&owner.dispatch_borrow(), Label(metadata.fun_label))
                else {
                    return (Outcome::BeforeSource, None, None);
                };
                (owner, metadata, ip)
            } else {
                let Some(owner) =
                    acquire_external_fun_generation(&metadata.module, Some(server.as_ref()))
                else {
                    return (Outcome::BeforeSource, None, None);
                };
                let Some(ip) = owner
                    .module()
                    .resolve_exported_function(metadata.function.atom(), arity)
                else {
                    return (Outcome::BeforeSource, None, None);
                };
                (owner, metadata, ip)
            };
            let Some(target_arity) = target_owner
                .module()
                .function_at_ip(entry_ip)
                .map(|function| function.arity)
            else {
                return (Outcome::BeforeSource, None, None);
            };
            let ExecutionModuleOwnerKind::Callable(callable) = &target_owner.record.kind else {
                return (Outcome::BeforeSource, None, None);
            };
            let Some(target) = bind(
                callable,
                &mut server
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner),
                entry_ip,
                target_arity,
                dispatcher.process.call_stack.len(),
            ) else {
                return (Outcome::BeforeSource, None, None);
            };
            if !observers_current() {
                return (Outcome::Interrupt, Some(target), None);
            }
            let cost = dispatcher.selected_instruction_cost(instruction, &owner, ip);
            let before = dispatcher.process.fcalls;
            let after = before.saturating_sub(cost as i32);
            let steps = receipt.instruction_steps.saturating_add(1);
            if dispatcher.preemptible
                && LatencyPolicy::ALLOW_PREEMPTION
                && (steps >= SLOT_STEP_CAP || dreamvm_gc::young_alloc_pressure())
            {
                return (Outcome::BeforeSource, Some(target), None);
            }
            let fun_word = if local {
                let Ok(word) = dispatcher.process.resident_process_word(fun) else {
                    return (Outcome::BeforeSource, Some(target), None);
                };
                Some(word)
            } else {
                None
            };
            dispatcher.process.fcalls = after;
            dispatcher.slot_steps = steps;
            receipt.instruction_steps = steps;
            receipt.reductions = after;
            let mut settlement_before = before;
            let mut settlement_cost = cost;
            if dispatcher.preemptible
                && LatencyPolicy::ALLOW_PREEMPTION
                && (LatencyPolicy::should_yield(after)
                    || dispatcher.original_call_has_pending_controls())
            {
                *dispatcher.process.gates.paid_call_source_mut() = Some(PaidCallSource {
                    owner: Arc::clone(&dispatcher.cur_module.owner().record),
                    ip,
                });
                settlement_before = after;
                settlement_cost = 0;
            }
            dispatcher.process.gates.expire_debugger_x_context();
            #[cfg(feature = "test-observability")]
            dispatch_observation::note_instruction();
            let target_identity = Arc::as_ptr(&target_owner.record);
            let (step, entered) = if let Some(fun_word) = fun_word {
                (
                    dispatcher.commit_prepared_local_fun(
                        PreparedLocalFunCall {
                            owner: target_owner,
                            entry_ip,
                            environment_len: metadata.environment_len,
                            argument_arity: arity,
                        },
                        fun_word,
                        DispatchSite::CallFun,
                        None,
                        false,
                    ),
                    true,
                )
            } else {
                match dispatcher.dispatch_resolved_mfa(
                    metadata.module.atom(),
                    metadata.function.atom(),
                    arity,
                    DispatchSite::CallFun,
                    None,
                    None,
                ) {
                    MfaDispatchOutcome::Handled(step) => (step, false),
                    MfaDispatchOutcome::FallThrough => (
                        dispatcher.commit_selected_external_fun(
                            target_owner,
                            entry_ip,
                            arity,
                            DispatchSite::CallFun,
                            None,
                            false,
                        ),
                        true,
                    ),
                }
            };
            if parked_call_requires_register_publication(&step) {
                dispatcher.process.record_saved_otp_argument_registers(
                    arity as usize,
                    retained_callable_x_register(fun, arity as usize),
                );
            }
            dispatcher.reconcile_canonical_run_transition(&step);
            let mut next_ip = dispatcher.process.ip;
            let mut fcalls = dispatcher.process.fcalls;
            let stopped = match step {
                Ok(DispatchStep::Continue) => {
                    return match dispatcher
                        .finish_successful_instruction_postlude(&mut next_ip, &mut fcalls)
                    {
                        Ok(_) => {
                            dispatcher.process.ip = next_ip;
                            dispatcher.process.fcalls = fcalls;
                            receipt.reductions = fcalls;
                            let matching = entered
                                && next_ip == entry_ip
                                && Arc::as_ptr(&dispatcher.cur_module.owner().record)
                                    == target_identity;
                            (
                                if matching {
                                    Outcome::CallReady
                                } else {
                                    Outcome::Handoff
                                },
                                Some(target),
                                None,
                            )
                        }
                        Err(error) => (
                            Outcome::Pending,
                            Some(target),
                            Some(NativeCanonicalRunOutput::Pending(error)),
                        ),
                    };
                }
                Ok(step) => DispatchStop::Step(step),
                Err(error) => DispatchStop::Error(error),
            };
            match dispatcher.finish_original_instruction(
                Err(stopped),
                &owner,
                next_ip,
                fcalls,
                settlement_before,
                settlement_cost,
                steps,
                false,
                false,
                false,
                None,
            ) {
                Ok(DispatchInstructionOutcome::Continue { ip, fcalls }) => {
                    dispatcher.process.ip = ip;
                    dispatcher.process.fcalls = fcalls;
                    (Outcome::Handoff, Some(target), None)
                }
                Ok(DispatchInstructionOutcome::Finished(_)) => (
                    Outcome::Terminal,
                    Some(target),
                    Some(NativeCanonicalRunOutput::Finished),
                ),
                Err(error) => (
                    Outcome::Pending,
                    Some(target),
                    Some(NativeCanonicalRunOutput::Pending(error)),
                ),
            }
        });
        match result {
            Some((status, target, output)) => {
                self.output = output;
                (status, target)
            }
            None => (Outcome::ProtocolError, None),
        }
    }

    /// Execute the original paid send, retaining its exact effect owner on stop.
    #[doc(hidden)]
    pub fn send(
        &mut self,
        receipt: &mut NativeCanonicalRunReceipt,
    ) -> dreamvm_native_code::CanonicalRunOutcome {
        use dreamvm_native_code::CanonicalRunOutcome as Outcome;
        if !self.publish_before_source(*receipt) {
            return Outcome::ProtocolError;
        }
        let result = self.with_dispatcher(|dispatcher| {
            if dispatcher.process.gates.bits() != 0 {
                return (Outcome::BeforeSource, None);
            }
            let before = dispatcher.process.fcalls;
            let cost = if dispatcher.process.save_calls_depth.is_some() {
                0
            } else {
                1
            };
            let after = before.saturating_sub(cost as i32);
            let steps = receipt.instruction_steps.saturating_add(1);
            if dispatcher.preemptible
                && LatencyPolicy::ALLOW_PREEMPTION
                && ((cost != 0 && LatencyPolicy::should_yield(after))
                    || steps >= SLOT_STEP_CAP
                    || dreamvm_gc::young_alloc_pressure())
            {
                return (Outcome::BeforeSource, None);
            }
            dispatcher.process.fcalls = after;
            dispatcher.slot_steps = steps;
            receipt.instruction_steps = steps;
            receipt.reductions = after;
            dispatcher.process.gates.expire_debugger_x_context();
            #[cfg(feature = "test-observability")]
            dispatch_observation::note_instruction();
            let owner = dispatcher.cur_module.owner().dispatch_borrow();
            let step = dispatcher.op_send(owner.module());
            dispatcher.reconcile_canonical_run_transition(&step);
            let mut ip = dispatcher.process.ip;
            let mut fcalls = dispatcher.process.fcalls;
            let stopped = match step {
                Ok(DispatchStep::Continue) => {
                    return match dispatcher
                        .finish_successful_instruction_postlude(&mut ip, &mut fcalls)
                    {
                        Ok(_) => {
                            dispatcher.process.ip = ip;
                            dispatcher.process.fcalls = fcalls;
                            receipt.reductions = fcalls;
                            (Outcome::Continue, None)
                        }
                        Err(error) => (
                            Outcome::Pending,
                            Some(NativeCanonicalRunOutput::Pending(error)),
                        ),
                    };
                }
                Ok(step) => DispatchStop::Step(step),
                Err(error) => DispatchStop::Error(error),
            };
            match dispatcher.finish_original_instruction(
                Err(stopped),
                &owner,
                ip,
                fcalls,
                before,
                cost,
                steps,
                false,
                false,
                false,
                None,
            ) {
                Ok(DispatchInstructionOutcome::Continue { ip, fcalls }) => {
                    dispatcher.process.ip = ip;
                    dispatcher.process.fcalls = fcalls;
                    (Outcome::Handoff, None)
                }
                Ok(DispatchInstructionOutcome::Finished(_)) => {
                    (Outcome::Terminal, Some(NativeCanonicalRunOutput::Finished))
                }
                Err(error) => (
                    Outcome::Pending,
                    Some(NativeCanonicalRunOutput::Pending(error)),
                ),
            }
        });
        match result {
            Some((status, output)) => {
                self.output = output;
                status
            }
            None => Outcome::ProtocolError,
        }
    }

    /// Restore the real caller and qualify its waiting machine continuation.
    /// The child text remains retained until after its machine frame returns.
    #[doc(hidden)]
    pub fn restore_call_return(
        &mut self,
        receipt: &mut NativeCanonicalRunReceipt,
        expected_ip: usize,
        expected_depth: usize,
        matches_caller: impl Fn(&CallableGenerationLease) -> bool,
    ) -> dreamvm_native_code::CanonicalRunOutcome {
        use dreamvm_native_code::CanonicalRunOutcome as Outcome;
        if !self.publish_before_source(*receipt) {
            return Outcome::ProtocolError;
        }
        let result = self.with_dispatcher(|dispatcher| {
            let Some(frame) = dispatcher.process.call_stack.last() else {
                return (Outcome::BeforeSource, None);
            };
            let caller = frame
                .return_module
                .as_ref()
                .unwrap_or(dispatcher.cur_module.owner());
            let matching = match &caller.record.kind {
                ExecutionModuleOwnerKind::Callable(callable) => matches_caller(callable),
                _ => false,
            };
            if dispatcher.process.gates.bits() != 0
                || dispatcher.process.call_stack.len() != expected_depth
                || frame.return_ip != expected_ip
                || !matching
                || frame.return_attachment.is_some()
                || frame.resident_ets_fold.is_some()
                || frame.debugger_saved_x.is_some()
                || frame.native_caller.is_some()
            {
                return (Outcome::BeforeSource, None);
            }
            let steps = receipt.instruction_steps.saturating_add(1);
            if dispatcher.preemptible
                && LatencyPolicy::ALLOW_PREEMPTION
                && (steps >= SLOT_STEP_CAP || dreamvm_gc::young_alloc_pressure())
            {
                return (Outcome::BeforeSource, None);
            }
            let before = dispatcher.process.fcalls;
            dispatcher.process.fcalls = before.saturating_sub(1);
            dispatcher.slot_steps = steps;
            receipt.instruction_steps = steps;
            receipt.reductions = dispatcher.process.fcalls;
            dispatcher.process.gates.expire_debugger_x_context();
            #[cfg(feature = "test-observability")]
            dispatch_observation::note_instruction();
            let owner = dispatcher.cur_module.owner().dispatch_borrow();
            let step = dispatcher.op_return();
            dispatcher.reconcile_canonical_run_transition(&step);
            let mut ip = dispatcher.process.ip;
            let mut fcalls = dispatcher.process.fcalls;
            let stopped = match step {
                Ok(DispatchStep::Continue) => {
                    return match dispatcher
                        .finish_successful_instruction_postlude(&mut ip, &mut fcalls)
                    {
                        Ok(_) => {
                            dispatcher.process.ip = ip;
                            dispatcher.process.fcalls = fcalls;
                            receipt.reductions = fcalls;
                            let matching = ip == expected_ip
                                && match &dispatcher.cur_module.owner().record.kind {
                                    ExecutionModuleOwnerKind::Callable(callable) => {
                                        matches_caller(callable)
                                    }
                                    _ => false,
                                };
                            // A synchronous machine return consumes this hint.
                            // If the child previously escaped, ordinary Return
                            // leaves the same hint for fresh source admission.
                            #[cfg(feature = "scoped-transaction-jit")]
                            if matching {
                                dispatcher.transaction_entry_hint = None;
                            }
                            (
                                if matching {
                                    Outcome::ReturnRestored
                                } else {
                                    Outcome::Handoff
                                },
                                None,
                            )
                        }
                        Err(error) => (
                            Outcome::Pending,
                            Some(NativeCanonicalRunOutput::Pending(error)),
                        ),
                    };
                }
                Ok(step) => DispatchStop::Step(step),
                Err(error) => DispatchStop::Error(error),
            };
            match dispatcher.finish_original_instruction(
                Err(stopped),
                &owner,
                ip,
                fcalls,
                before,
                1,
                steps,
                false,
                false,
                false,
                None,
            ) {
                Ok(DispatchInstructionOutcome::Continue { ip, fcalls }) => {
                    dispatcher.process.ip = ip;
                    dispatcher.process.fcalls = fcalls;
                    (Outcome::Handoff, None)
                }
                Ok(DispatchInstructionOutcome::Finished(_)) => {
                    (Outcome::Terminal, Some(NativeCanonicalRunOutput::Finished))
                }
                Err(error) => (
                    Outcome::Pending,
                    Some(NativeCanonicalRunOutput::Pending(error)),
                ),
            }
        });
        match result {
            Some((status, output)) => {
                self.output = output;
                status
            }
            None => Outcome::ProtocolError,
        }
    }

    /// Check the original source before entering any generated frame.
    #[doc(hidden)]
    pub fn current_source_is(&mut self, ip: u32) -> bool {
        self.with_dispatcher(|dispatcher| dispatcher.process.ip == ip as usize)
            .unwrap_or(false)
    }

    /// Check the actual current callable without retaining its owner.
    #[doc(hidden)]
    pub fn matches_current_callable(
        &mut self,
        predicate: impl FnOnce(&CallableGenerationLease) -> bool,
    ) -> bool {
        self.with_dispatcher(
            |dispatcher| match &dispatcher.cur_module.owner().record.kind {
                ExecutionModuleOwnerKind::Callable(callable) => predicate(callable),
                _ => false,
            },
        )
        .unwrap_or(false)
    }

    /// Inspect the actual waiting caller Y0 through the complete root visitor.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn test_parent_y_root_inventory(
        &mut self,
    ) -> Option<(dreamvm_term::Pid, usize, usize, usize, bool, bool)> {
        self.with_dispatcher(|dispatcher| {
            let frame = dispatcher.process.call_stack.last()?;
            let index = frame.caller_y_top.checked_sub(1)?;
            let word = *dispatcher.process.y_stack.get(index)?;
            let terms = dispatcher.proc_ctx.as_ref()?.term_context?;
            let mut tuple = None;
            terms
                .with_term_ref(word, &mut |term| {
                    tuple = term
                        .with_tuple(|tuple| (tuple.arity(), tuple.test_is_young_direct()))
                        .ok()
                        .flatten();
                })
                .ok()?;
            let (arity, young) = tuple?;
            if arity != 2 {
                return None;
            }
            let x_extent = dispatcher.process.x_regs.len();
            let y_extent = dispatcher.process.y_stack.len();
            let mut x = 0usize;
            let mut y = 0usize;
            let mut other = 0usize;
            let retained_workspace = std::cell::Cell::new(false);
            dispatcher.process.visit_execution_roots_mut(
                InterpreterExecutionRootLifecycle::Running { x_extent, y_extent },
                |role, root| {
                    if *root == word {
                        match role {
                            InterpreterExecutionRootRole::XRegister => x += 1,
                            InterpreterExecutionRootRole::YStack => y += 1,
                            _ => other += 1,
                        }
                    }
                },
                |_, _, _, _, _| retained_workspace.set(true),
                |_, _, _, _| retained_workspace.set(true),
                |_, _, _, _| retained_workspace.set(true),
                |_, _, _, _, _| retained_workspace.set(true),
                |_, _, _, _, _, _| retained_workspace.set(true),
            );
            Some((
                dispatcher.process.pid.clone(),
                x,
                y,
                other,
                retained_workspace.get(),
                young,
            ))
        })
        .flatten()
    }

    /// Request a Minor through the running resident's original self-GC owner.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn test_request_self_minor_gc(
        &mut self,
    ) -> Option<(u16, u16, usize, usize, usize, usize, usize)> {
        self.with_dispatcher(|dispatcher| {
            let pid = dispatcher.process.pid.clone();
            let context = dispatcher.proc_ctx.as_mut()?;
            let heap = context.term_context?.observation();
            let info = heap.gc_info;
            context
                .resident_ops
                .request_self_gc(&pid, dreamvm_process::GcRequest::Minor);
            Some((
                heap.minor_gcs,
                heap.fullsweep_after,
                info.recent_size,
                info.old_heap_block_size,
                info.old_heap_size,
                info.bin_old_vheap_size,
                info.bin_old_vheap_block_size,
            ))
        })
        .flatten()
    }

    /// Retain an unwind until the original lender and run have ended.
    ///
    /// # Errors
    /// Returns the original payload if a panic is already retained.
    #[doc(hidden)]
    pub fn retain_framework_panic(
        &mut self,
        payload: Box<dyn core::any::Any + Send>,
    ) -> Result<(), Box<dyn core::any::Any + Send>> {
        if self.panic.is_some() {
            return Err(payload);
        }
        self.panic = Some(payload);
        Ok(())
    }

    /// Return original terminal and panic custody after all machine frames leave.
    #[doc(hidden)]
    pub fn into_output(
        self,
    ) -> (
        Option<NativeCanonicalRunOutput>,
        Option<Box<dyn core::any::Any + Send>>,
    ) {
        assert!(
            self.dispatcher.is_some(),
            "the Dispatcher is restored before run settlement"
        );
        (self.output, self.panic)
    }
}

#[allow(
    clippy::result_large_err,
    reason = "canonical operations retain their move-only errors without allocation"
)]
impl NativeCanonicalRunScope<'_, '_, '_, '_> {
    /// Publish verified generated control before a narrow zero-cost leaf.
    /// The immutable text verifier seals the source and operand immediates;
    /// this path checks only live ownership, clocks, gates and pressure.
    fn zero_cost_leaf(
        &mut self,
        receipt: &mut NativeCanonicalRunReceipt,
        operation: impl FnOnce(&mut Dispatcher<'_, '_, '_>) -> Result<bool, InterpError>,
    ) -> dreamvm_native_code::CanonicalRunOutcome {
        self.zero_cost_action(receipt, |dispatcher| {
            operation(dispatcher).map_err(DispatchStop::Error)
        })
    }

    fn zero_cost_action(
        &mut self,
        receipt: &mut NativeCanonicalRunReceipt,
        operation: impl FnOnce(&mut Dispatcher<'_, '_, '_>) -> Result<bool, DispatchStop>,
    ) -> dreamvm_native_code::CanonicalRunOutcome {
        use dreamvm_native_code::CanonicalRunOutcome as Outcome;
        use std::sync::atomic::Ordering;
        #[cfg(feature = "test-observability")]
        RUN_LEAF_REFUSAL.set(0);
        if self.epoch.load(Ordering::Acquire) != self.expected_epoch {
            return Outcome::Interrupt;
        }
        let result = self.with_dispatcher(|dispatcher| {
            if receipt.paid_phase != 0
                || receipt.reductions != dispatcher.process.fcalls
                || receipt.instruction_steps < dispatcher.slot_steps
                || dispatcher.process.gates.bits() != 0
            {
                #[cfg(feature = "test-observability")]
                RUN_LEAF_REFUSAL.set(if receipt.paid_phase != 0 {
                    1
                } else if receipt.reductions != dispatcher.process.fcalls {
                    2
                } else if receipt.instruction_steps < dispatcher.slot_steps {
                    3
                } else {
                    4
                });
                return (Outcome::BeforeSource, None);
            }
            dispatcher.process.ip = receipt.source_ip as usize;
            dispatcher.slot_steps = receipt.instruction_steps;
            let steps = receipt.instruction_steps.saturating_add(1);
            if dispatcher.preemptible
                && LatencyPolicy::ALLOW_PREEMPTION
                && (steps >= SLOT_STEP_CAP || dreamvm_gc::young_alloc_pressure())
            {
                #[cfg(feature = "test-observability")]
                RUN_LEAF_REFUSAL.set(5);
                return (Outcome::BeforeSource, None);
            }
            dispatcher.process.gates.expire_debugger_x_context();
            dispatcher.slot_steps = steps;
            receipt.instruction_steps = steps;
            #[cfg(feature = "test-observability")]
            dispatch_observation::note_instruction();
            let error = match operation(dispatcher) {
                Ok(true) => None,
                Ok(false) => {
                    #[cfg(feature = "test-observability")]
                    RUN_LEAF_REFUSAL.set(6);
                    // The fitting leaf declined before publishing its source.
                    // Replay enters original preflight with its step unpaid.
                    dispatcher.slot_steps = receipt.instruction_steps.saturating_sub(1);
                    receipt.instruction_steps = dispatcher.slot_steps;
                    return (Outcome::BeforeSource, None);
                }
                Err(error) => Some(error),
            };
            if let Some(error) = error {
                // The original narrow operation owns this failure. The
                // generic stopped path is used only for that rare escape.
                // Wait can move the active owner into the process before it
                // returns its stop, so use that saved owner in that case.
                let owner = dispatcher
                    .cur_module
                    .0
                    .as_ref()
                    .or(dispatcher.process.dispatch_module.as_ref())
                    .expect("a stopped source retains its dispatch owner")
                    .dispatch_borrow();
                let ip = dispatcher.process.ip;
                let fcalls = dispatcher.process.fcalls;
                let settled = dispatcher.finish_original_instruction(
                    Err(error),
                    &owner,
                    ip,
                    fcalls,
                    fcalls,
                    0,
                    steps,
                    false,
                    false,
                    false,
                    None,
                );
                return match settled {
                    Err(error) => (
                        Outcome::Pending,
                        Some(NativeCanonicalRunOutput::Pending(error)),
                    ),
                    Ok(DispatchInstructionOutcome::Finished(_)) => {
                        (Outcome::Terminal, Some(NativeCanonicalRunOutput::Finished))
                    }
                    Ok(DispatchInstructionOutcome::Continue { .. }) => (Outcome::Handoff, None),
                };
            }
            let mut ip = dispatcher.process.ip;
            let mut fcalls = dispatcher.process.fcalls;
            match dispatcher.finish_successful_instruction_postlude(&mut ip, &mut fcalls) {
                Ok(_) => {
                    dispatcher.process.ip = ip;
                    dispatcher.process.fcalls = fcalls;
                    receipt.reductions = fcalls;
                    (Outcome::Continue, None)
                }
                Err(error) => (
                    Outcome::Pending,
                    Some(NativeCanonicalRunOutput::Pending(error)),
                ),
            }
        });
        match result {
            Some((status, output)) => {
                self.output = output;
                status
            }
            None => Outcome::ProtocolError,
        }
    }

    /// Execute the original frame reservation and advance on success.
    #[doc(hidden)]
    pub fn allocate_frame(
        &mut self,
        receipt: &mut NativeCanonicalRunReceipt,
        slots: u16,
        live: u16,
    ) -> dreamvm_native_code::CanonicalRunOutcome {
        self.zero_cost_action(receipt, |dispatcher| {
            let mut ip = dispatcher.process.ip;
            let result = dispatcher.op_allocate_local(&slots, &live, &mut ip);
            dispatcher.process.ip = ip;
            result.map(|()| true)
        })
    }

    /// Execute the original combined frame and heap reservation.
    #[doc(hidden)]
    pub fn allocate_heap_frame(
        &mut self,
        receipt: &mut NativeCanonicalRunReceipt,
        slots: u16,
        words: u32,
        live: u16,
    ) -> dreamvm_native_code::CanonicalRunOutcome {
        self.zero_cost_action(receipt, |dispatcher| {
            let mut ip = dispatcher.process.ip;
            let result = dispatcher.op_allocate_heap_local(&slots, &words, &live, &mut ip);
            dispatcher.process.ip = ip;
            result.map(|()| true)
        })
    }

    /// Execute the original heap reservation at its source.
    #[doc(hidden)]
    pub fn test_heap(
        &mut self,
        receipt: &mut NativeCanonicalRunReceipt,
        words: u32,
        live: u32,
    ) -> dreamvm_native_code::CanonicalRunOutcome {
        self.zero_cost_action(receipt, |dispatcher| {
            let mut ip = dispatcher.process.ip;
            let result = dispatcher.op_test_heap_local(&words, &live, &mut ip);
            dispatcher.process.ip = ip;
            result.map(|()| true)
        })
    }

    /// Execute a verifier-qualified non-atomic original deallocation.
    #[doc(hidden)]
    pub fn deallocate_frame(
        &mut self,
        receipt: &mut NativeCanonicalRunReceipt,
        slots: u16,
    ) -> dreamvm_native_code::CanonicalRunOutcome {
        self.zero_cost_action(receipt, |dispatcher| {
            let mut ip = dispatcher.process.ip;
            let owner = dispatcher.cur_module.owner().dispatch_borrow();
            let result = dispatcher.op_deallocate_local(&slots, owner.module(), &mut ip);
            dispatcher.process.ip = ip;
            result.map(|()| true)
        })
    }

    /// Install the original try handler under the current callable owner.
    #[doc(hidden)]
    pub fn try_begin(
        &mut self,
        receipt: &mut NativeCanonicalRunReceipt,
        y: u16,
        handler: u32,
    ) -> dreamvm_native_code::CanonicalRunOutcome {
        self.zero_cost_action(receipt, |dispatcher| {
            let owner = dispatcher.cur_module.owner().dispatch_borrow();
            dispatcher
                .op_try(&y, &Label(handler), owner.module())
                .map_err(DispatchStop::Error)
                .and_then(Dispatcher::continue_or_stop)
                .map(|()| true)
        })
    }

    /// Complete the original try handler.
    #[doc(hidden)]
    pub fn try_end(
        &mut self,
        receipt: &mut NativeCanonicalRunReceipt,
        y: u16,
    ) -> dreamvm_native_code::CanonicalRunOutcome {
        self.zero_cost_action(receipt, |dispatcher| {
            let owner = dispatcher.cur_module.owner().dispatch_borrow();
            dispatcher
                .op_try_end(&y, owner.module())
                .map_err(DispatchStop::Error)
                .and_then(Dispatcher::continue_or_stop)
                .map(|()| true)
        })
    }

    fn class_guard(
        &mut self,
        receipt: &mut NativeCanonicalRunReceipt,
        source: Register,
        fail: u32,
        accepts: impl FnOnce(LexicalTermClass) -> bool,
        predicate: &mut bool,
    ) -> dreamvm_native_code::CanonicalRunOutcome {
        self.zero_cost_action(receipt, |dispatcher| {
            let class = dispatcher
                .selected_operand_class(&Operand::Register(source))
                .map_err(DispatchStop::Error)?;
            let passed = accepts(class);
            if passed {
                dispatcher.process.ip += 1;
            } else {
                Dispatcher::continue_or_stop(
                    dispatcher
                        .record_guard_fail(&Label(fail))
                        .map_err(DispatchStop::Error)?,
                )?;
            }
            *predicate = passed;
            Ok(true)
        })
    }

    /// Test the original integer guard.
    #[doc(hidden)]
    pub fn is_integer(
        &mut self,
        receipt: &mut NativeCanonicalRunReceipt,
        source: Register,
        fail: u32,
        predicate: &mut bool,
    ) -> dreamvm_native_code::CanonicalRunOutcome {
        self.class_guard(
            receipt,
            source,
            fail,
            |class| matches!(class, LexicalTermClass::Integer),
            predicate,
        )
    }

    /// Test the original nil guard.
    #[doc(hidden)]
    pub fn is_nil(
        &mut self,
        receipt: &mut NativeCanonicalRunReceipt,
        source: Register,
        fail: u32,
        predicate: &mut bool,
    ) -> dreamvm_native_code::CanonicalRunOutcome {
        self.class_guard(
            receipt,
            source,
            fail,
            |class| matches!(class, LexicalTermClass::Nil),
            predicate,
        )
    }

    /// Test the original tuple guard.
    #[doc(hidden)]
    pub fn is_tuple(
        &mut self,
        receipt: &mut NativeCanonicalRunReceipt,
        source: Register,
        fail: u32,
        predicate: &mut bool,
    ) -> dreamvm_native_code::CanonicalRunOutcome {
        self.class_guard(
            receipt,
            source,
            fail,
            |class| matches!(class, LexicalTermClass::Tuple { .. }),
            predicate,
        )
    }

    /// Test the original nonempty-list guard.
    #[doc(hidden)]
    pub fn is_nonempty_list(
        &mut self,
        receipt: &mut NativeCanonicalRunReceipt,
        source: Register,
        fail: u32,
        predicate: &mut bool,
    ) -> dreamvm_native_code::CanonicalRunOutcome {
        self.class_guard(
            receipt,
            source,
            fail,
            |class| matches!(class, LexicalTermClass::ListCell),
            predicate,
        )
    }

    /// Test the original reference guard, including resource references.
    #[doc(hidden)]
    pub fn is_reference(
        &mut self,
        receipt: &mut NativeCanonicalRunReceipt,
        source: Register,
        fail: u32,
        predicate: &mut bool,
    ) -> dreamvm_native_code::CanonicalRunOutcome {
        self.class_guard(
            receipt,
            source,
            fail,
            |class| {
                matches!(
                    class,
                    LexicalTermClass::Reference | LexicalTermClass::Resource
                )
            },
            predicate,
        )
    }

    /// Test the original tuple arity guard.
    #[doc(hidden)]
    pub fn test_arity(
        &mut self,
        receipt: &mut NativeCanonicalRunReceipt,
        source: Register,
        arity: u32,
        fail: u32,
        predicate: &mut bool,
    ) -> dreamvm_native_code::CanonicalRunOutcome {
        self.class_guard(receipt, source, fail, |class| matches!(class, LexicalTermClass::Tuple { arity: actual } if actual == arity as usize), predicate)
    }

    /// Execute the original arithmetic order guard under its lexical owner.
    #[doc(hidden)]
    pub fn is_ge(
        &mut self,
        receipt: &mut NativeCanonicalRunReceipt,
        left: Option<Register>,
        right: Option<Register>,
        fail: u32,
        predicate: &mut bool,
    ) -> dreamvm_native_code::CanonicalRunOutcome {
        self.order_guard(receipt, left, right, fail, predicate, false)
    }

    /// Execute the original less-than guard under its lexical owner.
    #[doc(hidden)]
    pub fn is_lt(
        &mut self,
        receipt: &mut NativeCanonicalRunReceipt,
        left: Option<Register>,
        right: Option<Register>,
        fail: u32,
        predicate: &mut bool,
    ) -> dreamvm_native_code::CanonicalRunOutcome {
        self.order_guard(receipt, left, right, fail, predicate, true)
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "the original guard operands and failure edge remain explicit"
    )]
    fn order_guard(
        &mut self,
        receipt: &mut NativeCanonicalRunReceipt,
        left: Option<Register>,
        right: Option<Register>,
        fail: u32,
        predicate: &mut bool,
        less: bool,
    ) -> dreamvm_native_code::CanonicalRunOutcome {
        self.zero_cost_action(receipt, |dispatcher| {
            let owner = dispatcher.cur_module.owner().dispatch_borrow();
            let ip = dispatcher.process.ip;
            let left = left.map(Operand::Register);
            let right = right.map(Operand::Register);
            let (a, b) = match (left.as_ref(), right.as_ref()) {
                (Some(a), Some(b)) => (a, b),
                _ => {
                    let operands = match owner.module().instructions.get(ip) {
                        Some(Instruction::IsLt { a, b, .. }) if less => Some((a, b)),
                        Some(Instruction::IsGe { a, b, .. }) if !less => Some((a, b)),
                        _ => None,
                    };
                    let Some((a, b)) = operands else {
                        return Ok(false);
                    };
                    (left.as_ref().unwrap_or(a), right.as_ref().unwrap_or(b))
                }
            };
            let mut fcalls = dispatcher.process.fcalls;
            let order = dispatcher.selected_arithmetic_order(a, b, ip, &mut fcalls);
            dispatcher.process.fcalls = fcalls;
            let is_less = order.map_err(DispatchStop::Error)? == std::cmp::Ordering::Less;
            let passed = if less { is_less } else { !is_less };
            if passed {
                dispatcher.process.ip += 1;
            } else {
                Dispatcher::continue_or_stop(
                    dispatcher
                        .record_guard_fail(&Label(fail))
                        .map_err(DispatchStop::Error)?,
                )?;
            }
            *predicate = passed;
            Ok(true)
        })
    }

    /// Move the exact original literal through its canonical materializer.
    #[doc(hidden)]
    pub fn move_literal(
        &mut self,
        receipt: &mut NativeCanonicalRunReceipt,
        coordinate: u32,
        destination: Register,
    ) -> dreamvm_native_code::CanonicalRunOutcome {
        if coordinate != receipt.source_ip {
            return dreamvm_native_code::CanonicalRunOutcome::ProtocolError;
        }
        self.zero_cost_action(receipt, |dispatcher| {
            let owner = dispatcher.cur_module.owner().dispatch_borrow();
            let Some(Instruction::Move { src, dst }) =
                owner.module().instructions.get(coordinate as usize)
            else {
                return Ok(false);
            };
            if *dst != destination || !matches!(src, Operand::Literal(_)) {
                return Ok(false);
            }
            dispatcher
                .op_move(src, dst, &owner)
                .map_err(DispatchStop::Error)
                .and_then(Dispatcher::continue_or_stop)
                .map(|()| true)
        })
    }

    /// Execute an exact equality guard using its source-bound operands.
    #[doc(hidden)]
    pub fn is_eq_exact(
        &mut self,
        receipt: &mut NativeCanonicalRunReceipt,
        left: Option<Register>,
        right: Option<Register>,
        fail: u32,
        predicate: &mut bool,
    ) -> dreamvm_native_code::CanonicalRunOutcome {
        self.zero_cost_action(receipt, |dispatcher| {
            let owner = dispatcher.cur_module.owner().dispatch_borrow();
            let ip = dispatcher.process.ip;
            let left = left.map(Operand::Register);
            let right = right.map(Operand::Register);
            let (a, b) = match (left.as_ref(), right.as_ref()) {
                (Some(a), Some(b)) => (a, b),
                _ => {
                    let Some(Instruction::IsEqExact { a, b, .. }) =
                        owner.module().instructions.get(ip)
                    else {
                        return Ok(false);
                    };
                    (left.as_ref().unwrap_or(a), right.as_ref().unwrap_or(b))
                }
            };
            let passed = dispatcher
                .selected_equality(a, b, ip, PreparedLexicalSemanticPurpose::ExactEquality)
                .map_err(DispatchStop::Error)?;
            if passed {
                dispatcher.process.ip += 1;
            } else {
                Dispatcher::continue_or_stop(
                    dispatcher
                        .record_guard_fail(&Label(fail))
                        .map_err(DispatchStop::Error)?,
                )?;
            }
            *predicate = passed;
            Ok(true)
        })
    }

    /// Test the original tagged tuple under its activated atom owner.
    #[doc(hidden)]
    pub fn tagged_tuple(
        &mut self,
        receipt: &mut NativeCanonicalRunReceipt,
        source: Register,
        arity: u32,
        coordinate: u32,
        fail: u32,
        predicate: &mut bool,
    ) -> dreamvm_native_code::CanonicalRunOutcome {
        if coordinate != receipt.source_ip {
            return dreamvm_native_code::CanonicalRunOutcome::ProtocolError;
        }
        self.zero_cost_action(receipt, |dispatcher| {
            let owner = dispatcher.cur_module.owner().dispatch_borrow();
            let Some(Instruction::IsTaggedTuple { tag, .. }) =
                owner.module().instructions.get(coordinate as usize)
            else {
                return Ok(false);
            };
            let terms = dispatcher
                .proc_ctx
                .as_ref()
                .and_then(|ctx| ctx.term_context)
                .ok_or(DispatchStop::Error(InterpError::MissingLexicalTermLender))?;
            let passed = with_lexical_operand(
                &Operand::Register(source),
                dispatcher.process,
                dispatcher.cur_module.activated_module(),
                terms,
                |term| {
                    term.is_tagged_tuple(arity as usize, owner.atom(*tag))
                        .map_err(|_| InterpError::MalformedLexicalOperand)
                },
            )
            .map_err(DispatchStop::Error)?;
            if passed {
                dispatcher.process.ip += 1;
            } else {
                Dispatcher::continue_or_stop(
                    dispatcher
                        .record_guard_fail(&Label(fail))
                        .map_err(DispatchStop::Error)?,
                )?;
            }
            *predicate = passed;
            Ok(true)
        })
    }

    /// Select an original source table edge using its canonical operation.
    #[doc(hidden)]
    pub fn select_val(
        &mut self,
        receipt: &mut NativeCanonicalRunReceipt,
        source: Register,
        coordinate: u32,
        predicate: &mut u32,
    ) -> dreamvm_native_code::CanonicalRunOutcome {
        if coordinate != receipt.source_ip {
            return dreamvm_native_code::CanonicalRunOutcome::ProtocolError;
        }
        self.zero_cost_action(receipt, |dispatcher| {
            let owner = dispatcher.cur_module.owner().dispatch_borrow();
            let Some(Instruction::SelectVal { fail, cases, .. }) =
                owner.module().instructions.get(coordinate as usize)
            else {
                return Ok(false);
            };
            let step = dispatcher
                .op_select_val(&Operand::Register(source), fail, cases, &owner)
                .map_err(DispatchStop::Error)?;
            Dispatcher::continue_or_stop(step)?;
            let selected = dispatcher.process.ip;
            *predicate = cases
                .iter()
                .enumerate()
                .find_map(|(index, (_, label))| {
                    (resolve_label(owner.module(), *label).ok() == Some(selected))
                        .then(|| u32::try_from(index).ok())
                        .flatten()
                })
                .unwrap_or(u32::MAX);
            Ok(true)
        })
    }

    /// Select the original tuple-arity table edge through its canonical operation.
    #[doc(hidden)]
    pub fn select_tuple_arity(
        &mut self,
        receipt: &mut NativeCanonicalRunReceipt,
        source: Register,
        coordinate: u32,
        predicate: &mut u32,
    ) -> dreamvm_native_code::CanonicalRunOutcome {
        if coordinate != receipt.source_ip {
            return dreamvm_native_code::CanonicalRunOutcome::ProtocolError;
        }
        self.zero_cost_action(receipt, |dispatcher| {
            let owner = dispatcher.cur_module.owner().dispatch_borrow();
            let Some(Instruction::SelectTupleArity { fail, cases, .. }) =
                owner.module().instructions.get(coordinate as usize)
            else {
                return Ok(false);
            };
            let step = dispatcher
                .op_select_tuple_arity(&Operand::Register(source), fail, cases, owner.module())
                .map_err(DispatchStop::Error)?;
            Dispatcher::continue_or_stop(step)?;
            let selected = dispatcher.process.ip;
            *predicate = cases
                .iter()
                .enumerate()
                .find_map(|(index, (_, label))| {
                    (resolve_label(owner.module(), *label).ok() == Some(selected))
                        .then(|| u32::try_from(index).ok())
                        .flatten()
                })
                .unwrap_or(u32::MAX);
            Ok(true)
        })
    }

    /// Inspect the original receive cursor and publish its actual candidate.
    #[doc(hidden)]
    pub fn loop_rec(
        &mut self,
        receipt: &mut NativeCanonicalRunReceipt,
        destination: Register,
        fail: u32,
        predicate: &mut bool,
    ) -> dreamvm_native_code::CanonicalRunOutcome {
        self.zero_cost_action(receipt, |dispatcher| {
            let owner = dispatcher.cur_module.owner().dispatch_borrow();
            let step = dispatcher
                .op_loop_rec(&Label(fail), &destination, owner.module())
                .map_err(DispatchStop::Error)?;
            Dispatcher::continue_or_stop(step)?;
            *predicate = dispatcher.process.has_active_resident_receive_candidate();
            Ok(true)
        })
    }

    /// Advance the original selected receive cursor and its dynamic charge.
    #[doc(hidden)]
    pub fn loop_rec_end(
        &mut self,
        receipt: &mut NativeCanonicalRunReceipt,
        label: u32,
    ) -> dreamvm_native_code::CanonicalRunOutcome {
        self.zero_cost_action(receipt, |dispatcher| {
            let owner = dispatcher.cur_module.owner().dispatch_borrow();
            dispatcher
                .op_loop_rec_end(&Label(label), owner.module())
                .map_err(DispatchStop::Error)
                .and_then(Dispatcher::continue_or_stop)
                .map(|()| true)
        })
    }

    /// Remove the original current receive candidate, or retain its request.
    #[doc(hidden)]
    pub fn remove_message(
        &mut self,
        receipt: &mut NativeCanonicalRunReceipt,
    ) -> dreamvm_native_code::CanonicalRunOutcome {
        self.zero_cost_action(receipt, |dispatcher| {
            let owner = dispatcher.cur_module.owner().dispatch_borrow();
            dispatcher
                .op_remove_message(owner.module())
                .map_err(DispatchStop::Error)
                .and_then(Dispatcher::continue_or_stop)
                .map(|()| true)
        })
    }

    /// Run the source-qualified erlang:self/0 process BIF through its original owner.
    #[doc(hidden)]
    pub fn self_bif(
        &mut self,
        receipt: &mut NativeCanonicalRunReceipt,
        coordinate: u32,
        destination: Register,
    ) -> dreamvm_native_code::CanonicalRunOutcome {
        if coordinate != receipt.source_ip {
            return dreamvm_native_code::CanonicalRunOutcome::ProtocolError;
        }
        self.zero_cost_action(receipt, |dispatcher| {
            let owner = dispatcher.cur_module.owner().dispatch_borrow();
            let Some(Instruction::Bif0 { dest, dst }) =
                owner.module().instructions.get(coordinate as usize)
            else {
                return Ok(false);
            };
            if *dst != destination
                || dest.arity != 0
                || dest.bif_ref().is_some()
                || owner.atom(dest.module).atom().as_str() != "erlang"
                || owner.atom(dest.function).atom().as_str() != "self"
            {
                return Ok(false);
            }
            if dest.process_bif_index().is_none()
                && dispatcher.bif_table.lookup("erlang", "self", 0).is_some()
            {
                return Ok(false);
            }
            let Some(context) = dispatcher.proc_ctx.as_deref() else {
                return Ok(false);
            };
            let index = dest
                .process_bif_index()
                .map(|index| index as usize)
                .or_else(|| context.process_bif_table.lookup("erlang", "self", 0));
            let Some(index) = index else {
                return Ok(false);
            };
            let Some(entry) = context.process_bif_table.entry_view(index) else {
                return Ok(false);
            };
            if entry.module != "erlang" || entry.function != "self" || entry.arity != 0 {
                return Ok(false);
            }
            let Some(bif) = context.process_bif_table.selected_index(index) else {
                return Ok(false);
            };
            dispatcher
                .dispatch_direct_process_bif_x_prefix(
                    bif,
                    ResidentStatelessBifSite::Bif,
                    destination,
                    Label::NO_FAIL,
                    false,
                    owner,
                    0,
                    None,
                )
                .map_err(DispatchStop::Error)
                .and_then(Dispatcher::continue_or_stop)
                .map(|()| true)
        })
    }

    /// Park through the original receive wait owner.
    #[doc(hidden)]
    pub fn wait(
        &mut self,
        receipt: &mut NativeCanonicalRunReceipt,
        label: u32,
    ) -> dreamvm_native_code::CanonicalRunOutcome {
        self.zero_cost_action(receipt, |dispatcher| {
            let owner = dispatcher.cur_module.owner().dispatch_borrow();
            dispatcher
                .op_wait(&Label(label), owner.module())
                .map_err(DispatchStop::Error)
                .and_then(Dispatcher::continue_or_stop)
                .map(|()| true)
        })
    }

    /// Transfer one canonical register using the ordinary operand owner.
    #[doc(hidden)]
    pub fn move_register(
        &mut self,
        receipt: &mut NativeCanonicalRunReceipt,
        source: Register,
        destination: Register,
    ) -> dreamvm_native_code::CanonicalRunOutcome {
        self.zero_cost_leaf(receipt, |dispatcher| {
            let ip = dispatcher.process.ip;
            let owner = dispatcher.cur_module.owner().dispatch_borrow();
            let prepared = dispatcher.process.prepare_operand(
                &Operand::Register(source),
                destination,
                &owner,
                ip,
            )?;
            dispatcher
                .process
                .publish_prepared_operand(prepared, destination)?;
            dispatcher.process.ip = ip
                .checked_add(1)
                .ok_or(OperandMaterializationFailure::DestinationReservation)?;
            Ok(true)
        })
    }

    /// Swap two canonical register values.
    #[doc(hidden)]
    pub fn swap_registers(
        &mut self,
        receipt: &mut NativeCanonicalRunReceipt,
        left: Register,
        right: Register,
    ) -> dreamvm_native_code::CanonicalRunOutcome {
        self.zero_cost_leaf(receipt, |dispatcher| {
            dispatcher
                .process
                .swap_resident_register_words(left, right)?;
            dispatcher.process.ip += 1;
            Ok(true)
        })
    }

    /// Project a checked tuple child directly into its canonical destination.
    #[doc(hidden)]
    pub fn tuple_element(
        &mut self,
        receipt: &mut NativeCanonicalRunReceipt,
        source: Register,
        index: u32,
        destination: Register,
    ) -> dreamvm_native_code::CanonicalRunOutcome {
        self.zero_cost_leaf(receipt, |dispatcher| {
            let terms = dispatcher
                .proc_ctx
                .as_deref()
                .and_then(|context| context.term_context)
                .ok_or(InterpError::MissingLexicalTermLender)?;
            let owner = dispatcher.cur_module.owner().dispatch_borrow();
            dispatcher
                .process
                .selected_tuple_element_projection(
                    terms,
                    &owner,
                    &Operand::Register(source),
                    index as usize,
                    destination,
                )
                .map(|()| true)
        })
    }

    /// Initialize exactly the verifier-qualified set of Y slots.
    #[doc(hidden)]
    pub fn init_yregs(
        &mut self,
        receipt: &mut NativeCanonicalRunReceipt,
        mask: u64,
    ) -> dreamvm_native_code::CanonicalRunOutcome {
        self.zero_cost_leaf(receipt, |dispatcher| {
            let mut remaining = mask;
            dispatcher.clear_y_registers(std::iter::from_fn(|| {
                if remaining == 0 {
                    return None;
                }
                let index = remaining.trailing_zeros() as u16;
                remaining &= remaining - 1;
                Some(index)
            }));
            dispatcher.process.ip += 1;
            Ok(true)
        })
    }
    /// Execute a coverage-qualified original label marker.
    #[doc(hidden)]
    pub fn label(
        &mut self,
        receipt: &mut NativeCanonicalRunReceipt,
    ) -> dreamvm_native_code::CanonicalRunOutcome {
        use dreamvm_native_code::CanonicalRunOutcome as Outcome;
        if self
            .with_dispatcher(|dispatcher| dispatcher.debugger_entry_pending())
            .unwrap_or(true)
        {
            return Outcome::BeforeSource;
        }
        self.zero_cost_leaf(receipt, |dispatcher| {
            let owner = dispatcher.cur_module.owner().dispatch_borrow();
            Dispatcher::record_label_coverage(&owner, dispatcher.process.ip);
            dispatcher.process.ip += 1;
            Ok(true)
        })
    }

    /// Execute a coverage-qualified original line marker.
    #[doc(hidden)]
    pub fn line(
        &mut self,
        receipt: &mut NativeCanonicalRunReceipt,
    ) -> dreamvm_native_code::CanonicalRunOutcome {
        self.zero_cost_leaf(receipt, |dispatcher| {
            let owner = dispatcher.cur_module.owner().dispatch_borrow();
            Dispatcher::record_line_coverage(&owner, dispatcher.process.ip);
            dispatcher.process.ip += 1;
            Ok(true)
        })
    }

    /// Deconstruct a checked canonical cons into its original destinations.
    #[doc(hidden)]
    pub fn get_list(
        &mut self,
        receipt: &mut NativeCanonicalRunReceipt,
        source: Register,
        head: Register,
        tail: Register,
    ) -> dreamvm_native_code::CanonicalRunOutcome {
        self.zero_cost_leaf(receipt, |dispatcher| {
            let terms = dispatcher
                .proc_ctx
                .as_deref()
                .and_then(|context| context.term_context)
                .ok_or(InterpError::MissingLexicalTermLender)?;
            let owner = dispatcher.cur_module.owner().dispatch_borrow();
            dispatcher
                .process
                .selected_list_deconstruction(
                    terms,
                    owner,
                    &Operand::Register(source),
                    Some(head),
                    Some(tail),
                )
                .map(|()| true)
        })
    }

    /// Build a fitting cons from canonical register operands.
    #[doc(hidden)]
    pub fn put_list_registers(
        &mut self,
        receipt: &mut NativeCanonicalRunReceipt,
        head: Register,
        tail: Register,
        destination: Register,
    ) -> dreamvm_native_code::CanonicalRunOutcome {
        self.zero_cost_leaf(receipt, |dispatcher| {
            let context = dispatcher
                .proc_ctx
                .as_deref()
                .ok_or(InterpError::MissingLexicalTermLender)?;
            let terms = context
                .term_context
                .ok_or(InterpError::MissingLexicalTermLender)?;
            let owner = dispatcher.cur_module.activated_module();
            if !owner.belongs_to_vm(context.services.identity_domain()) {
                return Ok(false);
            }
            dispatcher.process.put_list_in_place(
                owner,
                terms,
                &Operand::Register(head),
                &Operand::Register(tail),
                destination,
            )
        })
    }

    /// Build a fitting tuple from the exact original source operand span.
    #[doc(hidden)]
    pub fn put_tuple(
        &mut self,
        receipt: &mut NativeCanonicalRunReceipt,
        destination: Register,
        coordinate: u32,
    ) -> dreamvm_native_code::CanonicalRunOutcome {
        if coordinate != receipt.source_ip {
            return dreamvm_native_code::CanonicalRunOutcome::ProtocolError;
        }
        self.zero_cost_leaf(receipt, |dispatcher| {
            let owner = dispatcher.cur_module.owner().dispatch_borrow();
            let Some(Instruction::PutTuple { dst, elements }) =
                owner.module().instructions.get(coordinate as usize)
            else {
                return Ok(false);
            };
            if *dst != destination {
                return Ok(false);
            }
            let context = dispatcher
                .proc_ctx
                .as_deref()
                .ok_or(InterpError::MissingLexicalTermLender)?;
            let terms = context
                .term_context
                .ok_or(InterpError::MissingLexicalTermLender)?;
            if !owner
                .activated_module()
                .belongs_to_vm(context.services.identity_domain())
            {
                return Ok(false);
            }
            dispatcher.process.put_tuple_in_place(
                owner.activated_module(),
                terms,
                elements,
                destination,
            )
        })
    }

    /// Build a fitting cons using original literal operands at their source.
    #[doc(hidden)]
    pub fn put_list_bound(
        &mut self,
        receipt: &mut NativeCanonicalRunReceipt,
        head: Option<Register>,
        tail: Option<Register>,
        destination: Register,
        coordinate: u32,
    ) -> dreamvm_native_code::CanonicalRunOutcome {
        if coordinate != receipt.source_ip {
            return dreamvm_native_code::CanonicalRunOutcome::ProtocolError;
        }
        self.zero_cost_leaf(receipt, |dispatcher| {
            let owner = dispatcher.cur_module.owner().dispatch_borrow();
            let Some(Instruction::PutList {
                head: original_head,
                tail: original_tail,
                dst,
            }) = owner.module().instructions.get(coordinate as usize)
            else {
                return Ok(false);
            };
            if *dst != destination {
                return Ok(false);
            }
            let head_register = head.map(Operand::Register);
            let tail_register = tail.map(Operand::Register);
            let head = head_register.as_ref().unwrap_or(original_head);
            let tail = tail_register.as_ref().unwrap_or(original_tail);
            let context = dispatcher
                .proc_ctx
                .as_deref()
                .ok_or(InterpError::MissingLexicalTermLender)?;
            let terms = context
                .term_context
                .ok_or(InterpError::MissingLexicalTermLender)?;
            if !owner
                .activated_module()
                .belongs_to_vm(context.services.identity_domain())
            {
                return Ok(false);
            }
            dispatcher.process.put_list_in_place(
                owner.activated_module(),
                terms,
                head,
                tail,
                destination,
            )
        })
    }

    /// Read verifier-qualified Small register inputs without paying the source.
    #[doc(hidden)]
    pub fn prepare_small_inputs(
        &mut self,
        receipt: &NativeCanonicalRunReceipt,
        registers: [Option<Register>; 2],
        inputs: &mut [i64; 2],
    ) -> dreamvm_native_code::CanonicalRunOutcome {
        use dreamvm_native_code::CanonicalRunOutcome as Outcome;
        use std::sync::atomic::Ordering;
        if self.epoch.load(Ordering::Acquire) != self.expected_epoch {
            return Outcome::Interrupt;
        }
        self.with_dispatcher(|dispatcher| {
            if receipt.paid_phase != 0
                || receipt.reductions != dispatcher.process.fcalls
                || receipt.instruction_steps < dispatcher.slot_steps
                || dispatcher.process.gates.bits() != 0
                || !dispatcher.selected_small_arithmetic_ready()
            {
                return Outcome::BeforeSource;
            }
            dispatcher.process.ip = receipt.source_ip as usize;
            dispatcher.slot_steps = receipt.instruction_steps;
            for (index, register) in registers.into_iter().enumerate() {
                let Some(register) = register else { continue };
                let Ok(word) = dispatcher.process.resident_process_word(register) else {
                    return Outcome::BeforeSource;
                };
                match dreamvm_term::execution_word_proof().classify_public(word) {
                    Ok(dreamvm_term::DecodedExecutionWord::Small(value)) => inputs[index] = value,
                    _ => return Outcome::BeforeSource,
                }
            }
            Outcome::Continue
        })
        .unwrap_or(Outcome::ProtocolError)
    }

    /// Publish one verified generated Small result through the canonical bank.
    #[doc(hidden)]
    pub fn publish_small_result(
        &mut self,
        receipt: &mut NativeCanonicalRunReceipt,
        destination: Register,
        live: Option<u32>,
        result: i64,
    ) -> dreamvm_native_code::CanonicalRunOutcome {
        self.zero_cost_leaf(receipt, |dispatcher| {
            let terms = dispatcher
                .proc_ctx
                .as_deref()
                .and_then(|context| context.term_context)
                .ok_or(InterpError::MissingLexicalTermLender)?;
            let word = terms
                .small_word(result)
                .map_err(|_| InterpError::MalformedLexicalOperand)?;
            if let Some(live) = live {
                dispatcher.process.record_gc_live(live);
            }
            dispatcher.process.write_process_word(destination, word)?;
            dispatcher.process.ip += 1;
            Ok(true)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_bif_erlang::BifTable;

    #[test]
    fn dispatcher_loan_restores_the_only_capability_after_unwind() {
        let module = crate::tests::minimal_module(vec![Instruction::Return]);
        let mut process = crate::tests::test_process(crate::tests::test_pid());
        let bifs = BifTable::new();
        let mut dispatcher = crate::tests::test_dispatcher(&mut process, &module, &bifs, None);
        let mut seat = Some(&mut dispatcher);
        let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut loan =
                DispatcherLoan::take(&mut seat).expect("the Dispatcher starts in its seat");
            assert!(
                DispatcherLoan::take(&mut *loan.seat).is_none(),
                "a nested helper cannot take the same capability"
            );
            loan.dispatcher().process.ip = 17;
            panic!("exercise unwind restoration");
        }));
        assert!(caught.is_err());
        let mut next = DispatcherLoan::take(&mut seat).expect("unwind restored the Dispatcher");
        assert_eq!(next.dispatcher().process.ip, 17);
        next.dispatcher().process.ip = 0;
        drop(next);
        assert!(seat.is_some());
    }
}
