//! Stateless BIF argument preparation.

use crate::*;

/// One fitting map result; capacity admission remains with canonical dispatch.
pub(crate) enum FittingMapUpdate {
    Committed { next_ip: usize },
    NeedCapacity { needed_words: usize },
}

// Preserve inline scheduler handoffs without allocating on the Err path.
#[allow(clippy::result_large_err)]
impl ProcessImpl {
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
            .gates
            .resident_stateless_bif()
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
        if self.gates.resident_stateless_bif().is_some()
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
            saved_otp_argument_register_count_on_trap: None,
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
        *self.gates.resident_stateless_bif_mut() = Some(owner);
        Ok(())
    }

    pub(crate) fn try_finish_inline_stateless_bif_rootless_return(
        &mut self,
        request: &mut ResidentStatelessBifRequest,
        invocation: &ResidentStatelessBifInvocation,
        prepared_fixed_atom: Option<&(erly_symbols::Atom, dreamvm_term::ExecutionWord)>,
        context: &dreamvm_process::ProcessTermContext<'_>,
        atom_table: &dreamvm_atom_table::AtomTable,
    ) -> bool {
        let Some(admission) = request.inline_admission.as_ref() else {
            return false;
        };
        if request.site != ResidentStatelessBifSite::CallExt
            || request.tail
            || request.resume_ip != self.ip
            || self.gates.resident_stateless_bif().is_some()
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
            ResidentStatelessBifStagedTerminal::ReturnAtom(atom) => match prepared_fixed_atom {
                Some((prepared, word)) => (prepared == atom).then_some(*word),
                None => atom_table
                    .existing(atom.as_str())
                    .map(Ok)
                    .unwrap_or_else(|| atom_table.intern(atom.as_str()))
                    .ok()
                    .and_then(|idx| context.atom_word(&idx).ok()),
            },
            ResidentStatelessBifStagedTerminal::ReturnCurrentPid => {
                context.local_pid_word(&self.pid).ok()
            }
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
        if self.gates.resident_stateless_bif().is_some() {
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
            saved_otp_argument_register_count_on_trap: None,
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
        *self.gates.resident_stateless_bif_mut() = Some(admitted);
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
        if self.gates.resident_stateless_bif().is_some() {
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
                    activated.push(ResidentActivatedOperandCoordinate::Literal {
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
        immediate: Option<&LiteralImmediateResolver<'_>>,
    ) -> Result<(), InterpError> {
        if !matches!(
            site,
            ResidentStatelessBifSite::Bif | ResidentStatelessBifSite::GcBif
        ) {
            return Err(ResidentStatelessBifFailure::StaleRequest.into());
        }
        self.prepare_resident_stateless_operand_iter(
            ResidentBifTarget::InlineProcessBif(bif),
            site,
            destination,
            fail,
            false,
            owner,
            operands.iter(),
            immediate,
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
            self.gates
                .resident_stateless_bif_mut()
                .as_mut()
                .expect("the make_fun3 request installs its holder")
                .make_fun3 = Some(answer);
        }
        result
    }

    /// One operand of a fitting cons or tuple as a word, when it needs no
    /// materialization: a register, a small, nil, or an atom of the executing
    /// module. `None` leaves the operand to the canonical holder.
    fn construction_word(
        &self,
        owner: &ActivatedExecutionModule,
        heap: &dreamvm_process::ProcessTermContext<'_>,
        operand: &Operand,
    ) -> Result<Option<ExecutionWord>, InterpError> {
        self.construction_word_with(owner, operand, |value| {
            owner
                .operand(value)
                .ok()
                .and_then(|operand| heap.reused_module_literal_word(&operand.into_selection()))
        })
    }

    fn construction_word_with(
        &self,
        owner: &ActivatedExecutionModule,
        operand: &Operand,
        resolve_image: impl FnOnce(&ModuleValue) -> Option<ExecutionWord>,
    ) -> Result<Option<ExecutionWord>, InterpError> {
        let proof = dreamvm_term::execution_word_proof();
        Ok(match operand {
            Operand::Register(register) => Some(self.resident_process_word(*register)?),
            Operand::Literal(value) => match **value {
                ModuleValue::Small(value) => proof.small(value).ok(),
                ModuleValue::Nil => Some(self.nil_word),
                ModuleValue::Atom(locus) => owner
                    .atom(locus)
                    .and_then(|atom| proof.atom(atom.index()).ok()),
                ModuleValue::Image(_) => resolve_image(value.as_ref()),
            },
        })
    }

    #[inline(always)]
    pub(crate) fn try_publish_move_literal_immediate(
        &mut self,
        src: &Operand,
        dst: Register,
        module: &ActivatedExecutionModule,
        terms: &dreamvm_process::ProcessTermContext<'_>,
        identity_domain: &dreamvm_term::VmIdentityDomain,
        resume_ip: usize,
    ) -> Result<bool, InterpError> {
        if self.resident_operand.is_some() {
            return Ok(false);
        }
        let Operand::Literal(value) = src else {
            return Ok(false);
        };
        if !module.belongs_to_vm(identity_domain) {
            return Ok(false);
        }
        let word = match value.as_ref() {
            ModuleValue::Small(value) => terms.small_word(*value).ok(),
            ModuleValue::Atom(locus) => module
                .atom(*locus)
                .and_then(|atom| terms.atom_word(atom).ok()),
            ModuleValue::Nil => Some(self.nil_word),
            ModuleValue::Image(_) => module
                .operand(value.as_ref())
                .ok()
                .and_then(|operand| terms.reused_module_literal_word(&operand.into_selection())),
        };
        let Some(word) = word else {
            return Ok(false);
        };
        self.reserve_operand_destination(dst)?;
        resume_ip
            .checked_add(1)
            .ok_or(OperandMaterializationFailure::DestinationReservation)?;
        self.write_process_word(dst, word)?;
        Ok(true)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn put_map_in_place(
        &mut self,
        operation: ResidentMapUpdateOperation,
        fail: Label,
        source: &Operand,
        destination: Register,
        pairs: &[(Operand, Operand)],
        owner: &ExecutionModuleDispatchBorrow,
        heap: &dreamvm_process::ProcessTermContext<'_>,
    ) -> Result<Option<FittingMapUpdate>, InterpError> {
        let resume_ip = self.ip;
        let result = heap.with_current_scope(|scope| {
            self.put_map_in_scope(
                operation,
                fail,
                source,
                destination,
                pairs,
                owner,
                scope,
                resume_ip,
            )
        });
        if let Ok(Some(FittingMapUpdate::Committed { next_ip })) = &result {
            self.ip = *next_ip;
        }
        result
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn put_map_in_scope<'op>(
        &mut self,
        operation: ResidentMapUpdateOperation,
        fail: Label,
        source: &'op Operand,
        destination: Register,
        pairs: &'op [(Operand, Operand)],
        owner: &ExecutionModuleDispatchBorrow,
        heap: &mut dreamvm_gc::ProcessTermScope<'_>,
        resume_ip: usize,
    ) -> Result<Option<FittingMapUpdate>, InterpError> {
        #[derive(Clone, Copy)]
        enum MapOperand<'a> {
            Word(ExecutionWord),
            UnboundImage(&'a ModuleValue),
        }

        if self.resident_map_update.is_some()
            || self
                .cold
                .pending_resident_exception_materialization
                .is_some()
            || !matches!(
                operation,
                ResidentMapUpdateOperation::Assoc | ResidentMapUpdateOperation::Exact
            )
        {
            return Ok(None);
        }
        let Some(generation) = self.next_map_update_generation else {
            return Ok(None);
        };
        let Some(next_ip) = resume_ip.checked_add(1) else {
            return Ok(None);
        };
        let fail_ip = if fail == Label::NO_FAIL {
            None
        } else {
            let Ok(fail_ip) = resolve_label(owner.module(), fail) else {
                return Ok(None);
            };
            Some(fail_ip)
        };
        let activated = owner.activated_module();
        let mut has_unbound_image = false;
        let mut resolve = |operand: &'op Operand| -> Result<Option<MapOperand<'op>>, InterpError> {
            let mut unbound = false;
            let word = self.construction_word_with(activated, operand, |value| {
                let selected = activated.operand(value).ok()?;
                if let Some(word) = heap.reused_module_literal_word(&selected.into_selection()) {
                    Some(word)
                } else {
                    unbound = true;
                    None
                }
            })?;
            if let Some(word) = word {
                return Ok(Some(MapOperand::Word(word)));
            }
            if unbound && let Operand::Literal(value) = operand {
                has_unbound_image = true;
                return Ok(Some(MapOperand::UnboundImage(value.as_ref())));
            }
            Ok(None)
        };
        let Some(source_op) = resolve(source)? else {
            return Ok(None);
        };
        let mut staged = smallvec::SmallVec::<[(MapOperand<'op>, MapOperand<'op>); 8]>::new();
        if staged.try_reserve(pairs.len()).is_err() {
            return Ok(None);
        }
        for (key, value) in pairs {
            let Some(key) = resolve(key)? else {
                return Ok(None);
            };
            let Some(value) = resolve(value)? else {
                return Ok(None);
            };
            staged.push((key, value));
        }
        let Ok(destination_slot) = self.reserve_operand_destination(destination) else {
            return Ok(None);
        };
        let exact = operation == ResidentMapUpdateOperation::Exact;
        let mut needed_words = 0;
        let mut exact_key_absent = false;
        let result = heap
            .with_young_cursor(|cursor| {
                let record_need = |error: &dreamvm_term::YoungAllocError,
                                   needed_words: &mut usize| {
                    if let dreamvm_term::YoungAllocError::OutOfSpace {
                        needed_words: needed,
                    } = error
                    {
                        *needed_words = *needed;
                    }
                };
                let resolve_cursor =
                    |cursor: &mut dreamvm_term::YoungCursor<'_>,
                     op: MapOperand<'op>,
                     needed_words: &mut usize| {
                        match op {
                            MapOperand::Word(word) => Ok(word),
                            MapOperand::UnboundImage(value) => {
                                let selected = activated.operand(value).map_err(|_| {
                                    dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm
                                })?;
                                cursor
                                    .bind_or_reuse_module_literal_word(&selected.into_selection())
                                    .inspect_err(|err| record_need(err, needed_words))
                            }
                        }
                    };
                let source_word = resolve_cursor(cursor, source_op, &mut needed_words)?;
                let mut resolved = smallvec::SmallVec::<[(ExecutionWord, ExecutionWord); 8]>::new();
                resolved
                    .try_reserve(staged.len())
                    .map_err(|_| dreamvm_term::RegionSetTermBuildRejection::Allocation)?;
                for &(key_op, value_op) in &staged {
                    let key = resolve_cursor(cursor, key_op, &mut needed_words)?;
                    let value = resolve_cursor(cursor, value_op, &mut needed_words)?;
                    resolved.push((key, value));
                }
                let updated = cursor
                    .update_map(exact, source_word, &resolved)
                    .inspect_err(|err| record_need(err, &mut needed_words))?;
                if matches!(
                    updated,
                    dreamvm_term::RegionSetInlineMapUpdate::ExactKeyAbsent
                ) && has_unbound_image
                {
                    exact_key_absent = true;
                    return Err(dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm.into());
                }
                Ok(updated)
            })
            .ok()
            .flatten();
        if exact_key_absent {
            let Some(fail_ip) = fail_ip else {
                return Ok(None);
            };
            self.next_map_update_generation = generation
                .get()
                .checked_add(1)
                .and_then(core::num::NonZeroU64::new);
            return Ok(Some(FittingMapUpdate::Committed { next_ip: fail_ip }));
        }
        match result {
            Some(dreamvm_term::RegionSetInlineMapUpdate::Updated { word, .. }) => {
                *self.prepared_operand_destination_slot(destination_slot) = word;
                self.next_map_update_generation = generation
                    .get()
                    .checked_add(1)
                    .and_then(core::num::NonZeroU64::new);
                Ok(Some(FittingMapUpdate::Committed { next_ip }))
            }
            Some(dreamvm_term::RegionSetInlineMapUpdate::ExactKeyAbsent) => {
                let Some(fail_ip) = fail_ip else {
                    return Ok(None);
                };
                self.next_map_update_generation = generation
                    .get()
                    .checked_add(1)
                    .and_then(core::num::NonZeroU64::new);
                Ok(Some(FittingMapUpdate::Committed { next_ip: fail_ip }))
            }
            None if needed_words != 0 => Ok(Some(FittingMapUpdate::NeedCapacity {
                needed_words: needed_words.max(1),
            })),
            None => Ok(None),
        }
    }

    /// Build `[head | tail]` in vacant young capacity and store it in
    /// `destination`, then step past the instruction. `Ok(false)` is a miss
    /// that changed nothing: an operand that needs materialization, or no room.
    ///
    /// The destination is reserved before the cell is written, so a refusal
    /// leaves the heap and the registers as they were.
    ///
    /// # Errors
    /// Rejects an unreadable register, a destination reservation or a
    /// non-value element.
    pub(crate) fn put_list_in_place(
        &mut self,
        owner: &ActivatedExecutionModule,
        heap: &dreamvm_process::ProcessTermContext<'_>,
        head: &Operand,
        tail: &Operand,
        destination: Register,
    ) -> Result<bool, InterpError> {
        let Some(head) = self.construction_word(owner, heap, head)? else {
            return Ok(false);
        };
        let Some(tail) = self.construction_word(owner, heap, tail)? else {
            return Ok(false);
        };
        let destination = self
            .reserve_operand_destination(destination)
            .map_err(|_| ResidentStatelessBifFailure::DestinationReservation)?;
        let Some(word) = heap
            .with_young_cursor(|cursor| cursor.alloc_cons(head, tail))
            .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?
        else {
            return Ok(false);
        };
        *self.prepared_operand_destination_slot(destination) = word;
        self.ip += 1;
        Ok(true)
    }

    /// Build a tuple in vacant young capacity and store it in `destination`;
    /// see [`Self::put_list_in_place`].
    ///
    /// # Errors
    /// Rejects an unreadable register, a destination reservation or a
    /// non-value element.
    pub(crate) fn put_tuple_in_place(
        &mut self,
        owner: &ActivatedExecutionModule,
        heap: &dreamvm_process::ProcessTermContext<'_>,
        elements: &[Operand],
        destination: Register,
    ) -> Result<bool, InterpError> {
        let mut words = smallvec::SmallVec::<[ExecutionWord; 8]>::new();
        if words.try_reserve(elements.len()).is_err() {
            return Ok(false);
        }
        for operand in elements {
            let Some(resolved) = self.construction_word(owner, heap, operand)? else {
                return Ok(false);
            };
            words.push(resolved);
        }
        let destination = self
            .reserve_operand_destination(destination)
            .map_err(|_| ResidentStatelessBifFailure::DestinationReservation)?;
        let Some(word) = heap
            .with_young_cursor(|cursor| cursor.alloc_tuple_from_slice(&words))
            .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?
        else {
            return Ok(false);
        };
        *self.prepared_operand_destination_slot(destination) = word;
        self.ip += 1;
        Ok(true)
    }

    pub(crate) fn put_float_in_place(
        &mut self,
        heap: &dreamvm_process::ProcessTermContext<'_>,
        value: f64,
        destination: Register,
    ) -> Result<bool, InterpError> {
        let destination = self
            .reserve_operand_destination(destination)
            .map_err(|_| ResidentStatelessBifFailure::DestinationReservation)?;
        let Some(word) = heap
            .with_young_cursor(|cursor| cursor.alloc_float(value))
            .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?
        else {
            return Ok(false);
        };
        *self.prepared_operand_destination_slot(destination) = word;
        self.ip += 1;
        Ok(true)
    }

    fn existing_destination_ready(&self, destination: Register) -> bool {
        match destination {
            Register::X(index) => usize::from(index) < self.x_regs.len(),
            Register::Y(index) => usize::from(index) < self.y_top,
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn make_fun3_in_place(
        &mut self,
        owner: &ActivatedExecutionModule,
        heap: &dreamvm_process::ProcessTermContext<'_>,
        mod_idx: ModuleAtomIndex,
        fun_idx: ModuleAtomIndex,
        arity: u32,
        fun_label: u32,
        destination: Register,
        env: &[Operand],
        index: u32,
        old_index: i32,
        old_uniq: u32,
    ) -> Result<bool, InterpError> {
        if !self.existing_destination_ready(destination)
            || env.len() > 32
            || self.ip.checked_add(1).is_none()
        {
            return Ok(false);
        }
        let (Some(mod_atom), Some(fun_atom)) = (owner.atom(mod_idx), owner.atom(fun_idx)) else {
            return Ok(false);
        };
        let mut env_buf = [self.nil_word; 32];
        for (slot, operand) in env_buf.iter_mut().zip(env.iter()) {
            let Ok(Some(word)) = self.construction_word(owner, heap, operand) else {
                return Ok(false);
            };
            *slot = word;
        }
        let ir = owner.module();
        let new_uniq = match ir.metadata.source_identity {
            dreamvm_loader::BeamSourceIdentity::RawBeam(_) => Some(ir.metadata.md5),
            dreamvm_loader::BeamSourceIdentity::Synthetic => None,
        };
        let input = dreamvm_term::LocalFunAllocationInput {
            module: mod_atom.clone(),
            function: fun_atom.clone(),
            creator: self.pid.fun_creator_anchor(),
            env: &env_buf[..env.len()],
            new_uniq,
            arity,
            fun_label,
            index,
            old_index,
            old_uniq,
        };
        let Ok(Some(word)) = heap.with_current_scope(|scope| scope.try_alloc_local_fun(input))
        else {
            return Ok(false);
        };
        self.write_process_word(destination, word)?;
        self.ip += 1;
        Ok(true)
    }

    pub(crate) fn update_record_in_place(
        &mut self,
        owner: &ActivatedExecutionModule,
        heap: &dreamvm_process::ProcessTermContext<'_>,
        arity: usize,
        source: &Operand,
        destination: Register,
        updates: &[(u32, Operand)],
    ) -> Result<bool, InterpError> {
        if !self.existing_destination_ready(destination)
            || updates.len() > 16
            || self.ip.checked_add(1).is_none()
        {
            return Ok(false);
        }
        let Ok(Some(src_word)) = self.construction_word(owner, heap, source) else {
            return Ok(false);
        };
        let mut resolved = [(0_usize, self.nil_word); 16];
        for (slot, (offset, operand)) in resolved.iter_mut().zip(updates.iter()) {
            let Some(field) = usize::try_from(*offset)
                .ok()
                .and_then(|offset| offset.checked_sub(1))
                .filter(|field| *field < arity)
            else {
                return Ok(false);
            };
            let Ok(Some(word)) = self.construction_word(owner, heap, operand) else {
                return Ok(false);
            };
            *slot = (field, word);
        }
        let Ok(Some(word)) = heap.with_current_scope(|scope| {
            scope.try_alloc_tuple_update_direct(src_word, arity, &resolved[..updates.len()])
        }) else {
            return Ok(false);
        };
        self.write_process_word(destination, word)?;
        self.ip += 1;
        Ok(true)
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
        identity_domain: &dreamvm_term::VmIdentityDomain,
    ) -> Result<bool, InterpError> {
        if self.next_resident_stateless_bif_generation != Some(request.generation)
            || self.ip != request.resume_ip
            || self.gates.resident_stateless_bif().is_some()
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
        if !owner.belongs_to_vm(identity_domain)
            || !self.put_list_in_place(owner, heap, head, tail, *dst)?
        {
            return Ok(false);
        }
        self.next_resident_stateless_bif_generation = request
            .generation
            .get()
            .checked_add(1)
            .and_then(core::num::NonZeroU64::new);
        Ok(true)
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
        identity_domain: &dreamvm_term::VmIdentityDomain,
    ) -> Result<Option<ResidentStatelessBifRequest>, InterpError> {
        let owner = self
            .dispatch_module
            .as_ref()
            .ok_or(ResidentStatelessBifFailure::StaleRequest)?
            .dispatch_borrow();
        let fitting = {
            let terms = dreamvm_process::ProcessTermContext::new(heap);
            self.try_running_put_list(owner.activated_module(), &request, &terms, identity_domain)
        };
        if fitting? {
            // The scheduler received an uncharged construction request. Direct
            // dispatch uses the same fitting operation with its original paid debit.
            let cost = LatencyPolicy::cost(&owner.module().instructions[request.resume_ip]);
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
        identity_domain: &dreamvm_term::VmIdentityDomain,
    ) -> Result<bool, InterpError> {
        if self.next_resident_stateless_bif_generation != Some(request.generation)
            || self.ip != request.resume_ip
            || self.gates.resident_stateless_bif().is_some()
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
        if !owner.belongs_to_vm(identity_domain)
            || !self.put_tuple_in_place(owner, heap, elements, *dst)?
        {
            return Ok(false);
        }
        self.next_resident_stateless_bif_generation = request
            .generation
            .get()
            .checked_add(1)
            .and_then(core::num::NonZeroU64::new);
        Ok(true)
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
        identity_domain: &dreamvm_term::VmIdentityDomain,
    ) -> Result<Option<ResidentStatelessBifRequest>, InterpError> {
        let owner = self
            .dispatch_module
            .as_ref()
            .ok_or(ResidentStatelessBifFailure::StaleRequest)?
            .dispatch_borrow();
        let fitting = {
            let terms = dreamvm_process::ProcessTermContext::new(heap);
            self.try_running_put_tuple(owner.activated_module(), &request, &terms, identity_domain)
        };
        if fitting? {
            // The scheduler received an uncharged construction request. Direct
            // dispatch uses the same fitting operation with its original paid debit.
            let cost = LatencyPolicy::cost(&owner.module().instructions[request.resume_ip]);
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
            || self.gates.resident_stateless_bif().is_some()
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
        let mut cursor_completion = None;
        let attempt = heap
            .try_binary_match_source_tail_build(
                lease,
                arguments[0],
                |source, cursor_windows| -> Result<_, ResidentStatelessBifFailure> {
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
                        cursor_completion = Some(words);
                        return Ok(
                            dreamvm_term::PreparedResidentBinaryMatchCompletion::ScalarCursor(
                                position,
                            ),
                        );
                    }
                    if cursor_windows
                        && evaluated.include_context
                        && evaluated.values.iter().all(|value| {
                            matches!(
                                value,
                                PreparedResidentBinaryMatchValue::Small(_)
                                    | PreparedResidentBinaryMatchValue::Binary { .. }
                            )
                        })
                    {
                        return Ok(
                            dreamvm_term::PreparedResidentBinaryMatchCompletion::CursorWindows {
                                position: evaluated.source.bit_position(),
                                values: evaluated.values,
                            },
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
        let attempt = match attempt {
            Some(dreamvm_term::ResidentBinaryMatchTailBuild::Cursor(words)) => {
                cursor_completion = Some(words);
                None
            }
            Some(dreamvm_term::ResidentBinaryMatchTailBuild::Build(attempt)) => Some(attempt),
            None => None,
        };
        if let Some(words) = cursor_completion {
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
                let mut outputs = outputs.into_values();
                for (mut output, destination) in outputs.by_ref().zip(prepared_destinations) {
                    let _literal_area_admissions = output.take_literal_area_admission_custody();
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
            self.gates
                .resident_stateless_bif_mut()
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
            self.gates
                .resident_stateless_bif_mut()
                .as_mut()
                .expect("the binary-match request installs its holder")
                .binary_match = Some(answer);
        }
        result
    }

    pub(crate) fn prepare_resident_regex_global_trap(
        &mut self,
        owner: ExecutionModuleDispatchBorrow,
    ) -> Result<(), InterpError> {
        // Native admission already advances the original CP. Only retained
        // sentinel and top-level terminals still require a tail entry.
        let tail = self.resume_via_sentinel_return || self.terminate_on_resume;
        let result = self.prepare_resident_bif_x_prefix(
            ResidentBifTarget::RegexGlobalTrap,
            if tail {
                ResidentStatelessBifSite::CallExtOnly
            } else {
                ResidentStatelessBifSite::CallExt
            },
            Register::X(0),
            Label::NO_FAIL,
            tail,
            owner,
            3,
        );
        match result {
            // Ordinary opcode preparation returns its published request as a
            // scheduler boundary. This caller is already scheduler-owned and
            // retains that exact holder for the next Dispatcher entry.
            Err(InterpError::StatelessBifDispatchRequested { request }) => {
                if request.target != ResidentBifTarget::RegexGlobalTrap {
                    return Err(ResidentStatelessBifFailure::StaleRequest.into());
                }
                self.validate_resident_stateless_bif_request(&request)?;
                Ok(())
            }
            Ok(()) => Err(ResidentStatelessBifFailure::StaleRequest.into()),
            Err(error) => Err(error),
        }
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
        if self.gates.resident_stateless_bif().is_some() {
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
            && self.gates.resident_stateless_bif().is_none()
            && self.cold.pending_dynamic_apply_outer.is_empty()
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
