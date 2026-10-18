//! Stateless BIF argument preparation.

use crate::*;

// Preserve inline scheduler handoffs without allocating on the Err path.
#[allow(clippy::result_large_err)]
impl<P: SchedulingPolicy> ProcessImpl<P> {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn validate_resident_stateless_bif_replay(
        &self,
        target: ResidentBifTarget,
        site: ResidentStatelessBifSite,
        destination: Register,
        fail: Label,
        tail: bool,
        owner: &ExecutionModuleDispatchBorrow,
        argument_count: usize,
    ) -> Result<(), InterpError> {
        let holder = self
            .resident_stateless_bif
            .as_ref()
            .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
        if holder.resume_ip == self.ip
            && holder.target == target
            && holder.site == site
            && holder.destination == destination
            && holder.fail == fail
            && holder.tail == tail
            && holder.owner.same_dispatch_owner(owner)
            && holder.arguments.len() == argument_count
            && (holder.terminal.is_some()
                || (matches!(holder.target, ResidentBifTarget::InlineProcessBif(_))
                    && holder.literals_ready))
        {
            Ok(())
        } else {
            Err(ResidentStatelessBifFailure::StaleRequest.into())
        }
    }

    pub(crate) fn publish_resident_stateless_bif_inline_admission(
        &mut self,
        request: &mut ResidentStatelessBifRequest,
    ) -> Result<(), ResidentStatelessBifFailure> {
        let Some(admission) = request.inline_admission.as_ref() else {
            return Ok(());
        };
        if self.resident_stateless_bif.is_some()
            || request.site != ResidentStatelessBifSite::CallExt
            || request.tail
            || request.resume_ip != self.ip
            || admission.arguments.len() > self.x_regs.len()
            || admission
                .arguments
                .iter()
                .any(|word| *word != self.nil_word)
        {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        let mut admission = request
            .inline_admission
            .take()
            .expect("the validated inline admission remains request-owned");
        admission
            .arguments
            .copy_from_slice(&self.x_regs[..admission.arguments.len()]);
        let ResidentStatelessBifInlineAdmission {
            mut owner,
            retirement,
            arguments,
            trace_session_retirement,
            retirement_incident,
        } = admission;
        owner.install(ResidentStatelessBifCohort {
            trace_session_retirement,
            retirement_incident,
            retirement: Some(retirement),
            generation: request.generation,
            resume_ip: request.resume_ip,
            target: request.target,
            site: request.site,
            destination: request.destination,
            fail: request.fail,
            tail: request.tail,
            owner: request.owner.shared(),
            arguments,
            literals_ready: request.literal_slots.is_empty(),
            opcode_paid: false,
            prebody_request: None,
            init_get_argument: None,
            config_fd: None,
            code_atomic_load: None,
            remote_flag: None,
            system_info_sequential_tracer: None,
            system_logger_next: None,
            net_kernel_result: None,
            compatibility_build: None,
            init_notification: None,
            runtime_debugger_notify: None,
            make_fun3: None,
            data_construction: None,
            binary_match: None,
            erl_debugger_breakpoint: None,
            result: self.nil_word,
            exception: None,
            terminal: None,
            once_terminal: None,
        });
        self.resident_stateless_bif = Some(owner);
        Ok(())
    }

    pub(crate) fn try_finish_inline_stateless_bif_rootless_return(
        &mut self,
        request: &mut ResidentStatelessBifRequest,
        invocation: &ResidentStatelessBifInvocation,
        prepared_fixed_atom: Option<&(erly_symbols::Atom, dreamvm_term::ExecutionWord)>,
        context: &dreamvm_process::ProcessTermContext<'_>,
    ) -> bool {
        let Some(admission) = request.inline_admission.as_ref() else {
            return false;
        };
        if request.site != ResidentStatelessBifSite::CallExt
            || request.tail
            || request.resume_ip != self.ip
            || self.resident_stateless_bif.is_some()
            || self.stateless_vacant.is_some()
            || !admission.is_rootless_and_unmodified(self.nil_word)
        {
            return false;
        }
        let ResidentStatelessBifInvocation::Synchronous {
            terminal,
            retained_pins,
        } = invocation
        else {
            return false;
        };
        if !retained_pins.is_empty() {
            return false;
        }
        let result = match terminal {
            ResidentStatelessBifStagedTerminal::ReturnArgument(index) => admission
                .arguments
                .get(*index)
                .and_then(|_| self.x_regs.get(*index))
                .copied(),
            ResidentStatelessBifStagedTerminal::ReturnSmall(value) => {
                context.small_word(*value).ok()
            }
            ResidentStatelessBifStagedTerminal::ReturnAtom(atom) => prepared_fixed_atom
                .filter(|(prepared, _)| prepared == atom)
                .map(|(_, word)| *word),
            ResidentStatelessBifStagedTerminal::ReturnNil => Some(self.nil_word),
            _ => None,
        };
        let Some(result) = result else {
            return false;
        };
        if self
            .write_process_word(request.destination, result)
            .is_err()
        {
            return false;
        }
        let admission = request
            .inline_admission
            .take()
            .expect("the rootless admission remains request-owned through publication");
        assert!(self.stateless_vacant.is_none());
        self.stateless_vacant = Some(admission.into_vacant_storage());
        true
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn reserve_resident_stateless_bif(
        &mut self,
        target: ResidentBifTarget,
        site: ResidentStatelessBifSite,
        destination: Register,
        fail: Label,
        tail: bool,
        owner: ExecutionModuleDispatchBorrow,
        arguments: Vec<ProcessWord>,
        activated: Vec<ResidentActivatedOperandCoordinate>,
        literal_slots: Vec<usize>,
        init_get_argument: Option<InitGetArgumentAnswer>,
    ) -> Result<(), InterpError> {
        let resume_ip = self.ip;
        if self.resident_stateless_bif.is_some() {
            return self.validate_resident_stateless_bif_replay(
                target,
                site,
                destination,
                fail,
                tail,
                &owner,
                arguments.len(),
            );
        }
        if arguments.capacity() != arguments.len()
            || activated.capacity() != activated.len()
            || literal_slots.capacity() != literal_slots.len()
        {
            return Err(ResidentStatelessBifFailure::HolderAllocation.into());
        }
        let (mut admitted, retirement) = match self.stateless_vacant.take() {
            Some(storage) => storage.into_admission()?,
            None => ResidentStatelessBifOwner::try_admit()?,
        };
        self.reserve_operand_destination(destination)
            .map_err(|_| ResidentStatelessBifFailure::DestinationReservation)?;
        let generation = self
            .next_resident_stateless_bif_generation
            .ok_or(ResidentStatelessBifFailure::GenerationExhausted)?;
        self.next_resident_stateless_bif_generation = generation
            .get()
            .checked_add(1)
            .and_then(core::num::NonZeroU64::new);
        admitted.install(ResidentStatelessBifCohort {
            trace_session_retirement: Vec::new(),
            retirement_incident: None,
            retirement: Some(retirement),
            generation,
            resume_ip,
            target,
            site,
            destination,
            fail,
            tail,
            owner: owner.shared(),
            arguments: arguments.into_boxed_slice(),
            literals_ready: literal_slots.is_empty(),
            opcode_paid: false,
            prebody_request: None,
            init_get_argument,
            config_fd: None,
            code_atomic_load: None,
            remote_flag: None,
            system_info_sequential_tracer: None,
            system_logger_next: None,
            net_kernel_result: None,
            compatibility_build: None,
            init_notification: None,
            runtime_debugger_notify: None,
            make_fun3: None,
            data_construction: None,
            binary_match: None,
            erl_debugger_breakpoint: None,
            result: self.nil_word,
            exception: None,
            terminal: None,
            once_terminal: None,
        });
        self.resident_stateless_bif = Some(admitted);
        Err(InterpError::StatelessBifDispatchRequested {
            request: ResidentStatelessBifRequest {
                generation,
                resume_ip,
                target,
                site,
                destination,
                fail,
                tail,
                owner,
                activated: activated.into_boxed_slice(),
                literal_slots: literal_slots.into_boxed_slice(),
                inline_admission: None,
                _thread_bound: core::marker::PhantomData,
            },
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn prepare_resident_stateless_operand_iter<I>(
        &mut self,
        target: ResidentBifTarget,
        site: ResidentStatelessBifSite,
        destination: Register,
        fail: Label,
        tail: bool,
        owner: ExecutionModuleDispatchBorrow,
        operands: I,
        immediate: Option<&LiteralImmediateResolver<'_>>,
    ) -> Result<(), InterpError>
    where
        I: ExactSizeIterator + Clone,
        I::Item: std::borrow::Borrow<Operand>,
    {
        if self.resident_stateless_bif.is_some() {
            return self.validate_resident_stateless_bif_replay(
                target,
                site,
                destination,
                fail,
                tail,
                &owner,
                operands.len(),
            );
        }
        let mut arguments = self
            .stateless_vacant
            .as_mut()
            .and_then(|storage| storage.take_arguments(operands.len()))
            .unwrap_or_default();
        arguments
            .try_reserve_exact(operands.len())
            .map_err(|_| ResidentStatelessBifFailure::HolderAllocation)?;
        if arguments.capacity() != operands.len() {
            return Err(ResidentStatelessBifFailure::HolderAllocation.into());
        }
        // The same scoped resolver is pure across this preparation. Reserve
        // only coordinates that the holder will actually retain.
        let literal_count = operands
            .clone()
            .filter(
                |operand| match std::borrow::Borrow::<Operand>::borrow(operand) {
                    Operand::Literal(value) => immediate
                        .and_then(|resolve| resolve(value.as_ref()))
                        .is_none(),
                    Operand::Register(_) => false,
                },
            )
            .count();
        let mut activated = Vec::new();
        activated
            .try_reserve_exact(literal_count)
            .map_err(|_| ResidentStatelessBifFailure::HolderAllocation)?;
        let mut literal_slots = Vec::new();
        literal_slots
            .try_reserve_exact(literal_count)
            .map_err(|_| ResidentStatelessBifFailure::HolderAllocation)?;
        if activated.capacity() != literal_count || literal_slots.capacity() != literal_count {
            return Err(ResidentStatelessBifFailure::HolderAllocation.into());
        }
        for (ordinal, operand) in operands.enumerate() {
            match std::borrow::Borrow::<Operand>::borrow(&operand) {
                Operand::Register(Register::X(index)) => {
                    let register = *index;
                    let index = usize::from(register);
                    if index < self.x_regs.len() {
                        arguments.push(self.x_regs[index]);
                    } else if index < X_REG_COUNT {
                        arguments.push(self.nil_word);
                    } else {
                        return Err(InterpError::RegisterOutOfBounds {
                            reg: Register::X(register),
                        });
                    }
                }
                Operand::Register(Register::Y(index)) => {
                    let register = *index;
                    let index = usize::from(register);
                    if index >= self.y_top {
                        return Err(InterpError::RegisterOutOfBounds {
                            reg: Register::Y(register),
                        });
                    }
                    arguments.push(self.y_stack[self.y_top - 1 - index]);
                }
                Operand::Literal(value) => {
                    if let Some(word) = immediate.and_then(|resolve| resolve(value.as_ref())) {
                        arguments.push(word);
                        continue;
                    }
                    arguments.push(self.nil_word);
                    activated.push(ResidentActivatedOperandCoordinate {
                        owner: ResidentActivatedOperandOwner::Execution,
                        value: **value,
                    });
                    literal_slots.push(ordinal);
                }
            }
        }
        self.reserve_resident_stateless_bif(
            target,
            site,
            destination,
            fail,
            tail,
            owner,
            arguments,
            activated,
            literal_slots,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn prepare_resident_stateless_operands(
        &mut self,
        target: ResidentBifTarget,
        site: ResidentStatelessBifSite,
        destination: Register,
        fail: Label,
        tail: bool,
        owner: ExecutionModuleDispatchBorrow,
        operands: &[Operand],
    ) -> Result<(), InterpError> {
        self.prepare_resident_stateless_operand_iter(
            target,
            site,
            destination,
            fail,
            tail,
            owner,
            operands.iter(),
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn prepare_resident_stateless_bif_operands(
        &mut self,
        bif: BifRef,
        site: ResidentStatelessBifSite,
        destination: Register,
        fail: Label,
        tail: bool,
        owner: ExecutionModuleDispatchBorrow,
        operands: &[Operand],
        immediate: Option<&LiteralImmediateResolver<'_>>,
    ) -> Result<(), InterpError> {
        self.prepare_resident_stateless_operand_iter(
            ResidentBifTarget::Stateless(bif),
            site,
            destination,
            fail,
            tail,
            owner,
            operands.iter(),
            immediate,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn prepare_resident_inline_process_bif_operands(
        &mut self,
        bif: dreamvm_process::ProcessBifIndex,
        site: ResidentStatelessBifSite,
        destination: Register,
        fail: Label,
        owner: ExecutionModuleDispatchBorrow,
        operands: &[Operand],
    ) -> Result<(), InterpError> {
        if !matches!(
            site,
            ResidentStatelessBifSite::Bif | ResidentStatelessBifSite::GcBif
        ) {
            return Err(ResidentStatelessBifFailure::StaleRequest.into());
        }
        self.prepare_resident_stateless_operands(
            ResidentBifTarget::InlineProcessBif(bif),
            site,
            destination,
            fail,
            false,
            owner,
            operands,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn prepare_resident_process_dictionary_operands(
        &mut self,
        bif: BifRef,
        operation: ProcessDictionaryOperation,
        site: ResidentStatelessBifSite,
        destination: Register,
        fail: Label,
        tail: bool,
        owner: ExecutionModuleDispatchBorrow,
        operands: &[Operand],
    ) -> Result<(), InterpError> {
        if operands.len() != operation.arity() {
            return Err(ResidentStatelessBifFailure::InvalidProcessDictionaryRoute.into());
        }
        self.prepare_resident_stateless_operands(
            ResidentBifTarget::ProcessDictionary { bif, operation },
            site,
            destination,
            fail,
            tail,
            owner,
            operands,
        )
    }

    pub(crate) fn prepare_resident_make_fun3(
        &mut self,
        destination: Register,
        owner: ExecutionModuleDispatchBorrow,
        environment: &[Operand],
        answer: ResidentMakeFun3Answer,
    ) -> Result<(), InterpError> {
        let result = self.prepare_resident_stateless_operands(
            ResidentBifTarget::MakeFun3,
            ResidentStatelessBifSite::Bif,
            destination,
            Label::NO_FAIL,
            false,
            owner,
            environment,
        );
        if matches!(
            &result,
            Err(InterpError::StatelessBifDispatchRequested { .. })
        ) {
            self.resident_stateless_bif
                .as_mut()
                .expect("the make_fun3 request installs its holder")
                .make_fun3 = Some(answer);
        }
        result
    }

    /// Complete a fitting original Cons, or promote into its canonical holder.
    ///
    /// The saved dispatch owner and original registers remain the only sources.
    /// No callback or moving installation is allowed before promotion.
    ///
    /// # Errors
    /// Rejects stale coordinates, invalid sources, or canonical preparation.
    #[doc(hidden)]
    pub(crate) fn try_running_put_list(
        &mut self,
        owner: &ActivatedExecutionModule,
        request: &ResidentPutListRequest,
        heap: &dreamvm_process::ProcessTermContext<'_>,
        lease: &SchedulerTermLease,
        identity_domain: &dreamvm_term::VmIdentityDomain,
        mut resolve_atom: impl dreamvm_term::AtomResolver,
    ) -> Result<bool, InterpError> {
        if self.next_resident_stateless_bif_generation != Some(request.generation)
            || self.ip != request.resume_ip
            || self.resident_stateless_bif.is_some()
        {
            return Err(ResidentStatelessBifFailure::StaleRequest.into());
        }
        let instruction = owner
            .module()
            .instructions
            .get(request.resume_ip)
            .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
        let Instruction::PutList { head, tail, dst } = instruction else {
            return Err(ResidentStatelessBifFailure::StaleRequest.into());
        };
        if *dst != request.destination
            || [
                ResidentPutListOperand::from_operand(head),
                ResidentPutListOperand::from_operand(tail),
            ] != request.operands
        {
            return Err(ResidentStatelessBifFailure::StaleRequest.into());
        }
        let fitting = owner.belongs_to_vm(identity_domain)
            && !request.operands.iter().any(|operand| {
                matches!(
                    operand,
                    ResidentPutListOperand::Literal(ModuleValue::Image(_))
                )
            });
        if fitting {
            let mut destination = None;
            let built = heap
                .try_rooted_cons_build(lease, |loan| -> Result<_, InterpError> {
                    let mut words = [loan.nil(); 2];
                    for (ordinal, operand) in request.operands.iter().enumerate() {
                        if let ResidentPutListOperand::Register(register) = operand {
                            let word = self.resident_process_word(*register)?;
                            words[ordinal] = loan
                                .qualify_register(word)
                                .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                        }
                    }
                    destination = Some(
                        self.reserve_operand_destination(request.destination)
                            .map_err(|_| ResidentStatelessBifFailure::DestinationReservation)?,
                    );
                    // Prepare all scalar literals before destination admission and
                    // atom resolution, matching the original portable plan order.
                    for (ordinal, operand) in request.operands.iter().enumerate() {
                        if let ResidentPutListOperand::Literal(value) = operand {
                            words[ordinal] = match value {
                                ModuleValue::Small(value) => loan
                                    .small(*value)
                                    .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?,
                                ModuleValue::Nil => loan.nil(),
                                ModuleValue::Atom(index) => {
                                    owner
                                        .atom(*index)
                                        .ok_or(ResidentStatelessBifFailure::TerminalInstall)?;
                                    loan.nil()
                                }
                                ModuleValue::Image(_) => {
                                    return Err(ResidentStatelessBifFailure::TerminalInstall.into());
                                }
                            };
                        }
                    }
                    loan.validate_publication()
                        .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                    for (ordinal, operand) in request.operands.iter().enumerate() {
                        if let ResidentPutListOperand::Literal(ModuleValue::Atom(index)) = operand {
                            let atom = owner
                                .atom(*index)
                                .expect("literal atom was validated before destination admission");
                            words[ordinal] = loan
                                .resolve_atom(atom.atom().clone(), &mut resolve_atom)
                                .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                        }
                    }
                    Ok(words)
                })
                .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)??;
            if let Some(built) = built {
                built.publish_into(self.prepared_operand_destination_slot(
                    destination.expect("prepared cons destination"),
                ));
                self.next_resident_stateless_bif_generation = request
                    .generation
                    .get()
                    .checked_add(1)
                    .and_then(core::num::NonZeroU64::new);
                self.ip += 1;
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Settle the original construction through its current heap, or retain
    /// complete original inputs in the canonical fallback holder.
    /// # Errors
    /// Returns stale coordinates, preparation or source qualification refusal.
    #[doc(hidden)]
    pub fn settle_running_put_list(
        &mut self,
        request: ResidentPutListRequest,
        heap: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &SchedulerTermLease,
        identity_domain: &dreamvm_term::VmIdentityDomain,
        resolve_atom: impl dreamvm_term::AtomResolver,
    ) -> Result<Option<ResidentStatelessBifRequest>, InterpError> {
        let owner = self
            .dispatch_module
            .as_ref()
            .ok_or(ResidentStatelessBifFailure::StaleRequest)?
            .dispatch_borrow();
        let fitting = {
            let terms = dreamvm_process::ProcessTermContext::new(heap);
            self.try_running_put_list(
                owner.activated_module(),
                &request,
                &terms,
                lease,
                identity_domain,
                resolve_atom,
            )
        };
        if fitting? {
            // The scheduler received an uncharged construction request. Direct
            // dispatch uses the same fitting operation with its original paid debit.
            let cost = P::CostModel::cost(&owner.module().instructions[request.resume_ip]);
            self.fcalls = self.fcalls.saturating_sub(cost as i32);
            return Ok(None);
        }
        // The failed fitting attempt publishes nothing. Canonical admission
        // consumes the same still-available nonce and inventories original inputs.
        let owner = self
            .dispatch_module
            .as_ref()
            .expect("validated original module")
            .dispatch_borrow();
        let Instruction::PutList { head, tail, .. } = &owner.instructions[request.resume_ip] else {
            unreachable!("validated PutList opcode");
        };
        match self.prepare_resident_data_construction(
            request.destination,
            owner.shared(),
            [head, tail].into_iter(),
            ResidentDataConstructionAnswer::Cons,
            None,
        ) {
            Err(InterpError::StatelessBifDispatchRequested { request }) => Ok(Some(request)),
            Err(error) => Err(error),
            Ok(()) => Err(ResidentStatelessBifFailure::StaleRequest.into()),
        }
    }

    /// Complete a fitting original tuple, or promote into its canonical holder.
    ///
    /// The saved opcode owner and original registers retain every input. A tail
    /// miss retires only its nonowning coordinates and prepared scalar recipe
    /// before canonical admission; no moving installation precedes promotion.
    ///
    /// # Errors
    /// Rejects stale coordinates, invalid sources, or canonical preparation.
    #[doc(hidden)]
    pub(crate) fn try_running_put_tuple(
        &mut self,
        owner: &ActivatedExecutionModule,
        request: &ResidentPutTupleRequest,
        heap: &dreamvm_process::ProcessTermContext<'_>,
        lease: &SchedulerTermLease,
        identity_domain: &dreamvm_term::VmIdentityDomain,
        mut resolve_atom: impl dreamvm_term::AtomResolver,
    ) -> Result<bool, InterpError> {
        if self.next_resident_stateless_bif_generation != Some(request.generation)
            || self.ip != request.resume_ip
            || self.resident_stateless_bif.is_some()
        {
            return Err(ResidentStatelessBifFailure::StaleRequest.into());
        }
        let instruction = owner
            .module()
            .instructions
            .get(request.resume_ip)
            .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
        let Instruction::PutTuple { dst, elements } = instruction else {
            return Err(ResidentStatelessBifFailure::StaleRequest.into());
        };
        if *dst != request.destination || elements.len() != request.arity {
            return Err(ResidentStatelessBifFailure::StaleRequest.into());
        }
        let fitting = owner.belongs_to_vm(identity_domain)
            && !elements.iter().any(|operand| {
                matches!(operand, Operand::Literal(value) if matches!(**value, ModuleValue::Image(_)))
            });
        if fitting {
            let mut destination = None;
            let built = heap
                .try_rooted_tuple_build(lease, |loan| -> Result<(), InterpError> {
                    let Instruction::PutTuple { elements, .. } =
                        &owner.module().instructions[request.resume_ip]
                    else {
                        unreachable!("validated PutTuple opcode");
                    };
                    for operand in elements {
                        if let Operand::Register(register) = operand {
                            let word = self.resident_process_word(*register)?;
                            loan.inputs()
                                .qualify_register(word)
                                .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                        }
                    }
                    destination = Some(
                        self.reserve_operand_destination(request.destination)
                            .map_err(|_| ResidentStatelessBifFailure::DestinationReservation)?,
                    );
                    let Instruction::PutTuple { elements, .. } =
                        &owner.module().instructions[request.resume_ip]
                    else {
                        unreachable!("validated PutTuple opcode");
                    };
                    loan.begin(elements.len())
                        .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                    // Registers remain unchanged after reservation. Read each original
                    // field into the sole final buffer before any atom callback.
                    for operand in elements {
                        let word = match operand {
                            Operand::Register(register) => self.resident_process_word(*register)?,
                            Operand::Literal(value) => match **value {
                                ModuleValue::Small(value) => loan
                                    .inputs()
                                    .small(value)
                                    .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?,
                                ModuleValue::Nil => loan.inputs().nil(),
                                ModuleValue::Atom(index) => {
                                    owner
                                        .atom(index)
                                        .ok_or(ResidentStatelessBifFailure::TerminalInstall)?;
                                    loan.inputs().nil()
                                }
                                ModuleValue::Image(_) => {
                                    return Err(ResidentStatelessBifFailure::TerminalInstall.into());
                                }
                            },
                        };
                        loan.push(word)
                            .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                    }
                    loan.inputs()
                        .validate_publication()
                        .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                    for (ordinal, operand) in elements.iter().enumerate() {
                        if let Operand::Literal(value) = operand
                            && let ModuleValue::Atom(index) = **value
                        {
                            let original = owner
                                .atom(index)
                                .expect("literal atom was validated before destination admission")
                                .atom();
                            let word = loan
                                .inputs()
                                .resolve_atom(original.clone(), &mut resolve_atom)
                                .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                            loan.replace(ordinal, word)
                                .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                        }
                    }
                    Ok(())
                })
                .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)??;
            if let Some(built) = built {
                built.publish_into(self.prepared_operand_destination_slot(
                    destination.expect("prepared tuple destination"),
                ));
                self.next_resident_stateless_bif_generation = request
                    .generation
                    .get()
                    .checked_add(1)
                    .and_then(core::num::NonZeroU64::new);
                self.ip += 1;
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Settle the original construction through its current heap, or retain
    /// complete original inputs in the canonical fallback holder.
    /// # Errors
    /// Returns stale coordinates, preparation or source qualification refusal.
    #[doc(hidden)]
    pub fn settle_running_put_tuple(
        &mut self,
        request: ResidentPutTupleRequest,
        heap: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &SchedulerTermLease,
        identity_domain: &dreamvm_term::VmIdentityDomain,
        resolve_atom: impl dreamvm_term::AtomResolver,
    ) -> Result<Option<ResidentStatelessBifRequest>, InterpError> {
        let owner = self
            .dispatch_module
            .as_ref()
            .ok_or(ResidentStatelessBifFailure::StaleRequest)?
            .dispatch_borrow();
        let fitting = {
            let terms = dreamvm_process::ProcessTermContext::new(heap);
            self.try_running_put_tuple(
                owner.activated_module(),
                &request,
                &terms,
                lease,
                identity_domain,
                resolve_atom,
            )
        };
        if fitting? {
            // The scheduler received an uncharged construction request. Direct
            // dispatch uses the same fitting operation with its original paid debit.
            let cost = P::CostModel::cost(&owner.module().instructions[request.resume_ip]);
            self.fcalls = self.fcalls.saturating_sub(cost as i32);
            return Ok(None);
        }
        let owner = self
            .dispatch_module
            .as_ref()
            .expect("validated original module")
            .dispatch_borrow();
        let Instruction::PutTuple { elements, .. } = &owner.instructions[request.resume_ip] else {
            unreachable!("validated PutTuple opcode");
        };
        match self.prepare_resident_data_construction(
            request.destination,
            owner.shared(),
            elements.iter(),
            ResidentDataConstructionAnswer::Tuple {
                arity: request.arity,
            },
            None,
        ) {
            Err(InterpError::StatelessBifDispatchRequested { request }) => Ok(Some(request)),
            Err(error) => Err(error),
            Ok(()) => Err(ResidentStatelessBifFailure::StaleRequest.into()),
        }
    }

    /// Complete one fitting original match, or promote into its canonical holder.
    ///
    /// The original dispatch owner and registers retain the source throughout
    /// evaluation. Every destination is reserved before the ordered input and
    /// old-destination snapshots. A tail miss publishes nothing and retires its
    /// provisional plan before admission consumes the same operation nonce.
    ///
    /// # Errors
    /// Rejects stale coordinates, invalid sources, or canonical preparation.
    #[doc(hidden)]
    pub(crate) fn try_running_bs_match(
        &mut self,
        request: &ResidentBinaryMatchRequest,
        owner: &ExecutionModuleDispatchBorrow,
        heap: &dreamvm_process::ProcessTermContext<'_>,
        lease: &SchedulerTermLease,
    ) -> Result<Option<ResidentBinaryMatchAnswer>, InterpError> {
        if self.next_resident_stateless_bif_generation != request.generation
            || self.ip != request.resume_ip
            || self.resident_stateless_bif.is_some()
        {
            return Err(ResidentStatelessBifFailure::StaleRequest.into());
        }
        let opcode_debit = request
            .opcode_debit
            .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
        let Some(Instruction::BsMatch {
            fail,
            ctx,
            commands,
        }) = owner.module().instructions.get(request.resume_ip)
        else {
            return Err(ResidentStatelessBifFailure::StaleRequest.into());
        };
        let (generation, answer, arguments, prepared_destinations) = match (|| {
            let context = match ctx {
                Operand::Register(register) => *register,
                Operand::Literal(_) => {
                    return Err(InterpError::UnsupportedInstruction {
                        opcode: 182,
                        name: "bs_match context operand was a literal",
                    });
                }
            };
            let output_count = commands.iter().fold(1usize, |count, command| {
                count
                    + usize::from(matches!(
                        command,
                        BsMatchCommand::Integer { .. }
                            | BsMatchCommand::Binary { .. }
                            | BsMatchCommand::GetTail { .. }
                            | BsMatchCommand::Utf8 { .. }
                            | BsMatchCommand::Utf16 { .. }
                            | BsMatchCommand::Utf32 { .. }
                    ))
            });
            let mut destinations = smallvec::SmallVec::<[Register; 4]>::new();
            destinations
                .try_reserve_exact(output_count)
                .map_err(|_| ResidentStatelessBifFailure::HolderAllocation)?;
            destinations.push(context);
            for command in commands {
                match command {
                    BsMatchCommand::Integer { dst, .. }
                    | BsMatchCommand::Binary { dst, .. }
                    | BsMatchCommand::GetTail { dst, .. }
                    | BsMatchCommand::Utf8 { dst, .. }
                    | BsMatchCommand::Utf16 { dst, .. }
                    | BsMatchCommand::Utf32 { dst, .. } => destinations.push(*dst),
                    BsMatchCommand::NeverMatches
                    | BsMatchCommand::EnsureAtLeast { .. }
                    | BsMatchCommand::EnsureExactly { .. }
                    | BsMatchCommand::Eq { .. }
                    | BsMatchCommand::Skip { .. } => {}
                }
            }
            if destinations.spilled() && destinations.capacity() != destinations.len() {
                return Err(ResidentStatelessBifFailure::HolderAllocation.into());
            }
            let mut prepared_destinations =
                smallvec::SmallVec::<[ResidentOperandDestination; 4]>::new();
            // Fitting receipts stay inline. Preserve destination reservation
            // before fallible spill admission and all operand snapshots.
            for destination in &destinations {
                let prepared = self
                    .reserve_operand_destination(*destination)
                    .map_err(|_| ResidentStatelessBifFailure::DestinationReservation)?;
                if destinations.len() <= 4 {
                    prepared_destinations.push(prepared);
                }
            }
            if destinations.len() > 4 {
                prepared_destinations
                    .try_reserve_exact(destinations.len())
                    .map_err(|_| ResidentStatelessBifFailure::HolderAllocation)?;
                for destination in &destinations {
                    prepared_destinations.push(
                        self.reserve_operand_destination(*destination)
                            .map_err(|_| ResidentStatelessBifFailure::DestinationReservation)?,
                    );
                }
            }
            let total = 1usize
                .checked_add(destinations.len())
                .ok_or(ResidentStatelessBifFailure::HolderAllocation)?;
            let mut arguments = smallvec::SmallVec::<[ProcessWord; 4]>::new();
            arguments
                .try_reserve_exact(total)
                .map_err(|_| ResidentStatelessBifFailure::HolderAllocation)?;
            arguments.push(self.resident_process_word(context)?);
            for destination in &destinations {
                arguments.push(self.resident_process_word(*destination)?);
            }
            let generation = request
                .generation
                .ok_or(ResidentStatelessBifFailure::GenerationExhausted)?;
            let answer = ResidentBinaryMatchAnswer {
                operation: ResidentBinaryMatchOperation::Match {
                    instruction_ip: request.resume_ip,
                    opcode_debit: Some(opcode_debit),
                },
                input_count: 1,
                destinations,
                cursor_update: None,
            };
            Ok::<_, InterpError>((generation, answer, arguments, prepared_destinations))
        })() {
            Ok(prepared) => prepared,
            Err(error) => {
                // Canonical opcode preparation fails before its dispatch
                // request refunds the charge. Preserve that terminal debit.
                self.fcalls = self.fcalls.saturating_sub(opcode_debit as i32);
                return Err(error);
            }
        };
        let mut cursor_update = None;
        let mut scalar_completion = None;
        let attempt = heap
            .try_binary_match_source_tail_build(
                lease,
                arguments[0],
                |source| -> Result<_, ResidentStatelessBifFailure> {
                    let source = source.map_err(|_| ResidentStatelessBifFailure::Dispatch)?;
                    let Some(evaluated) = answer.evaluate_from_source(
                        &arguments,
                        owner,
                        request.resume_ip,
                        None,
                        source,
                    )?
                    else {
                        return Ok(dreamvm_term::PreparedResidentBinaryMatchCompletion::NoBuild);
                    };
                    if evaluated.include_context
                        && evaluated.source.has_original_context_cursor()
                        && evaluated.values.iter().all(|value| {
                            matches!(value, PreparedResidentBinaryMatchValue::Small(_))
                        })
                    {
                        let mut words = smallvec::SmallVec::<[ProcessWord; 4]>::new();
                        words
                            .try_reserve_exact(evaluated.values.len())
                            .map_err(|_| ResidentStatelessBifFailure::HolderAllocation)?;
                        for value in &evaluated.values {
                            let PreparedResidentBinaryMatchValue::Small(value) = value else {
                                unreachable!("the scalar completion admitted only small values");
                            };
                            words.push(
                                dreamvm_term::execution_word_proof()
                                    .small(*value)
                                    .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?,
                            );
                        }
                        let position = evaluated.source.bit_position();
                        scalar_completion = Some(words);
                        return Ok(
                            dreamvm_term::PreparedResidentBinaryMatchCompletion::ScalarCursor(
                                position,
                            ),
                        );
                    }
                    match answer.plan_from_evaluation(evaluated)? {
                        PreparedResidentBinaryMatchPlan::Mismatch => {
                            Ok(dreamvm_term::PreparedResidentBinaryMatchCompletion::NoBuild)
                        }
                        PreparedResidentBinaryMatchPlan::Matched {
                            plan,
                            cursor_update: update,
                        } => {
                            cursor_update = update;
                            Ok(dreamvm_term::PreparedResidentBinaryMatchCompletion::Build(
                                plan,
                            ))
                        }
                    }
                },
            )
            .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)??;
        if let Some(words) = scalar_completion {
            let mut destinations = prepared_destinations.into_iter();
            *self.prepared_operand_destination_slot(
                destinations
                    .next()
                    .expect("the context destination is admitted"),
            ) = arguments[0];
            for (word, destination) in words.into_iter().zip(destinations) {
                *self.prepared_operand_destination_slot(destination) = word;
            }
            self.next_resident_stateless_bif_generation = generation
                .get()
                .checked_add(1)
                .and_then(core::num::NonZeroU64::new);
            self.fcalls = self.fcalls.saturating_sub(opcode_debit as i32);
            self.ip += 1;
            return Ok(None);
        }
        let Some(attempt) = attempt else {
            self.next_resident_stateless_bif_generation = generation
                .get()
                .checked_add(1)
                .and_then(core::num::NonZeroU64::new);
            self.fcalls = self.fcalls.saturating_sub(opcode_debit as i32);
            if *fail == Label::NO_FAIL {
                return Err(InterpError::GuardFailedNoBranch);
            }
            self.ip = resolve_label(owner.module(), *fail)?;
            return Ok(None);
        };
        match attempt {
            dreamvm_gc::ProcessRegionTermTailBuildAttempt::Appended(built) => {
                if built.cohort_len() != Some(prepared_destinations.len()) {
                    return Err(ResidentStatelessBifFailure::TerminalInstall.into());
                }
                let outputs = built
                    .into_cohort()
                    .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                if let Some(position) = cursor_update {
                    publish_vm_match_cursor(heap, arguments[0], position)?;
                }
                for (output, destination) in outputs.into_values().zip(prepared_destinations) {
                    output.publish_into(self.prepared_operand_destination_slot(destination));
                }
                self.next_resident_stateless_bif_generation = generation
                    .get()
                    .checked_add(1)
                    .and_then(core::num::NonZeroU64::new);
                self.fcalls = self.fcalls.saturating_sub(opcode_debit as i32);
                self.ip += 1;
                return Ok(None);
            }
            dreamvm_gc::ProcessRegionTermTailBuildAttempt::NeedsInventory(pending) => drop(pending),
        }
        Ok(Some(answer))
    }

    /// Settle the same original transaction after a capacity miss or absent loan.
    /// # Errors
    /// Returns stale coordinates or the original preparation refusal.
    #[doc(hidden)]
    pub fn settle_running_bs_match(
        &mut self,
        request: ResidentBinaryMatchRequest,
        heap: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &SchedulerTermLease,
    ) -> Result<Option<ResidentStatelessBifRequest>, InterpError> {
        let owner = self
            .dispatch_module
            .as_ref()
            .ok_or(ResidentStatelessBifFailure::StaleRequest)?
            .dispatch_borrow();
        let terms = dreamvm_process::ProcessTermContext::new(heap);
        let Some(answer) = self.try_running_bs_match(&request, &owner, &terms, lease)? else {
            return Ok(None);
        };
        let Some(Instruction::BsMatch { fail, ctx, .. }) =
            owner.module().instructions.get(request.resume_ip)
        else {
            return Err(ResidentStatelessBifFailure::StaleRequest.into());
        };
        let opcode_debit = request
            .opcode_debit
            .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
        // The exact original opcode remains borrowed. Canonical preparation
        // takes its ordinary snapshots again, before any destination publishes.
        let preparation = (|| {
            let mut destinations = Vec::new();
            destinations
                .try_reserve_exact(answer.destinations.len())
                .map_err(|_| ResidentStatelessBifFailure::HolderAllocation)?;
            destinations.extend(answer.destinations);
            self.prepare_resident_binary_match(
                core::slice::from_ref(ctx),
                destinations,
                *fail,
                owner.shared_dispatch_borrow(),
                answer.operation,
            )
        })();
        match preparation {
            Err(InterpError::StatelessBifDispatchRequested { request }) => Ok(Some(request)),
            Err(error) => {
                // Canonical preparation failed before installing its holder;
                // the original dispatch would retain its opcode charge.
                self.fcalls = self.fcalls.saturating_sub(opcode_debit as i32);
                Err(error)
            }
            Ok(()) => Err(ResidentStatelessBifFailure::StaleRequest.into()),
        }
    }

    pub(crate) fn prepare_resident_data_construction<'operand, I>(
        &mut self,
        destination: Register,
        owner: ExecutionModuleDispatchBorrow,
        operands: I,
        answer: ResidentDataConstructionAnswer,
        immediate: Option<&LiteralImmediateResolver<'_>>,
    ) -> Result<(), InterpError>
    where
        I: ExactSizeIterator<Item = &'operand Operand> + Clone,
    {
        if operands.len() != answer.root_count() {
            return Err(ResidentStatelessBifFailure::Dispatch.into());
        }
        let result = self.prepare_resident_stateless_operand_iter(
            ResidentBifTarget::DataConstruction,
            ResidentStatelessBifSite::Bif,
            destination,
            Label::NO_FAIL,
            false,
            owner,
            operands,
            immediate,
        );
        if matches!(
            &result,
            Err(InterpError::StatelessBifDispatchRequested { .. })
        ) {
            self.resident_stateless_bif
                .as_mut()
                .expect("the data-construction request installs its holder")
                .data_construction = Some(answer);
        }
        result
    }

    pub(crate) fn prepare_resident_binary_match(
        &mut self,
        inputs: &[Operand],
        destinations: BinaryMatchDestinations,
        fail: Label,
        owner: ExecutionModuleDispatchBorrow,
        operation: ResidentBinaryMatchOperation,
    ) -> Result<(), InterpError> {
        if inputs.is_empty()
            || destinations.is_empty()
            || destinations.capacity() != destinations.len()
        {
            return Err(ResidentStatelessBifFailure::HolderAllocation.into());
        }
        for destination in &destinations {
            self.reserve_operand_destination(*destination)
                .map_err(|_| ResidentStatelessBifFailure::DestinationReservation)?;
        }
        let total = inputs
            .len()
            .checked_add(destinations.len())
            .ok_or(ResidentStatelessBifFailure::HolderAllocation)?;
        let answer = ResidentBinaryMatchAnswer {
            operation,
            input_count: inputs.len(),
            destinations: smallvec::SmallVec::from_vec(destinations),
            cursor_update: None,
        };
        let operands = (0..total).map(|ordinal| {
            if ordinal < inputs.len() {
                std::borrow::Cow::Borrowed(&inputs[ordinal])
            } else {
                std::borrow::Cow::Owned(Operand::Register(
                    answer.destinations[ordinal - inputs.len()],
                ))
            }
        });
        let result = self.prepare_resident_stateless_operand_iter(
            ResidentBifTarget::BinaryMatch,
            ResidentStatelessBifSite::Bif,
            answer.destinations[0],
            fail,
            false,
            owner,
            operands,
            None,
        );
        if matches!(
            &result,
            Err(InterpError::StatelessBifDispatchRequested { .. })
        ) {
            self.resident_stateless_bif
                .as_mut()
                .expect("the binary-match request installs its holder")
                .binary_match = Some(answer);
        }
        result
    }

    #[allow(clippy::too_many_arguments)]
    fn prepare_resident_bif_x_prefix(
        &mut self,
        target: ResidentBifTarget,
        site: ResidentStatelessBifSite,
        destination: Register,
        fail: Label,
        tail: bool,
        owner: ExecutionModuleDispatchBorrow,
        argument_count: usize,
    ) -> Result<(), InterpError> {
        if argument_count > self.x_regs.len() {
            return Err(ResidentStatelessBifFailure::ForeignOperand.into());
        }
        if self.resident_stateless_bif.is_some() {
            return self.validate_resident_stateless_bif_replay(
                target,
                site,
                destination,
                fail,
                tail,
                &owner,
                argument_count,
            );
        }
        let mut arguments = self
            .stateless_vacant
            .as_mut()
            .and_then(|storage| storage.take_arguments(argument_count))
            .unwrap_or_default();
        arguments
            .try_reserve_exact(argument_count)
            .map_err(|_| ResidentStatelessBifFailure::HolderAllocation)?;
        if arguments.capacity() != argument_count {
            return Err(ResidentStatelessBifFailure::HolderAllocation.into());
        }
        arguments.extend_from_slice(&self.x_regs[..argument_count]);
        self.reserve_resident_stateless_bif(
            target,
            site,
            destination,
            fail,
            tail,
            owner,
            arguments,
            Vec::new(),
            Vec::new(),
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn prepare_resident_stateless_bif_x_prefix(
        &mut self,
        bif: BifRef,
        site: ResidentStatelessBifSite,
        destination: Register,
        fail: Label,
        tail: bool,
        owner: ExecutionModuleDispatchBorrow,
        argument_count: usize,
    ) -> Result<(), InterpError> {
        // Dynamic apply restores its outer inputs before the dispatch loop
        // invokes this request. Capture the expanded target arguments in the
        // ordinary rooted holder before those registers change.
        if site == ResidentStatelessBifSite::CallExt
            && !tail
            && self.resident_stateless_bif.is_none()
            && self.pending_dynamic_apply_outer.is_empty()
        {
            return self.prepare_resident_stateless_bif_inline_x_prefix(
                bif,
                site,
                destination,
                fail,
                owner,
                argument_count,
            );
        }
        self.prepare_resident_bif_x_prefix(
            ResidentBifTarget::Stateless(bif),
            site,
            destination,
            fail,
            tail,
            owner,
            argument_count,
        )
    }

    fn prepare_resident_stateless_bif_inline_x_prefix(
        &mut self,
        bif: BifRef,
        site: ResidentStatelessBifSite,
        destination: Register,
        fail: Label,
        owner: ExecutionModuleDispatchBorrow,
        argument_count: usize,
    ) -> Result<(), InterpError> {
        if argument_count > self.x_regs.len() {
            return Err(ResidentStatelessBifFailure::ForeignOperand.into());
        }

        let mut vacant = self.stateless_vacant.take();
        let mut arguments = vacant
            .as_mut()
            .and_then(|storage| storage.take_arguments(argument_count))
            .unwrap_or_default();
        if arguments.capacity() < argument_count {
            arguments
                .try_reserve_exact(argument_count - arguments.len())
                .map_err(|_| ResidentStatelessBifFailure::HolderAllocation)?;
        }
        arguments.resize(argument_count, self.nil_word);
        let arguments = arguments.into_boxed_slice();

        let (admitted, retirement) = match vacant {
            Some(storage) => storage.into_admission()?,
            None => ResidentStatelessBifOwner::try_admit()?,
        };
        self.reserve_operand_destination(destination)
            .map_err(|_| ResidentStatelessBifFailure::DestinationReservation)?;
        let generation = self
            .next_resident_stateless_bif_generation
            .ok_or(ResidentStatelessBifFailure::GenerationExhausted)?;
        self.next_resident_stateless_bif_generation = generation
            .get()
            .checked_add(1)
            .and_then(core::num::NonZeroU64::new);

        Err(InterpError::StatelessBifDispatchRequested {
            request: ResidentStatelessBifRequest {
                generation,
                resume_ip: self.ip,
                target: ResidentBifTarget::Stateless(bif),
                site,
                destination,
                fail,
                tail: false,
                owner,
                activated: Box::default(),
                literal_slots: Box::default(),
                inline_admission: Some(ResidentStatelessBifInlineAdmission {
                    owner: admitted,
                    retirement,
                    arguments,
                    trace_session_retirement: Vec::new(),
                    retirement_incident: None,
                }),
                _thread_bound: core::marker::PhantomData,
            },
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn prepare_resident_process_dictionary_x_prefix(
        &mut self,
        bif: BifRef,
        operation: ProcessDictionaryOperation,
        site: ResidentStatelessBifSite,
        destination: Register,
        fail: Label,
        tail: bool,
        owner: ExecutionModuleDispatchBorrow,
        argument_count: usize,
    ) -> Result<(), InterpError> {
        if argument_count != operation.arity() {
            return Err(ResidentStatelessBifFailure::InvalidProcessDictionaryRoute.into());
        }
        self.prepare_resident_bif_x_prefix(
            ResidentBifTarget::ProcessDictionary { bif, operation },
            site,
            destination,
            fail,
            tail,
            owner,
            argument_count,
        )
    }
}
