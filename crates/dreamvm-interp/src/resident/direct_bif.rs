//! Direct resident BIF calls.

use crate::*;

/// One exact call and its prequalified immediate atom result.
#[doc(hidden)]
#[must_use = "a prepared process BIF terminal must publish or return its call"]
pub struct PreparedDirectProcessBifAtom {
    call: ResidentProcessBifCall,
    value: ProcessWord,
}

impl PreparedDirectProcessBifAtom {
    /// Borrow the original call for prepublication effect admission.
    #[doc(hidden)]
    pub fn call(&self) -> &ResidentProcessBifCall {
        &self.call
    }

    /// Recover the unchanged call when an effect refuses before publication.
    #[doc(hidden)]
    pub fn into_call(self) -> ResidentProcessBifCall {
        self.call
    }
}

impl ResidentProcessBifCall {
    /// Exact non-tail continuation of the original selected process call.
    #[cfg(feature = "scoped-transaction-jit")]
    #[doc(hidden)]
    pub fn transaction_successor_source(&self) -> Option<dreamvm_ir::InstructionSource> {
        if self.tail || self.site != ResidentStatelessBifSite::CallExt {
            return None;
        }
        let ip = self.continuation_ip?;
        let module = self.owner.module();
        let function = module.function_at_ip(ip)?;
        Some(dreamvm_ir::InstructionSource {
            function: dreamvm_ir::FunctionSourceIdentity {
                module: module.semantic_identity(),
                entry: function.entry,
            },
            offset: dreamvm_ir::InstructionOffset::new(ip),
        })
    }

    /// Original heavy external tail calls retain OTP's wrapper Return.
    /// Inline calls, synthetic entries and custom providers own no such debit.
    #[doc(hidden)]
    #[must_use]
    pub fn heavy_tail_return_reductions(&self, table: &ProcessBifTable) -> u32 {
        if self.tail
            && self.site == ResidentStatelessBifSite::CallExtOnly
            && table.saved_call_dispatch(self.bif)
                == Some(dreamvm_bif_erlang::SavedCallDispatch::Heavy)
        {
            // OTP-29.0.5 emu/ops.tab retains deallocate_return after the
            // heavy i_call_ext. It is separate from the BIF's body receipt.
            StandardCost::cost(&Instruction::Return)
        } else {
            0
        }
    }
}

// Preserve inline scheduler handoffs without allocating on the Err path.
#[allow(clippy::result_large_err)]
impl ProcessImpl {
    /// Retain this validated canonical query in its existing completion holder
    /// while its exact resident imports a free outer-queue prefix.
    #[doc(hidden)]
    pub fn defer_direct_process_info_completion(
        &mut self,
        call: ResidentProcessBifCall,
        target: dreamvm_process::SelectedProcessInfoTarget,
        request: dreamvm_process::SelectedIntrospectRequest,
        item_reductions: u32,
        force_signal: bool,
    ) -> Result<(), ResidentStatelessBifFailure> {
        self.validate_direct_process_bif_call(&call)?;
        let _ = self.publish_process_bif_completion(ResidentProcessBifCompletion {
            call,
            invocation: ResidentStatelessBifInvocation::Synchronous {
                terminal: ResidentStatelessBifStagedTerminal::ReturnAtom(Atom::known("ok")),
                retained_pins: Vec::new(),
            },
            effect: Some(dreamvm_process::SelectedProcessBifEffect::ProcessInfo {
                target,
                request,
                item_reductions,
                force_signal,
            }),
        });
        Ok(())
    }

    /// Invoke one selected process BIF directly at its lexical instruction.
    ///
    /// Arguments are borrowed from either the existing X-register prefix or
    /// the exact purpose-specific resident holder for an inline `Bif`,
    /// `GcBif`, `CallExt`, or `CallExtOnly` site.
    /// Both sources remain in the process root inventory through terminal
    /// publication. The returned package owns only terminal recipes, retained
    /// pins, and the validated post-call effect.
    #[doc(hidden)]
    pub(crate) fn invoke_direct_process_bif(
        &mut self,
        call: &ResidentProcessBifCall,
        current_owner: &ExecutionModuleDispatchBorrow,
        context: &dreamvm_process::ProcessTermContext<'_>,
        table: &dreamvm_bif_erlang::ProcessBifTable,
        process: &mut dreamvm_process::ProcessBifContext<'_>,
        young_cursor_out: &mut Option<Box<dyn dreamvm_bif_traits::NativeYoungCursorWriter>>,
    ) -> Result<
        (
            ResidentStatelessBifInvocation,
            Option<dreamvm_process::SelectedProcessBifEffect>,
        ),
        ResidentStatelessBifFailure,
    > {
        self.validate_direct_process_bif_invocation(call, current_owner)?;
        let Self {
            pid,
            x_regs,
            gates,
            fcalls,
            ..
        } = self;
        let caller = &*pid;
        let (arguments, mut call_backend) = match call.materialized_target {
            Some(target) => {
                let holder = gates
                    .resident_stateless_bif_mut()
                    .as_mut()
                    .filter(|holder| holder.generation == target.generation)
                    .ok_or(ResidentStatelessBifFailure::ForeignOperand)?;
                let holder: &mut ResidentStatelessBifCohort = holder;
                let mut backend = ResidentStatelessBifCallBackend::with_prepared_fixed_atom(
                    None,
                    &mut holder.retirement_incident,
                    &mut holder.trace_session_retirement,
                );
                backend.direct_fixed_atoms = true;
                (holder.arguments.as_ref(), backend)
            }
            None => {
                let arguments = x_regs
                    .get(..call.argument_count)
                    .ok_or(ResidentStatelessBifFailure::ForeignOperand)?;
                let mut backend = ResidentStatelessBifCallBackend::new(true);
                backend.direct_retirement = Some(gates.lend_resident_code_mutation_retirement());
                (arguments, backend)
            }
        };
        // Only this original process-call binding can recognize self/0. The
        // unit recipe never retains or transports a PID to another heap.
        call_backend.current_pid = Some(caller);
        call_backend.allow_young_cursor = true;
        call_backend.reductions_remaining = (*fcalls).max(0) as u32;
        let transaction = (|| {
            let asynchronous = {
                let term_backend = DirectProcessBifTermBackend { arguments, context };
                let brand = NativeCallBrand::new();
                let term_scope = TermScope::from_backend(&brand, &term_backend);
                let args = BifArgs::from_scope(term_scope);
                let raw_cost = table
                    .selected_cost(call.bif, args)
                    .map_err(|_| ResidentStatelessBifFailure::Dispatch)?;
                // The call instruction (or, for the in-place `bif` and
                // `gc_bif` opcodes, OTP's lack of any bump) owns the entry of
                // an ordinary light BIF; only its body is charged here.
                let raw_cost = if matches!(
                    call.site,
                    ResidentStatelessBifSite::CallExt
                        | ResidentStatelessBifSite::CallExtOnly
                        | ResidentStatelessBifSite::TailApply
                        | ResidentStatelessBifSite::Bif
                        | ResidentStatelessBifSite::GcBif
                ) {
                    table.external_call_body_cost(call.bif, raw_cost)
                } else {
                    raw_cost
                };
                let scaled = raw_cost
                    .saturating_mul(LatencyPolicy::COST_MULTIPLIER_NUMERATOR)
                    .checked_div(LatencyPolicy::COST_MULTIPLIER_DENOMINATOR)
                    .unwrap_or(0)
                    .min(i32::MAX as u32) as i32;
                let mut native_call = NativeCall::from_backend(&brand, &mut call_backend);
                let dispatch =
                    table.dispatch_selected(call.bif, caller, &mut native_call, args, process);
                let extra = native_call.take_extra_reductions();
                let scaled_extra = extra
                    .saturating_mul(LatencyPolicy::COST_MULTIPLIER_NUMERATOR)
                    .checked_div(LatencyPolicy::COST_MULTIPLIER_DENOMINATOR)
                    .unwrap_or(0)
                    .min(i32::MAX as u32) as i32;
                *fcalls = fcalls.saturating_sub(scaled_extra);
                let dispatch = dispatch.map_err(|_| ResidentStatelessBifFailure::Dispatch)?;
                if matches!(dispatch, SelectedNativeOutcome::NotHandled) {
                    return Ok((ResidentStatelessBifInvocation::NotHandled, None));
                }
                *fcalls = fcalls.saturating_sub(scaled);
                match dispatch {
                    SelectedNativeOutcome::NotHandled => unreachable!("handled above"),
                    SelectedNativeOutcome::Return(_) | SelectedNativeOutcome::Except(_) => None,
                    SelectedNativeOutcome::TrapFuture(future) => {
                        Some(ResidentStatelessBifInvocation::Trap(future))
                    }
                    SelectedNativeOutcome::YieldingBifStart(start) => {
                        Some(ResidentStatelessBifInvocation::Yielding(start))
                    }
                    SelectedNativeOutcome::MailboxAwaitStart(start) => {
                        Some(ResidentStatelessBifInvocation::MailboxAwait(start))
                    }
                    SelectedNativeOutcome::ExitBuild(build) => {
                        Some(ResidentStatelessBifInvocation::ExitBuild(build))
                    }
                }
            };
            let invocation = match asynchronous {
                Some(invocation) => invocation,
                None => {
                    // Keep this private writer out of scheduler terminal enums.
                    // The dispatcher must settle it or replace this placeholder
                    // with its fallback before publishing any completion.
                    let terminal = if let Some(writer) = call_backend.young_cursor_writer.take() {
                        *young_cursor_out = Some(writer);
                        ResidentStatelessBifStagedTerminal::ReturnNil
                    } else {
                        call_backend
                            .terminal
                            .take()
                            .ok_or(ResidentStatelessBifFailure::Dispatch)?
                    };
                    ResidentStatelessBifInvocation::Synchronous {
                        terminal,
                        retained_pins: std::mem::take(&mut call_backend.retained_pins),
                    }
                }
            };
            Ok((invocation, process.take_effect()))
        })();
        if transaction.is_err()
            && let Some(dreamvm_process::SelectedProcessBifEffect::Apply(mut request)) =
                process.take_effect()
        {
            if matches!(
                request.disposition,
                dreamvm_process::process_bif::SelectedProcessApplyDisposition::Ready
            ) {
                request.disposition =
                    dreamvm_process::process_bif::SelectedProcessApplyDisposition::Rejected {
                        incident: None,
                        outcome: None,
                        prior: None,
                    };
            }
            let invocation = match call_backend.terminal.take() {
                Some(terminal) => ResidentStatelessBifInvocation::Synchronous {
                    terminal,
                    retained_pins: std::mem::take(&mut call_backend.retained_pins),
                },
                None => ResidentStatelessBifInvocation::NotHandled,
            };
            drop(call_backend);
            gates.settle_retirement_gate();
            return Ok((
                invocation,
                Some(dreamvm_process::SelectedProcessBifEffect::Apply(request)),
            ));
        }
        drop(call_backend);
        gates.settle_retirement_gate();
        transaction
    }

    /// Convert an uninstalled private cursor before any scheduler handoff.
    pub(crate) fn direct_process_bif_cursor_fallback(
        writer: Box<dyn dreamvm_bif_traits::NativeYoungCursorWriter>,
    ) -> ResidentStatelessBifInvocation {
        use dreamvm_bif_traits::NativeYoungCursorFallback;
        let terminal = match writer.into_fallback() {
            NativeYoungCursorFallback::Yielding(start) => {
                return ResidentStatelessBifInvocation::Yielding(start);
            }
            NativeYoungCursorFallback::Exception(spec) => {
                ResidentStatelessBifStagedTerminal::Exception { spec, value: None }
            }
            NativeYoungCursorFallback::Build(plan) => {
                ResidentStatelessBifStagedTerminal::ReturnBuild {
                    arguments: ResidentBuildArgumentSelection::Explicit(Box::new([])),
                    pins: Box::new([]),
                    plan,
                }
            }
        };
        ResidentStatelessBifInvocation::Synchronous {
            terminal,
            retained_pins: Vec::new(),
        }
    }

    fn direct_process_bif_state_matches(&self, call: &ResidentProcessBifCall) -> bool {
        let operands_match = match call.materialized_target {
            Some(target) => self
                .gates
                .resident_stateless_bif()
                .as_ref()
                .is_some_and(|holder| {
                    holder.generation == target.generation
                        && holder.target == ResidentBifTarget::InlineProcessBif(call.bif)
                        && holder.resume_ip == call.resume_ip
                        && holder.site == call.site
                        && holder.destination == call.destination
                        && holder.fail == call.fail
                        && holder.tail == call.tail
                        && holder.owner.same_dispatch_owner(&call.owner)
                        && holder.arguments.len() == call.argument_count
                        && holder.literals_ready
                        && holder.terminal.is_none()
                        && holder.exception.is_none()
                }),
            None => {
                self.gates.resident_stateless_bif().is_none()
                    && call.argument_count <= self.x_regs.len()
            }
        };
        self.ip == call.resume_ip && operands_match
    }

    pub(crate) fn validate_direct_process_bif_invocation(
        &self,
        call: &ResidentProcessBifCall,
        current_owner: &ExecutionModuleDispatchBorrow,
    ) -> Result<(), ResidentStatelessBifFailure> {
        if self.dispatch_module.is_some()
            || !self.direct_process_bif_state_matches(call)
            || !call.owner.same_dispatch_owner(current_owner)
            || !call.owner.same_activated_generation(current_owner)
        {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        Ok(())
    }

    pub(crate) fn validate_direct_process_bif_call(
        &self,
        call: &ResidentProcessBifCall,
    ) -> Result<(), ResidentStatelessBifFailure> {
        if !self.direct_process_bif_state_matches(call)
            || !self.dispatch_module.as_ref().is_some_and(|owner| {
                call.owner.same_owner(owner)
                    && call
                        .owner
                        .same_activated_generation(&owner.dispatch_borrow())
            })
        {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        Ok(())
    }

    pub(crate) fn inspected_process_bif_prebody(
        &self,
        table: &ProcessBifTable,
    ) -> Result<
        Option<(
            dreamvm_bif_erlang::process::ProcessBifEntryView,
            &[ProcessWord],
        )>,
        ResidentStatelessBifFailure,
    > {
        let Some(holder) = &self.cold.parked_direct_process_bif_trap else {
            return Ok(None);
        };
        let call = &holder.call;
        if (holder.stage != ParkedResidentProcessBifTrapStage::BeforeBody
            && holder.stage != ParkedResidentProcessBifTrapStage::Awaiting
            && holder.stage != ParkedResidentProcessBifTrapStage::Declined
            && holder.stage != ParkedResidentProcessBifTrapStage::RustlerReady)
            || !matches!(
                call.site,
                ResidentStatelessBifSite::CallExt
                    | ResidentStatelessBifSite::CallExtOnly
                    | ResidentStatelessBifSite::TailApply
                    | ResidentStatelessBifSite::Bif
                    | ResidentStatelessBifSite::GcBif
                    | ResidentStatelessBifSite::NifStartBifIntercept
            )
        {
            return Ok(None);
        }
        self.validate_direct_process_bif_call(call)?;
        let entry = table
            .entry_view(call.bif.slot())
            .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
        if entry.arity as usize != call.argument_count {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        let arguments = match call.materialized_target {
            Some(target) => {
                let holder = self
                    .gates
                    .resident_stateless_bif()
                    .as_ref()
                    .filter(|holder| holder.generation == target.generation)
                    .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
                holder
                    .arguments
                    .get(..call.argument_count)
                    .ok_or(ResidentStatelessBifFailure::StaleRequest)?
            }
            None => self
                .x_regs
                .get(..call.argument_count)
                .ok_or(ResidentStatelessBifFailure::StaleRequest)?,
        };
        Ok(Some((entry, arguments)))
    }

    /// Qualify the original selected process call without projecting arguments.
    #[doc(hidden)]
    pub fn direct_process_bif_source_ip(
        &self,
        call: &ResidentProcessBifCall,
    ) -> Result<usize, ResidentStatelessBifFailure> {
        self.validate_direct_process_bif_call(call)?;
        Ok(call.resume_ip)
    }

    pub(crate) fn direct_process_bif_argument_word(
        &self,
        call: &ResidentProcessBifCall,
        index: usize,
    ) -> Result<ProcessWord, ResidentStatelessBifFailure> {
        self.validate_direct_process_bif_call(call)?;
        self.validated_direct_process_bif_argument_word(call, index)
    }

    pub(crate) fn validated_direct_process_bif_argument_word(
        &self,
        call: &ResidentProcessBifCall,
        index: usize,
    ) -> Result<ProcessWord, ResidentStatelessBifFailure> {
        if let Some(target) = call.materialized_target {
            return self
                .gates
                .resident_stateless_bif()
                .as_ref()
                .filter(|holder| holder.generation == target.generation)
                .and_then(|holder| holder.arguments.get(index))
                .copied()
                .ok_or(ResidentStatelessBifFailure::StaleRequest);
        }
        self.x_regs
            .get(index)
            .copied()
            .filter(|_| index < call.argument_count)
            .ok_or(ResidentStatelessBifFailure::StaleRequest)
    }

    fn publish_direct_process_bif_word(
        &mut self,
        call: &ResidentProcessBifCall,
        value: ProcessWord,
    ) -> Result<(), ResidentStatelessBifFailure> {
        self.validate_direct_process_bif_call(call)?;
        self.publish_validated_direct_process_bif_word(call, value)
    }

    pub(crate) fn publish_validated_direct_process_bif_word(
        &mut self,
        call: &ResidentProcessBifCall,
        value: ProcessWord,
    ) -> Result<(), ResidentStatelessBifFailure> {
        match call.prepared_destination {
            ResidentOperandDestination::X {
                index,
                required_len,
            } => {
                if self.x_regs.len() < required_len {
                    debug_assert!(self.x_regs.capacity() >= required_len);
                    self.x_regs.resize(required_len, self.nil_word);
                }
                let slot = self
                    .x_regs
                    .get_mut(index)
                    .ok_or(ResidentStatelessBifFailure::TerminalInstall)?;
                *slot = value;
            }
            ResidentOperandDestination::Y { physical_index } => {
                let slot = self
                    .y_stack
                    .get_mut(physical_index)
                    .ok_or(ResidentStatelessBifFailure::TerminalInstall)?;
                *slot = value;
            }
        }
        Ok(())
    }

    /// Pin one existing X-prefix argument for direct terminal construction.
    #[doc(hidden)]
    pub fn pin_direct_process_bif_argument(
        &self,
        call: &ResidentProcessBifCall,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        index: usize,
    ) -> Result<dreamvm_term::RegionSetPinnedTerm, ResidentStatelessBifFailure> {
        let word = self.direct_process_bif_argument_word(call, index)?;
        scope
            .with_term_ref(word, |value| {
                dreamvm_gc::ProcessTermScope::pin_term_ref(&value)
            })
            .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?
            .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)
    }

    /// Pin the exact custom spawn reply tag retained in the original options.
    #[doc(hidden)]
    pub fn pin_direct_process_bif_spawn_reply_tag(
        &self,
        call: &ResidentProcessBifCall,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        options_argument: usize,
        option_index: usize,
    ) -> Result<dreamvm_term::RegionSetPinnedTerm, ResidentStatelessBifFailure> {
        let word = self.direct_process_bif_argument_word(call, options_argument)?;
        let mut selected = None;
        let mut ordinal = 0usize;
        scope
            .with_term_ref(word, |options| {
                options.visit_list(usize::MAX, |item| {
                    if let dreamvm_term::RegionSetListItem::Element(option) = item {
                        if ordinal == option_index {
                            selected = Some(option.with_tuple_element(1, |tag| {
                                dreamvm_gc::ProcessTermScope::pin_term_ref(&tag)
                            }));
                            return false;
                        }
                        ordinal += 1;
                        true
                    } else {
                        false
                    }
                })
            })
            .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?
            .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
        selected
            .ok_or(ResidentStatelessBifFailure::StaleRequest)?
            .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?
            .ok_or(ResidentStatelessBifFailure::StaleRequest)?
            .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)
    }

    /// Compare an arbitrary retained label with one rooted direct-call argument.
    #[doc(hidden)]
    pub fn exact_equal_direct_process_bif_pinned_argument(
        &self,
        call: &ResidentProcessBifCall,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        pinned: &dreamvm_term::RegionSetPinnedTerm,
        index: usize,
    ) -> Result<
        Result<
            Result<bool, dreamvm_term::RegionSetTermProjectionRejection>,
            dreamvm_term::RegionSetTermRefRejection,
        >,
        ResidentStatelessBifFailure,
    > {
        let word = self.direct_process_bif_argument_word(call, index)?;
        Ok(scope.with_pinned_term_ref_pair(pinned, word, |left, right| left.exact_equal(&right)))
    }

    /// Detach print message and prepared label in their exact ordered source cohort.
    #[doc(hidden)]
    pub fn detach_direct_process_bif_seq_trace_print_roles(
        &mut self,
        call: &ResidentProcessBifCall,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
        process: &dreamvm_process::Process,
        prepared: &dreamvm_process::PreparedResidentSeqTraceSend,
        argument: usize,
    ) -> Result<
        Result<
            (dreamvm_term::OwnedTerm, dreamvm_term::OwnedTerm),
            dreamvm_gc::ProcessOwnedTermCohortDetachFailure,
        >,
        ResidentStatelessBifFailure,
    > {
        let message = self.direct_process_bif_argument_word(call, argument)?;
        let mut retirement = None;
        let cohort = match process.detach_selected_seq_trace_print_roles(
            prepared,
            scope,
            lease,
            message,
            &mut retirement,
        ) {
            Ok(cohort) => cohort,
            Err(rejection) => {
                if let Some(cancellation) = retirement {
                    self.retain_resident_code_mutation_retirement(
                        ResidentCodeMutationRetirement::DetachCancellation(cancellation),
                    );
                }
                return Ok(Err(rejection));
            }
        };
        let mut roles = cohort.into_terms();
        let message = roles
            .next()
            .expect("print cohort retains its authored message");
        let label = roles
            .next()
            .expect("print cohort retains its arbitrary label");
        debug_assert!(roles.next().is_none());
        Ok(Ok((message, label)))
    }

    /// Detach one tuple child from the direct call's existing X prefix.
    #[doc(hidden)]
    pub fn detach_direct_process_bif_tuple_element(
        &mut self,
        call: &ResidentProcessBifCall,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
        argument: usize,
        element: usize,
    ) -> Result<dreamvm_term::OwnedTerm, ResidentStatelessBifFailure> {
        let tuple = self.direct_process_bif_argument_word(call, argument)?;
        let mut retirement = None;
        let result = scope
            .detach_owned_tuple_element(lease, tuple, element, &mut retirement)
            .result
            .map_err(|_| ResidentStatelessBifFailure::TerminalInstall);
        if let Some(cancellation) = retirement {
            self.retain_resident_code_mutation_retirement(
                ResidentCodeMutationRetirement::DetachCancellation(cancellation),
            );
        }
        result
    }

    /// Detach only the final unrestricted asynchronous suspension tag.
    ///
    /// The lexical producer has validated the proper options list and selected
    /// its last tagged asynchronous option. Projection keeps that list rooted
    /// in the direct call's complete X prefix until immutable detachment ends.
    #[doc(hidden)]
    pub fn detach_direct_process_bif_suspend_tag(
        &mut self,
        call: &ResidentProcessBifCall,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
        option_index: usize,
    ) -> Result<dreamvm_term::OwnedTerm, ResidentStatelessBifFailure> {
        let mut cursor = self.direct_process_bif_argument_word(call, 1)?;
        let mut option = scope.nil();
        for _ in 0..=option_index {
            if scope
                .project_list_cell_into(&mut cursor, &mut option)
                .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?
                != dreamvm_term::RegionSetResidentListCell::Cons
            {
                return Err(ResidentStatelessBifFailure::StaleRequest);
            }
        }
        let mut retirement = None;
        let result = scope
            .detach_owned_tuple_element(lease, option, 1, &mut retirement)
            .result
            .map_err(|_| ResidentStatelessBifFailure::TerminalInstall);
        if let Some(cancellation) = retirement {
            self.retain_resident_code_mutation_retirement(
                ResidentCodeMutationRetirement::DetachCancellation(cancellation),
            );
        }
        result
    }

    /// Detach only the final monitor tag under the complete running roots.
    #[doc(hidden)]
    pub fn detach_direct_process_bif_monitor_tag(
        &mut self,
        call: &ResidentProcessBifCall,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
        option_index: usize,
    ) -> Result<dreamvm_term::OwnedTerm, ResidentStatelessBifFailure> {
        let mut cursor = self.direct_process_bif_argument_word(call, 2)?;
        let mut option = scope.nil();
        for _ in 0..=option_index {
            if scope
                .project_list_cell_into(&mut cursor, &mut option)
                .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?
                != dreamvm_term::RegionSetResidentListCell::Cons
            {
                return Err(ResidentStatelessBifFailure::StaleRequest);
            }
        }
        let mut retirement = None;
        let result = scope
            .detach_owned_tuple_element(lease, option, 1, &mut retirement)
            .result
            .map_err(|_| ResidentStatelessBifFailure::TerminalInstall);
        if let Some(cancellation) = retirement {
            self.retain_resident_code_mutation_retirement(
                ResidentCodeMutationRetirement::DetachCancellation(cancellation),
            );
        }
        result
    }

    /// Detach one whole argument from the direct call's existing X prefix.
    #[doc(hidden)]
    pub fn detach_direct_process_bif_argument(
        &mut self,
        call: &ResidentProcessBifCall,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
        argument: usize,
    ) -> Result<dreamvm_term::OwnedTerm, ResidentStatelessBifFailure> {
        let word = self.direct_process_bif_argument_word(call, argument)?;
        scope
            .validate_guarded_resident_inbox_domain(lease)
            .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
        // Portable immediates have no graph or retirement owner to detach.
        // Qualify them with the same domain and tag proof as completed returns.
        let immediate = match dreamvm_term::execution_word_proof().classify(word) {
            Ok(dreamvm_term::DecodedExecutionWord::Nil) => {
                Some(dreamvm_term::OwnedTerm::portable_nil())
            }
            Ok(dreamvm_term::DecodedExecutionWord::EmptyTuple) => {
                Some(dreamvm_term::OwnedTerm::portable_empty_tuple())
            }
            Ok(dreamvm_term::DecodedExecutionWord::Small(small)) => {
                dreamvm_term::OwnedTerm::portable_small(small).ok()
            }
            Ok(dreamvm_term::DecodedExecutionWord::Atom(index)) => {
                dreamvm_term::atom_registry::resolve(index).map(|entry| {
                    dreamvm_term::OwnedTerm::portable_atom(entry.atom_index().atom().clone())
                })
            }
            _ => None,
        };
        if let Some(immediate) = immediate {
            return Ok(immediate);
        }
        let mut retirement = None;
        let result = scope
            .detach_owned_term(lease, word, &mut retirement)
            .result
            .map_err(|_| ResidentStatelessBifFailure::TerminalInstall);
        if let Some(cancellation) = retirement {
            self.retain_resident_code_mutation_retirement(
                ResidentCodeMutationRetirement::DetachCancellation(cancellation),
            );
        }
        result
    }

    /// Retain a completed return before its first complete-root detach admission.
    #[doc(hidden)]
    pub fn retain_completed_return(&mut self, root: ProcessWord) {
        assert!(self.cold.completed_return.is_none());
        self.cold.ensure_mut().completed_return = Some(ResidentCompletedReturnOwner::new_boxed(
            ResidentCompletedReturnHolder {
                root,
                detach: None,
                source: None,
            },
        ));
    }

    #[doc(hidden)]
    pub fn completed_return_installed(&self) -> bool {
        self.cold.completed_return.is_some()
    }

    #[doc(hidden)]
    pub fn try_take_immediate_completed_return(
        &mut self,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Option<dreamvm_term::OwnedTerm> {
        let holder = self.cold.completed_return.as_ref()?;
        if holder.detach.is_some() || holder.source.is_some() {
            return None;
        }
        heap_scope
            .validate_guarded_resident_inbox_domain(lease)
            .ok()?;
        let decoded = dreamvm_term::execution_word_proof()
            .classify(holder.root)
            .ok()?;
        let immediate = match decoded {
            dreamvm_term::DecodedExecutionWord::Nil => dreamvm_term::OwnedTerm::portable_nil(),
            dreamvm_term::DecodedExecutionWord::EmptyTuple => {
                dreamvm_term::OwnedTerm::portable_empty_tuple()
            }
            dreamvm_term::DecodedExecutionWord::Small(small) => {
                dreamvm_term::OwnedTerm::portable_small(small).ok()?
            }
            dreamvm_term::DecodedExecutionWord::Atom(index) => {
                let entry = dreamvm_term::atom_registry::resolve(index)?;
                dreamvm_term::OwnedTerm::portable_atom(entry.atom_index().atom().clone())
            }
            _ => return None,
        };
        if let Some(cold) = self.cold.as_mut_opt() {
            cold.completed_return = None;
        }
        Some(immediate)
    }

    pub(crate) fn withdraw_resident_init_notification(&mut self) {
        if let Some(mut owner) = self
            .gates
            .resident_stateless_bif_mut()
            .as_mut()
            .and_then(|holder| holder.init_notification.take())
        {
            self.retain_resident_code_mutation_retirement(
                ResidentCodeMutationRetirement::InitNotification(
                    ResidentInitNotificationRetirement {
                        source: owner.source.take(),
                        detach: owner.detach.take().map(
                            dreamvm_gc::ProcessOwnedTermCohortDetachSession::into_cancellation,
                        ),
                    },
                ),
            );
        }
    }

    /// Prepare the exact notification answer before publishing its detached
    /// subscription. A started gate needs no target detachment.
    #[doc(hidden)]
    pub fn prepare_resident_init_notification_answer(
        &mut self,
        request: &ResidentStatelessBifRequest,
    ) -> Result<bool, ResidentStatelessBifFailure> {
        self.validate_resident_stateless_bif_request(request)?;
        let holder = self
            .gates
            .resident_stateless_bif_mut()
            .as_mut()
            .expect("validated request");
        let Some(call) = holder.init_notification.as_ref() else {
            return Ok(true);
        };
        let prepared =
            call.gate
                .prepare_notification(call.source.as_ref(), |started| {
                    let answer = ResidentCompatibilityBuildAnswer::Atom(erly_symbols::Atom::known(
                        if started { "started" } else { "ok" },
                    ));
                    let plan = answer
                        .prepare_plan()
                        .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                    Ok((answer, plan))
                })?;
        let Some((answer, plan)) = prepared else {
            return Ok(false);
        };
        holder.compatibility_build = Some(answer);
        holder.once_terminal = Some(ResidentStatelessBifOnceTerminal::RootlessBuild(plan));
        self.withdraw_resident_init_notification();
        Ok(true)
    }

    /// Whether this exact notification request owns its bounded detach session.
    #[doc(hidden)]
    pub fn resident_init_notification_detach_installed(
        &self,
        request: &ResidentStatelessBifRequest,
    ) -> Result<bool, ResidentStatelessBifFailure> {
        self.validate_resident_stateless_bif_request(request)?;
        Ok(self
            .gates
            .resident_stateless_bif()
            .as_ref()
            .and_then(|holder| holder.init_notification.as_ref())
            .ok_or(ResidentStatelessBifFailure::StaleRequest)?
            .detach
            .is_some())
    }

    /// Admit bounded detachment of the original notification argument root.
    #[doc(hidden)]
    pub fn start_resident_init_notification_detach(
        &mut self,
        request: &ResidentStatelessBifRequest,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &SchedulerTermLease,
    ) -> Result<
        Result<(), dreamvm_gc::ProcessOwnedTermCohortDetachFailure>,
        ResidentStatelessBifFailure,
    > {
        self.validate_resident_stateless_bif_request(request)?;
        let holder = self
            .gates
            .resident_stateless_bif_mut()
            .as_mut()
            .expect("validated request");
        let holder = &mut **holder;
        let call = holder
            .init_notification
            .as_mut()
            .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
        if call.detach.is_some() || call.source.is_some() || holder.arguments.len() != 1 {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        match scope.start_owned_term_cohort_detach(lease, holder.arguments.to_vec()) {
            Ok(detach) => {
                call.detach = Some(detach);
                Ok(Ok(()))
            }
            Err(failure) => Ok(Err(failure)),
        }
    }

    /// Lend the retained notification session only under its exact call receipt.
    #[doc(hidden)]
    pub fn with_resident_init_notification_detach_mut<R>(
        &mut self,
        request: &ResidentStatelessBifRequest,
        use_detach: impl FnOnce(&mut dreamvm_gc::ProcessOwnedTermCohortDetachSession) -> R,
    ) -> Result<R, ResidentStatelessBifFailure> {
        self.validate_resident_stateless_bif_request(request)?;
        Ok(use_detach(
            self.gates
                .resident_stateless_bif_mut()
                .as_mut()
                .and_then(|holder| holder.init_notification.as_mut())
                .and_then(|call| call.detach.as_mut())
                .ok_or(ResidentStatelessBifFailure::StaleRequest)?,
        ))
    }

    /// Withdraw the exact completed session for immutable publication.
    #[doc(hidden)]
    pub fn take_resident_init_notification_detach(
        &mut self,
        request: &ResidentStatelessBifRequest,
    ) -> Result<dreamvm_gc::ProcessOwnedTermCohortDetachSession, ResidentStatelessBifFailure> {
        self.validate_resident_stateless_bif_request(request)?;
        self.gates
            .resident_stateless_bif_mut()
            .as_mut()
            .and_then(|holder| holder.init_notification.as_mut())
            .and_then(|call| call.detach.take())
            .ok_or(ResidentStatelessBifFailure::StaleRequest)
    }

    /// Retain the sole detached authored target without interpreting it early.
    #[doc(hidden)]
    pub fn finish_resident_init_notification_detach(
        &mut self,
        request: &ResidentStatelessBifRequest,
        cohort: dreamvm_term::OwnedTermCohort,
    ) -> Result<(), ResidentStatelessBifFailure> {
        self.validate_resident_stateless_bif_request(request)?;
        let call = self
            .gates
            .resident_stateless_bif_mut()
            .as_mut()
            .and_then(|holder| holder.init_notification.as_mut())
            .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
        if call.detach.is_some() || call.source.is_some() || cohort.len() != 1 {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        call.source = cohort.into_terms().next();
        Ok(())
    }

    #[doc(hidden)]
    pub fn completed_return_source_installed(&self) -> Result<bool, ResidentStatelessBifFailure> {
        Ok(self
            .cold
            .completed_return
            .as_ref()
            .ok_or(ResidentStatelessBifFailure::StaleRequest)?
            .detach
            .is_some())
    }

    /// Remaining physical work available to a detach in this slot.
    #[doc(hidden)]
    pub fn resident_detach_work_allowance(&mut self) -> usize {
        if self.fcalls <= 0 {
            self.resident_detach_yield = true;
        }
        self.fcalls.max(0) as usize
    }

    /// A detach turn needs the next logical scheduling allowance.
    #[doc(hidden)]
    pub fn resident_detach_needs_schedule_out(&self) -> bool {
        self.resident_detach_yield
    }

    /// Debit physical detach work without changing observable BEAM reductions.
    #[doc(hidden)]
    pub fn charge_resident_detach_work(&mut self, work: usize) {
        super::lexical::charge_lexical_semantic_work(
            &mut self.fcalls,
            &mut self.virtual_reduction_adjustment,
            work,
        );
        if self.fcalls <= 0 {
            self.resident_detach_yield = true;
        }
    }

    #[doc(hidden)]
    pub fn start_completed_return_source_detach(
        &mut self,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        Result<(), dreamvm_gc::ProcessOwnedTermCohortDetachFailure>,
        ResidentStatelessBifFailure,
    > {
        let holder = self
            .cold
            .as_mut_opt()
            .and_then(|cold| cold.completed_return.as_mut())
            .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
        if holder.detach.is_some() || holder.source.is_some() {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        let detach = match heap_scope.start_owned_term_cohort_detach(lease, vec![holder.root]) {
            Ok(detach) => detach,
            Err(failure) => return Ok(Err(failure)),
        };
        holder.detach = Some(detach);
        Ok(Ok(()))
    }

    #[doc(hidden)]
    pub fn with_completed_return_source_detach_mut<R>(
        &mut self,
        use_detach: impl FnOnce(&mut dreamvm_gc::ProcessOwnedTermCohortDetachSession) -> R,
    ) -> Result<R, ResidentStatelessBifFailure> {
        Ok(use_detach(
            self.cold
                .as_mut_opt()
                .and_then(|cold| cold.completed_return.as_mut())
                .and_then(|holder| holder.detach.as_mut())
                .ok_or(ResidentStatelessBifFailure::StaleRequest)?,
        ))
    }

    #[doc(hidden)]
    pub fn take_completed_return_source_detach(
        &mut self,
    ) -> Result<dreamvm_gc::ProcessOwnedTermCohortDetachSession, ResidentStatelessBifFailure> {
        self.cold
            .as_mut_opt()
            .and_then(|cold| cold.completed_return.as_mut())
            .and_then(|holder| holder.detach.take())
            .ok_or(ResidentStatelessBifFailure::StaleRequest)
    }

    #[doc(hidden)]
    pub fn finish_completed_return_source_detach(
        &mut self,
        cohort: dreamvm_term::OwnedTermCohort,
    ) -> Result<(), ResidentStatelessBifFailure> {
        let holder = self
            .cold
            .as_mut_opt()
            .and_then(|cold| cold.completed_return.as_mut())
            .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
        if holder.detach.is_some() || holder.source.is_some() || cohort.len() != 1 {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        holder.source = cohort.into_terms().next();
        Ok(())
    }

    #[doc(hidden)]
    pub fn take_completed_return_source(
        &mut self,
    ) -> Result<dreamvm_term::OwnedTerm, ResidentStatelessBifFailure> {
        let cold = self
            .cold
            .as_mut_opt()
            .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
        let source = cold
            .completed_return
            .as_mut()
            .and_then(|holder| holder.source.take())
            .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
        cold.completed_return = None;
        Ok(source)
    }

    /// Clear a prepared direct return continuation when fatal containment wins.
    #[doc(hidden)]
    pub fn cancel_direct_process_bif_tail_return(&mut self) {
        self.direct_tail_return_pending = false;
        self.direct_tail_return_after_yielding = false;
    }

    /// Reserve the real OTP await helper and its original caller continuation.
    /// No request or helper argument is published by this preparation.
    #[doc(hidden)]
    pub fn prepare_direct_process_info_await(
        &mut self,
        call: &ResidentProcessBifCall,
        process_table: &ProcessBifTable,
    ) -> Result<PreparedResidentProcessInfoAwait, ResidentStatelessBifFailure> {
        self.validate_direct_process_bif_call(call)?;
        if call.destination != Register::X(0)
            || !matches!(
                call.site,
                ResidentStatelessBifSite::CallExt
                    | ResidentStatelessBifSite::CallExtOnly
                    | ResidentStatelessBifSite::TailApply
                    | ResidentStatelessBifSite::NifStartBifIntercept
            )
            || self.direct_tail_return_pending
            || self.direct_tail_return_after_yielding
        {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        let module = AtomIndex::pack(Atom::known("erts_internal"), 0, 0);
        let target = self
            .module_table
            .as_ref()
            .and_then(|modules| modules.get(&module))
            .cloned()
            .ok_or(ResidentStatelessBifFailure::Dispatch)?;
        let owner = ExecutionModuleOwner::activated(target);
        let entry_ip = owner
            .dispatch_borrow()
            .resolve_exported_function(&Atom::known("await_result"), 1)
            .ok_or(ResidentStatelessBifFailure::Dispatch)?;
        let native_trace_frame = self
            .gates
            .selected_completed_call_trace_entry()
            .as_ref()
            .filter(|entry| {
                entry.ip == call.resume_ip
                    && entry.owner.same_owner(
                        self.dispatch_module
                            .as_ref()
                            .expect("a validated call retains its dispatch owner"),
                    )
                    && entry.tail == call.tail
            })
            .and_then(|entry| entry.trace_frame_depth);
        if let Some(index) = native_trace_frame {
            let frame = self
                .call_stack
                .get(index)
                .filter(|_| index + 1 == self.call_stack.len())
                .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
            if frame
                .return_attachment
                .as_ref()
                .and_then(|a| a.trace.as_ref())
                .and_then(|mark| mark.native_origin.as_ref())
                .is_none()
            {
                return Err(ResidentStatelessBifFailure::StaleRequest);
            }
        }
        let existing_frame = if call.tail {
            self.call_stack.len().checked_sub(1)
        } else {
            native_trace_frame
        };
        if existing_frame
            .and_then(|index| self.call_stack[index].return_attachment.as_ref())
            .is_some_and(|attachment| attachment.await_result.is_some())
        {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        if existing_frame.is_none() {
            self.try_reserve_return_frames(1)
                .map_err(|_| ResidentStatelessBifFailure::DestinationReservation)?;
        }
        if !call.tail && call.continuation_ip.is_none() {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        let attachment =
            ReturnAttachmentBox::try_await_result(call.heavy_tail_return_reductions(process_table))
                .map_err(|_| ResidentStatelessBifFailure::DestinationReservation)?;
        Ok(PreparedResidentProcessInfoAwait {
            owner,
            entry_ip,
            attachment,
            frame_depth: self.call_stack.len(),
            existing_frame,
            native_trace_frame,
        })
    }

    /// Enter `erts_internal:await_result/1` after its request is accepted.
    /// The real helper owns receive fetch/wait/removal and its normal Return.
    #[doc(hidden)]
    pub fn finish_direct_process_info_await(
        &mut self,
        call: ResidentProcessBifCall,
        mut prepared: PreparedResidentProcessInfoAwait,
        reference: dreamvm_gc::ProcessBuiltTerm,
    ) -> Result<(), ResidentStatelessBifFailure> {
        self.validate_direct_process_bif_call(&call)?;
        if self.call_stack.len() != prepared.frame_depth {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        self.clear_materialized_process_bif_holder(&call)?;
        if let Some(index) = prepared.native_trace_frame {
            let mark = self.call_stack[index]
                .return_attachment
                .as_mut()
                .and_then(|a| a.trace.as_mut())
                .expect("prepared native trace frame retains its real mark");
            mark.native_origin = None;
            self.native_local_call.native_return_trace_frames = self
                .native_local_call
                .native_return_trace_frames
                .checked_sub(1)
                .expect("the original native trace origin is consumed once");
        }
        *self.gates.selected_completed_call_trace_entry_mut() = None;
        self.gates.clear_paid_call_source();
        let owner_record = Arc::clone(&prepared.owner.record);
        let mut caller = Some(
            self.dispatch_module
                .replace(prepared.owner)
                .expect("a validated direct query retains its dispatch owner"),
        );
        if call.tail
            && let Some(frame) = self
                .call_stack
                .iter_mut()
                .rev()
                .find(|frame| frame.return_ip != TAIL_TRACE_RETURN_SENTINEL)
            && frame.return_ip != APPLY_FUN_RETURN_SENTINEL
            && frame.return_module.is_none()
        {
            frame.return_module = caller.take();
        }
        if let Some(index) = prepared.existing_frame {
            let frame = &mut self.call_stack[index];
            if let Some(attachment) = frame.return_attachment.as_mut() {
                attachment.await_result = prepared.attachment.await_result.take();
            } else {
                frame.return_attachment = Some(prepared.attachment);
            }
        } else {
            self.push_return_frame(ReturnFrame {
                return_ip: if call.tail {
                    APPLY_FUN_RETURN_SENTINEL
                } else {
                    call.continuation_ip
                        .expect("prepared non-tail continuation")
                },
                return_module: if call.tail { None } else { caller.take() },
                caller_y_top: self.y_top,
                caller_stack_words: self.stack_words,
                retained_y_ceiling: 0,
                return_attachment: Some(prepared.attachment),
                native_caller: None,
                #[cfg(feature = "scoped-transaction-jit")]
                transaction_caller: false,
            });
        }
        let mut reference = reference;
        let literal_area_admissions = reference.take_literal_area_admission_custody();
        reference.publish_into(&mut self.x_regs[0]);
        self.abort_resident_receive_candidate();
        self.gc_live_hint = None;
        self.ip = prepared.entry_ip;
        // OTP's trap reaches the real helper's i_test_yield prologue. Its
        // entry is distinct from both the helper Return and heavy wrapper's
        // deallocate_return; a rejected request never reaches this terminal.
        self.charge_reductions(StandardCost::cost(&Instruction::Call {
            arity: 1,
            label: Label::NO_FAIL,
        }));
        *self.gates.admitted_beam_call_entry_mut() = Some(AdmittedBeamCallEntry {
            owner: owner_record,
            ip: prepared.entry_ip,
            arity: 1,
            hooks: AdmittedBeamEntryHooks::None,
        });
        drop(literal_area_admissions);
        Ok(())
    }

    /// Reserve OTP's flush receive before a demonitor effect can publish.
    #[doc(hidden)]
    pub fn prepare_direct_demonitor_flush(
        &mut self,
        call: &ResidentProcessBifCall,
        multi: AtomIndex,
    ) -> Result<PreparedResidentDemonitorFlush, ResidentStatelessBifFailure> {
        self.validate_direct_process_bif_call(call)?;
        if call.destination != Register::X(0)
            || !matches!(
                call.site,
                ResidentStatelessBifSite::CallExt
                    | ResidentStatelessBifSite::CallExtOnly
                    | ResidentStatelessBifSite::TailApply
                    | ResidentStatelessBifSite::NifStartBifIntercept
            )
            || self.direct_tail_return_pending
            || self.direct_tail_return_after_yielding
        {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        let module = AtomIndex::pack(Atom::known("erts_internal"), 0, 0);
        let target = self
            .module_table
            .as_ref()
            .and_then(|modules| modules.get(&module))
            .cloned()
            .ok_or(ResidentStatelessBifFailure::Dispatch)?;
        let owner = ExecutionModuleOwner::activated(target);
        let entry_ip = owner
            .dispatch_borrow()
            .resolve_exported_function(&Atom::known("flush_monitor_messages"), 3)
            .ok_or(ResidentStatelessBifFailure::Dispatch)?;
        if self.x_regs.len() < 3 {
            self.x_regs
                .try_reserve(3 - self.x_regs.len())
                .map_err(|_| ResidentStatelessBifFailure::DestinationReservation)?;
        }
        if !call.tail {
            self.try_reserve_return_frames(1)
                .map_err(|_| ResidentStatelessBifFailure::DestinationReservation)?;
        }
        Ok(PreparedResidentDemonitorFlush {
            owner,
            entry_ip,
            multi,
        })
    }

    /// Enter OTP's zero-time receive with the original reference still rooted.
    ///
    /// The scheduler commits the prepared demonitor immediately afterward,
    /// before any instruction of this receive can execute. The normal receive
    /// path ingests pending arrivals, honors fatal signals, and removes the
    /// first matching five-tuple, including ordinary user messages and magic
    /// references. Tail calls keep the original return frame; ordinary calls
    /// reserve one normal cross-module frame before publication.
    #[doc(hidden)]
    pub fn finish_direct_demonitor_flush(
        &mut self,
        scope: &dreamvm_gc::ProcessTermScope<'_>,
        call: ResidentProcessBifCall,
        prepared: PreparedResidentDemonitorFlush,
        result: &AtomIndex,
    ) -> Result<(), ResidentStatelessBifFailure> {
        let reference = self.direct_process_bif_argument_word(&call, 0)?;
        let multi = scope
            .atom(&prepared.multi)
            .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
        let result = scope
            .atom(result)
            .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
        let continuation = if call.tail {
            None
        } else {
            Some(
                call.continuation_ip
                    .ok_or(ResidentStatelessBifFailure::StaleRequest)?,
            )
        };
        self.clear_materialized_process_bif_holder(&call)?;
        let caller = self
            .dispatch_module
            .replace(prepared.owner)
            .expect("a validated direct call retains its dispatch owner");
        if let Some(return_ip) = continuation {
            self.push_return_frame(ReturnFrame {
                return_ip,
                return_module: Some(caller),
                caller_y_top: self.y_top,
                caller_stack_words: self.stack_words,
                return_attachment: None,
                retained_y_ceiling: 0,
                native_caller: None,
                #[cfg(feature = "scoped-transaction-jit")]
                transaction_caller: false,
            });
        } else if let Some(frame) = self
            .call_stack
            .iter_mut()
            .rev()
            .find(|frame| frame.return_ip != TAIL_TRACE_RETURN_SENTINEL)
            && frame.return_ip != APPLY_FUN_RETURN_SENTINEL
            && frame.return_module.is_none()
        {
            // A local caller omits its return owner until a cross-module tail
            // transfer. Preserve it exactly as the ordinary tail dispatch does.
            frame.return_module = Some(caller);
        }
        if self.x_regs.len() < 3 {
            self.x_regs.resize(3, self.nil_word);
        }
        self.x_regs[..3].copy_from_slice(&[reference, multi, result]);
        self.gc_live_hint = None;
        self.ip = prepared.entry_ip;
        Ok(())
    }

    /// Reserve OTP's monitor-node fallback before any node watch can publish.
    #[doc(hidden)]
    pub fn prepare_direct_monitor_node_fallback(
        &mut self,
        call: &ResidentProcessBifCall,
    ) -> Result<PreparedResidentMonitorNodeFallback, ResidentStatelessBifFailure> {
        self.validate_direct_process_bif_call(call)?;
        if !matches!(call.argument_count, 2 | 3)
            || call.destination != Register::X(0)
            || !matches!(
                call.site,
                ResidentStatelessBifSite::CallExt
                    | ResidentStatelessBifSite::CallExtOnly
                    | ResidentStatelessBifSite::TailApply
                    | ResidentStatelessBifSite::NifStartBifIntercept
            )
            || self.direct_tail_return_pending
            || self.direct_tail_return_after_yielding
        {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        let module = AtomIndex::pack(Atom::known("erlang"), 0, 0);
        let target = self
            .module_table
            .as_ref()
            .and_then(|modules| modules.get(&module))
            .cloned()
            .ok_or(ResidentStatelessBifFailure::Dispatch)?;
        let owner = ExecutionModuleOwner::activated(target);
        let entry_ip = owner
            .dispatch_borrow()
            .resolve_exported_function(&Atom::known("dmonitor_node"), 3)
            .ok_or(ResidentStatelessBifFailure::Dispatch)?;
        if self.x_regs.len() < 3 {
            self.x_regs
                .try_reserve(3 - self.x_regs.len())
                .map_err(|_| ResidentStatelessBifFailure::DestinationReservation)?;
        }
        if !call.tail {
            self.try_reserve_return_frames(1)
                .map_err(|_| ResidentStatelessBifFailure::DestinationReservation)?;
        }
        Ok(PreparedResidentMonitorNodeFallback { owner, entry_ip })
    }

    /// Enter the activated preloaded `erlang:dmonitor_node/3` body with the
    /// original node, boolean, and options still rooted. The ordinary OTP call
    /// to `net_kernel:passive_cnct/1` owns waiting and its reinvocation; this
    /// redirect adds only the standard cross-module return frame.
    #[doc(hidden)]
    pub fn finish_direct_monitor_node_fallback(
        &mut self,
        call: ResidentProcessBifCall,
        prepared: PreparedResidentMonitorNodeFallback,
    ) -> Result<(), ResidentStatelessBifFailure> {
        let node = self.direct_process_bif_argument_word(&call, 0)?;
        let flag = self.direct_process_bif_argument_word(&call, 1)?;
        let options = if call.argument_count == 3 {
            self.direct_process_bif_argument_word(&call, 2)?
        } else {
            self.nil_word
        };
        let continuation = if call.tail {
            None
        } else {
            Some(
                call.continuation_ip
                    .ok_or(ResidentStatelessBifFailure::StaleRequest)?,
            )
        };
        self.clear_materialized_process_bif_holder(&call)?;
        let caller = self
            .dispatch_module
            .replace(prepared.owner)
            .expect("a validated direct call retains its dispatch owner");
        if let Some(return_ip) = continuation {
            self.push_return_frame(ReturnFrame {
                return_ip,
                return_module: Some(caller),
                caller_y_top: self.y_top,
                caller_stack_words: self.stack_words,
                return_attachment: None,
                retained_y_ceiling: 0,
                native_caller: None,
                #[cfg(feature = "scoped-transaction-jit")]
                transaction_caller: false,
            });
        } else if let Some(frame) = self
            .call_stack
            .iter_mut()
            .rev()
            .find(|frame| frame.return_ip != TAIL_TRACE_RETURN_SENTINEL)
            && frame.return_ip != APPLY_FUN_RETURN_SENTINEL
            && frame.return_module.is_none()
        {
            // A local caller omits its return owner until a cross-module tail
            // transfer. Preserve it exactly as the ordinary tail dispatch does.
            frame.return_module = Some(caller);
        }
        if self.x_regs.len() < 3 {
            self.x_regs.resize(3, self.nil_word);
        }
        self.x_regs[..3].copy_from_slice(&[node, flag, options]);
        self.gc_live_hint = None;
        self.ip = prepared.entry_ip;
        Ok(())
    }

    /// Publish a direct argument terminal before its effect becomes visible.
    #[doc(hidden)]
    pub fn finish_direct_process_bif_return_argument(
        &mut self,
        call: ResidentProcessBifCall,
        index: usize,
    ) -> Result<(), ResidentStatelessBifFailure> {
        let value = self.direct_process_bif_argument_word(&call, index)?;
        self.publish_direct_process_bif_word(&call, value)?;
        self.advance_direct_process_bif_call(&call)?;
        Ok(())
    }

    /// Publish one private built terminal before its effect becomes visible.
    #[doc(hidden)]
    pub fn finish_direct_process_bif_return_build(
        &mut self,
        call: ResidentProcessBifCall,
        result: dreamvm_gc::ProcessBuiltTerm,
    ) -> Result<(), ResidentStatelessBifFailure> {
        self.validate_direct_process_bif_call(&call)?;
        self.finish_validated_direct_process_bif_return_build(call, result)
    }

    pub(crate) fn finish_validated_direct_process_bif_return_build(
        &mut self,
        call: ResidentProcessBifCall,
        mut result: dreamvm_gc::ProcessBuiltTerm,
    ) -> Result<(), ResidentStatelessBifFailure> {
        let literal_area_admissions = result.take_literal_area_admission_custody();
        match call.prepared_destination {
            ResidentOperandDestination::X {
                index,
                required_len,
            } => {
                if self.x_regs.len() < required_len {
                    debug_assert!(self.x_regs.capacity() >= required_len);
                    self.x_regs.resize(required_len, self.nil_word);
                }
                let slot = self
                    .x_regs
                    .get_mut(index)
                    .ok_or(ResidentStatelessBifFailure::TerminalInstall)?;
                result.publish_into(slot);
            }
            ResidentOperandDestination::Y { physical_index } => {
                let slot = self
                    .y_stack
                    .get_mut(physical_index)
                    .ok_or(ResidentStatelessBifFailure::TerminalInstall)?;
                result.publish_into(slot);
            }
        }
        self.advance_validated_direct_process_bif_call(&call)?;
        drop(literal_area_admissions);
        Ok(())
    }

    pub(crate) fn prepare_fitting_direct_process_bif_return(
        &self,
        call: &ResidentProcessBifCall,
        owner: &ExecutionModuleDispatchBorrow,
        allow_tail_cursor: bool,
    ) -> Result<(), ResidentStatelessBifFailure> {
        self.validate_direct_process_bif_invocation(call, owner)?;
        let valid_tail = allow_tail_cursor
            && call.tail
            && call.continuation_ip.is_none()
            && matches!(
                call.site,
                ResidentStatelessBifSite::CallExtOnly
                    | ResidentStatelessBifSite::TailApply
                    | ResidentStatelessBifSite::NifStartBifIntercept
            )
            && !self.direct_tail_return_pending
            && !self.direct_tail_return_after_yielding;
        if !valid_tail
            && (call.tail
                || call.continuation_ip.is_none()
                || !matches!(
                    call.site,
                    ResidentStatelessBifSite::CallExt
                        | ResidentStatelessBifSite::Bif
                        | ResidentStatelessBifSite::GcBif
                ))
        {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        match call.prepared_destination {
            ResidentOperandDestination::X { required_len, .. }
                if self.x_regs.capacity() < required_len =>
            {
                Err(ResidentStatelessBifFailure::TerminalInstall)
            }
            ResidentOperandDestination::Y { physical_index }
                if physical_index >= self.y_stack.len() =>
            {
                Err(ResidentStatelessBifFailure::TerminalInstall)
            }
            _ => Ok(()),
        }
    }

    /// Validate a rootless atom terminal before an irreversible process effect.
    #[doc(hidden)]
    pub fn prepare_direct_process_bif_return_atom(
        &self,
        scope: &dreamvm_gc::ProcessTermScope<'_>,
        call: &ResidentProcessBifCall,
        atom: &dreamvm_term::AtomIndex,
    ) -> Result<(), ResidentStatelessBifFailure> {
        self.validate_direct_process_bif_call(call)?;
        scope
            .atom(atom)
            .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
        self.validate_direct_process_bif_immediate_destination(call)
    }

    /// Validate a rootless immediate terminal before an irreversible effect.
    #[doc(hidden)]
    pub fn prepare_direct_process_bif_return_immediate(
        &self,
        call: &ResidentProcessBifCall,
    ) -> Result<(), ResidentStatelessBifFailure> {
        self.validate_direct_process_bif_call(call)?;
        self.validate_direct_process_bif_immediate_destination(call)
    }

    fn validate_direct_process_bif_immediate_destination(
        &self,
        call: &ResidentProcessBifCall,
    ) -> Result<(), ResidentStatelessBifFailure> {
        match call.prepared_destination {
            ResidentOperandDestination::X { required_len, .. }
                if self.x_regs.capacity() < required_len =>
            {
                return Err(ResidentStatelessBifFailure::TerminalInstall);
            }
            ResidentOperandDestination::Y { physical_index }
                if physical_index >= self.y_stack.len() =>
            {
                return Err(ResidentStatelessBifFailure::TerminalInstall);
            }
            _ => {}
        }
        match call.site {
            ResidentStatelessBifSite::CallExt
            | ResidentStatelessBifSite::Bif
            | ResidentStatelessBifSite::GcBif
                if call.tail || call.continuation_ip.is_none() =>
            {
                Err(ResidentStatelessBifFailure::StaleRequest)
            }
            ResidentStatelessBifSite::CallExtOnly
            | ResidentStatelessBifSite::TailApply
            | ResidentStatelessBifSite::NifStartBifIntercept
                if !call.tail
                    || call.continuation_ip.is_some()
                    || self.direct_tail_return_pending
                    || self.direct_tail_return_after_yielding =>
            {
                Err(ResidentStatelessBifFailure::StaleRequest)
            }
            _ => Ok(()),
        }
    }

    /// Prepare one exact atom terminal before its process effect commits.
    ///
    /// # Errors
    ///
    /// Returns the unchanged call and its qualification failure.
    #[doc(hidden)]
    #[allow(clippy::result_large_err)]
    pub fn prepare_owned_direct_process_bif_atom(
        &self,
        scope: &dreamvm_gc::ProcessTermScope<'_>,
        call: ResidentProcessBifCall,
        atom: &dreamvm_term::AtomIndex,
    ) -> Result<PreparedDirectProcessBifAtom, (ResidentProcessBifCall, ResidentStatelessBifFailure)>
    {
        if let Err(error) = self.prepare_direct_process_bif_return_atom(scope, &call, atom) {
            return Err((call, error));
        }
        let value = scope
            .atom(atom)
            .expect("the prequalified atom remains in the same scope");
        Ok(PreparedDirectProcessBifAtom { call, value })
    }

    /// Publish a prepared atom and advance its original call after the effect.
    ///
    /// # Panics
    ///
    /// Panics if the prequalified call or destination changed during the
    /// nonyielding effect transaction.
    #[doc(hidden)]
    pub fn finish_prepared_direct_process_bif_atom(
        &mut self,
        prepared: PreparedDirectProcessBifAtom,
    ) {
        self.publish_validated_direct_process_bif_word(&prepared.call, prepared.value)
            .expect("the prequalified result destination remains valid");
        self.advance_validated_direct_process_bif_call(&prepared.call)
            .expect("the prequalified continuation remains valid");
    }

    /// Publish one owner-local canonical atom without opening a root inventory.
    #[doc(hidden)]
    pub fn finish_direct_process_bif_return_atom(
        &mut self,
        scope: &dreamvm_gc::ProcessTermScope<'_>,
        call: ResidentProcessBifCall,
        atom: &dreamvm_term::AtomIndex,
    ) -> Result<(), ResidentStatelessBifFailure> {
        let value = scope
            .atom(atom)
            .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
        self.publish_direct_process_bif_word(&call, value)?;
        self.advance_direct_process_bif_call(&call)?;
        Ok(())
    }

    /// Commit the selected self-GC result before collecting its caller.
    ///
    /// A successful external call returns only X0. OTP's synchronous
    /// `erlang:garbage_collect/2` wrapper leaves its dead option record above
    /// that return slot. Retire those X values at this validated call terminal,
    /// while inline opcodes and materialized operands retain their own roots.
    #[doc(hidden)]
    pub fn finish_direct_self_gc_return_atom(
        &mut self,
        scope: &dreamvm_gc::ProcessTermScope<'_>,
        call: ResidentProcessBifCall,
        atom: &dreamvm_term::AtomIndex,
    ) -> Result<(), ResidentStatelessBifFailure> {
        let retire_x = matches!(
            call.site,
            ResidentStatelessBifSite::CallExt
                | ResidentStatelessBifSite::CallExtOnly
                | ResidentStatelessBifSite::TailApply
        ) && call.destination == Register::X(0)
            && call.materialized_target.is_none();
        self.finish_direct_process_bif_return_atom(scope, call, atom)?;
        if retire_x {
            self.x_regs[1..].fill(self.nil_word);
        }
        Ok(())
    }

    /// Publish one projected small integer through the current owner scope.
    #[doc(hidden)]
    pub fn finish_direct_process_bif_return_small(
        &mut self,
        scope: &dreamvm_gc::ProcessTermScope<'_>,
        call: ResidentProcessBifCall,
        small: i64,
    ) -> Result<(), ResidentStatelessBifFailure> {
        let value = scope
            .small(small)
            .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
        self.publish_direct_process_bif_word(&call, value)?;
        self.advance_direct_process_bif_call(&call)?;
        Ok(())
    }

    /// Publish this process's borrowed PID under the destination owner's VM.
    #[doc(hidden)]
    pub fn finish_direct_process_bif_return_current_pid(
        &mut self,
        scope: &dreamvm_gc::ProcessTermScope<'_>,
        call: ResidentProcessBifCall,
    ) -> Result<(), ResidentStatelessBifFailure> {
        let value = scope
            .local_pid(&self.pid)
            .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
        self.publish_direct_process_bif_word(&call, value)?;
        self.advance_direct_process_bif_call(&call)?;
        Ok(())
    }

    /// Publish projected nil through the current owner scope.
    #[doc(hidden)]
    pub fn finish_direct_process_bif_return_nil(
        &mut self,
        scope: &dreamvm_gc::ProcessTermScope<'_>,
        call: ResidentProcessBifCall,
    ) -> Result<(), ResidentStatelessBifFailure> {
        self.publish_direct_process_bif_word(&call, scope.nil())?;
        self.advance_direct_process_bif_call(&call)?;
        Ok(())
    }

    /// Select the prevalidated direct guard branch.
    #[doc(hidden)]
    pub fn finish_direct_process_bif_guard_failure(
        &mut self,
        call: ResidentProcessBifCall,
    ) -> Result<(), ResidentStatelessBifFailure> {
        self.validate_direct_process_bif_call(&call)?;
        let failure_ip = call
            .failure_ip
            .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
        self.clear_materialized_process_bif_holder(&call)?;
        self.ip = failure_ip;
        Ok(())
    }

    /// Install one direct exception terminal without advancing its call site.
    #[doc(hidden)]
    pub fn finish_direct_process_bif_exception(
        &mut self,
        call: ResidentProcessBifCall,
        exception: ResidentException,
    ) -> Result<(), ResidentStatelessBifFailure> {
        self.validate_direct_process_bif_call(&call)?;
        if call.has_failure_branch() {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        self.clear_materialized_process_bif_holder(&call)?;
        self.install_resident_exception(exception);
        Ok(())
    }

    /// Arm one direct process-BIF continuation before its future is visible.
    ///
    /// The issuing IP, saved destination, tail return, and dispatch borrow stay
    /// private until the future's resume recipe commits a terminal. Rejection
    /// returns the intact call so the scheduler can retire it without losing
    /// executable ownership.
    #[doc(hidden)]
    pub fn arm_direct_process_bif_trap(
        &mut self,
        call: ResidentProcessBifCall,
    ) -> Result<(), (ResidentStatelessBifFailure, ResidentProcessBifCall)> {
        if let Err(failure) = self.validate_direct_process_bif_call(&call) {
            return Err((failure, call));
        }
        let site_is_valid = match call.site {
            ResidentStatelessBifSite::CallExt => !call.tail && call.destination == Register::X(0),
            ResidentStatelessBifSite::CallExtOnly
            | ResidentStatelessBifSite::TailApply
            | ResidentStatelessBifSite::NifStartBifIntercept => {
                call.tail && call.destination == Register::X(0)
            }
            ResidentStatelessBifSite::Bif | ResidentStatelessBifSite::GcBif => false,
        };
        let destination_is_valid =
            self.prepared_operand_destination_matches(call.destination, call.prepared_destination);
        if self.cold.parked_direct_process_bif_trap.is_some()
            || self.direct_tail_return_pending
            || self.direct_tail_return_after_yielding
            || call.has_failure_branch()
            || (call.tail && call.continuation_ip.is_some())
            || (!call.tail && call.continuation_ip.is_none())
            || call.failure_ip.is_some()
            || !site_is_valid
            || !destination_is_valid
        {
            return Err((ResidentStatelessBifFailure::StaleRequest, call));
        }
        self.cold.ensure_mut().parked_direct_process_bif_trap = Some(
            ParkedResidentProcessBifTrap::new_boxed(ParkedResidentProcessBifTrapInner {
                call,
                stage: ParkedResidentProcessBifTrapStage::Awaiting,
                fallback: None,
            }),
        );
        Ok(())
    }

    /// Whether one direct process-BIF future retains its lexical continuation.
    #[doc(hidden)]
    #[must_use]
    pub fn has_parked_direct_process_bif_trap(&self) -> bool {
        self.cold
            .parked_direct_process_bif_trap
            .as_ref()
            .is_some_and(|holder| {
                !matches!(
                    holder.stage,
                    ParkedResidentProcessBifTrapStage::BeforeBody
                        | ParkedResidentProcessBifTrapStage::Declined
                )
            })
    }

    /// Withdraw an unpublished direct process-BIF continuation.
    ///
    /// This is the paired terminal when future publication or a later effect
    /// commit is refused. A destination that already committed must instead be
    /// consumed through [`Self::finish_parked_direct_process_bif_resume`].
    #[doc(hidden)]
    pub fn abort_parked_direct_process_bif_trap(&mut self) -> bool {
        let Some(holder) = self.cold.parked_direct_process_bif_trap.as_ref() else {
            return false;
        };
        assert_eq!(
            holder.stage,
            ParkedResidentProcessBifTrapStage::Awaiting,
            "a committed process-BIF destination cannot be aborted"
        );
        if let Some(cold) = self.cold.as_mut_opt() {
            drop(cold.parked_direct_process_bif_trap.take());
        }
        true
    }

    /// Publish a committed trap result into its saved direct destination.
    ///
    /// Generic native and fiber traps retain their X0 destination. A direct
    /// process BIF consumes its exact prepared X0 destination and only then
    /// exposes its ordinary IP or tail-return continuation.
    #[doc(hidden)]
    pub fn publish_parked_trap_return_build(&mut self, result: dreamvm_gc::ProcessBuiltTerm) {
        if let Some(holder) = self.cold.parked_direct_process_bif_trap.as_ref() {
            assert_eq!(
                holder.stage,
                ParkedResidentProcessBifTrapStage::Awaiting,
                "one process-BIF resume recipe publishes one destination terminal"
            );
            assert!(
                self.validate_direct_process_bif_call(&holder.call).is_ok(),
                "a parked direct process-BIF return retains its exact executable generation"
            );
        }
        let mut result = result;
        let literal_area_admissions = result.take_literal_area_admission_custody();
        let Self {
            x_regs,
            ip,
            cold,
            direct_tail_return_pending,
            ..
        } = self;
        let Some(holder) = cold
            .as_mut_opt()
            .and_then(|cold| cold.parked_direct_process_bif_trap.as_mut())
        else {
            result.publish_into(
                x_regs
                    .first_mut()
                    .expect("a BEAM interpreter always allocates X0"),
            );
            drop(literal_area_admissions);
            return;
        };
        let tail = holder.call.tail;
        let continuation_ip = if tail {
            0
        } else {
            holder
                .call
                .continuation_ip
                .expect("a prevalidated non-tail call retains its continuation")
        };
        let slot = x_regs
            .first_mut()
            .expect("a prevalidated direct process-BIF trap retains X0");
        result.publish_into(slot);
        holder.stage = ParkedResidentProcessBifTrapStage::Returned;
        if tail {
            *direct_tail_return_pending = true;
        } else {
            *ip = continuation_ip;
        }
        drop(literal_area_admissions);
    }

    /// Publish a completed trap exception against its saved direct call.
    #[doc(hidden)]
    pub fn publish_parked_trap_exception(&mut self, exception: ResidentException) {
        if let Some(holder) = self.cold.parked_direct_process_bif_trap.as_ref() {
            assert_eq!(
                holder.stage,
                ParkedResidentProcessBifTrapStage::Awaiting,
                "one process-BIF resume recipe publishes one destination terminal"
            );
            assert!(
                self.validate_direct_process_bif_call(&holder.call).is_ok(),
                "a parked direct process-BIF exception retains its exact executable generation"
            );
            assert!(!holder.call.has_failure_branch());
        }
        let Self {
            exception: destination,
            cold,
            ..
        } = self;
        assert!(
            destination.is_none(),
            "resident exception publication cannot overwrite a live holder"
        );
        *destination = Some(exception);
        if let Some(holder) = cold
            .as_mut_opt()
            .and_then(|cold| cold.parked_direct_process_bif_trap.as_mut())
        {
            holder.stage = ParkedResidentProcessBifTrapStage::Raised;
        }
    }

    /// Validate and consume the direct holder paired with one consumed future.
    ///
    /// Failed and unattempted recipes retire the still-unpublished call.
    /// Successful latches must match the exact destination stage that already
    /// committed. The generic native/fiber path reports `Ok(false)`.
    #[doc(hidden)]
    pub fn validate_parked_direct_process_bif_resume(
        &self,
        terminal: dreamvm_error::ResumeContextTerminal,
    ) -> Result<bool, ResidentStatelessBifFailure> {
        let Some(holder) = self.cold.parked_direct_process_bif_trap.as_ref() else {
            return Ok(false);
        };
        use dreamvm_error::ResumeContextTerminal as Terminal;
        if !matches!(
            (holder.stage, terminal),
            (
                ParkedResidentProcessBifTrapStage::Awaiting,
                Terminal::Failed
            ) | (
                ParkedResidentProcessBifTrapStage::Awaiting,
                Terminal::Unattempted
            ) | (
                ParkedResidentProcessBifTrapStage::Returned,
                Terminal::Returned
            ) | (ParkedResidentProcessBifTrapStage::Raised, Terminal::Raised)
                | (
                    ParkedResidentProcessBifTrapStage::RustlerReady,
                    Terminal::Continued
                )
        ) {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        Ok(true)
    }

    /// Validate the exact unpublished direct destination for one trap return.
    ///
    /// A purpose-specific trap destination must validate while the holder is
    /// still `Awaiting`: result publication is the operation that advances it
    /// to `Returned`. The generic resume validator intentionally accepts a
    /// successful return only after that publication and therefore cannot be
    /// used at this prepublication boundary.
    #[doc(hidden)]
    pub fn validate_parked_direct_process_bif_return_prepublication(
        &self,
    ) -> Result<bool, ResidentStatelessBifFailure> {
        let Some(holder) = self.cold.parked_direct_process_bif_trap.as_ref() else {
            return Ok(false);
        };
        if holder.stage != ParkedResidentProcessBifTrapStage::Awaiting
            || self.validate_direct_process_bif_call(&holder.call).is_err()
            || !self.prepared_operand_destination_matches(
                holder.call.destination,
                holder.call.prepared_destination,
            )
            || self.direct_tail_return_pending
            || self.direct_tail_return_after_yielding
        {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        Ok(true)
    }

    /// Consume one previously validated direct process-BIF resume terminal.
    ///
    /// The scheduler calls this only while retaining the same resident lease
    /// that performed terminal validation and publication. The take itself is
    /// infallible so no assertion can unwind after a result or exception has
    /// become visible.
    #[doc(hidden)]
    pub fn finish_parked_direct_process_bif_resume(&mut self) -> bool {
        self.cold
            .as_mut_opt()
            .and_then(|cold| cold.parked_direct_process_bif_trap.take())
            .is_some()
    }

    /// Install one direct yielding continuation over the existing X prefix.
    #[doc(hidden)]
    pub fn finish_direct_process_bif_yielding(
        &mut self,
        call: ResidentProcessBifCall,
        start: dreamvm_error::YieldingBifStart,
    ) -> Result<usize, ResidentStatelessBifFailure> {
        self.validate_direct_process_bif_call(&call)?;
        let saved_argument_register_count = call.argument_count;
        self.install_yielding_bif_from_x_prefix(start, call.argument_count)
            .map_err(|_| ResidentStatelessBifFailure::YieldingAdmission)?;
        self.yielding_bif_dst = call.destination;
        self.yielding_bif_fail = call.fail;
        if call.tail {
            self.validate_direct_process_bif_call(&call)?;
            if self.direct_tail_return_pending || self.direct_tail_return_after_yielding {
                return Err(ResidentStatelessBifFailure::StaleRequest);
            }
            self.direct_tail_return_after_yielding = true;
            self.record_saved_otp_argument_register_count(saved_argument_register_count);
            Ok(self.ip)
        } else {
            let next_ip = self.advance_direct_process_bif_call(&call)?;
            self.record_saved_otp_argument_register_count(saved_argument_register_count);
            Ok(next_ip)
        }
    }
}
