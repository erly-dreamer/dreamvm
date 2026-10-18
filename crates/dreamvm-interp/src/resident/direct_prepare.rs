//! Direct BIF argument preparation.

use crate::*;

// Preserve inline scheduler handoffs without allocating on the Err path.
#[allow(clippy::result_large_err)]
impl<P: SchedulingPolicy> ProcessImpl<P> {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn prepare_direct_process_bif_call(
        &mut self,
        bif: dreamvm_process::ProcessBifIndex,
        site: ResidentStatelessBifSite,
        destination: Register,
        fail: Label,
        tail: bool,
        owner: ExecutionModuleDispatchBorrow,
        argument_count: usize,
    ) -> Result<ResidentProcessBifCall, ResidentStatelessBifFailure> {
        if argument_count > self.x_regs.len() {
            return Err(ResidentStatelessBifFailure::ForeignOperand);
        }
        if self.resident_stateless_bif.is_some() {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        let prepared_destination = self
            .reserve_operand_destination(destination)
            .map_err(|_| ResidentStatelessBifFailure::DestinationReservation)?;
        let resume_ip = self.ip;
        let continuation_ip = if tail {
            None
        } else {
            Some(
                resume_ip
                    .checked_add(1)
                    .ok_or(ResidentStatelessBifFailure::DestinationReservation)?,
            )
        };
        let failure_ip = if fail == Label::NO_FAIL {
            None
        } else {
            Some(
                resolve_label(&owner, fail)
                    .map_err(|_| ResidentStatelessBifFailure::DestinationReservation)?,
            )
        };
        Ok(ResidentProcessBifCall {
            bif,
            resume_ip,
            continuation_ip,
            failure_ip,
            site,
            destination,
            prepared_destination,
            fail,
            tail,
            owner,
            argument_count,
            materialized_target: None,
            _thread_bound: core::marker::PhantomData,
        })
    }

    /// Convert one fully materialized inline process-BIF operand cohort into
    /// the same direct process-BIF call used by CallExt.
    pub(crate) fn materialized_inline_process_bif_call(
        &mut self,
        bif: dreamvm_process::ProcessBifIndex,
        expected_site: ResidentStatelessBifSite,
        expected_arguments: usize,
    ) -> Result<ResidentProcessBifCall, ResidentStatelessBifFailure> {
        let holder = self
            .resident_stateless_bif
            .as_ref()
            .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
        if holder.resume_ip != self.ip
            || holder.target != ResidentBifTarget::InlineProcessBif(bif)
            || holder.site != expected_site
            || !holder.literals_ready
            || holder.terminal.is_some()
            || holder.exception.is_some()
            || holder.arguments.len() != expected_arguments
        {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        let target = PreparedResidentStatelessBifTarget {
            generation: holder.generation,
            _thread_bound: core::marker::PhantomData,
        };
        let resume_ip = holder.resume_ip;
        let tail = holder.tail;
        let destination = holder.destination;
        let fail = holder.fail;
        let site = holder.site;
        let owner = holder.owner.shared_dispatch_borrow();
        let argument_count = holder.arguments.len();
        let prepared_destination = self
            .reserve_operand_destination(destination)
            .map_err(|_| ResidentStatelessBifFailure::DestinationReservation)?;
        let continuation_ip = if tail {
            None
        } else {
            Some(
                resume_ip
                    .checked_add(1)
                    .ok_or(ResidentStatelessBifFailure::DestinationReservation)?,
            )
        };
        let failure_ip = if fail == Label::NO_FAIL {
            None
        } else {
            Some(
                resolve_label(&owner, fail)
                    .map_err(|_| ResidentStatelessBifFailure::DestinationReservation)?,
            )
        };
        Ok(ResidentProcessBifCall {
            bif,
            resume_ip,
            continuation_ip,
            failure_ip,
            site,
            destination,
            prepared_destination,
            fail,
            tail,
            owner,
            argument_count,
            materialized_target: Some(target),
            _thread_bound: core::marker::PhantomData,
        })
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "the exact callee joins the existing destination, owner and recipe qualifications"
    )]
    pub(crate) fn prepare_direct_port_call(
        &mut self,
        destination: Register,
        tail: bool,
        owner: ExecutionModuleDispatchBorrow,
        argument_count: usize,
        recipe: ResidentPortCallRecipe,
        module_name: &str,
        function_name: &str,
    ) -> Result<ResidentPortSettlementRequest, ResidentStatelessBifFailure> {
        if argument_count > self.x_regs.len() || self.resident_stateless_bif.is_some() {
            return Err(ResidentStatelessBifFailure::ForeignOperand);
        }
        if tail && (self.direct_tail_return_pending || self.direct_tail_return_after_yielding) {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        let callee = (
            erly_symbols::Atom::from_utf8(module_name.as_bytes())
                .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?,
            erly_symbols::Atom::from_utf8(function_name.as_bytes())
                .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?,
        );
        let prepared_destination = self
            .reserve_operand_destination(destination)
            .map_err(|_| ResidentStatelessBifFailure::DestinationReservation)?;
        let resume_ip = self.ip;
        let continuation_ip = if tail {
            None
        } else {
            Some(
                resume_ip
                    .checked_add(1)
                    .ok_or(ResidentStatelessBifFailure::DestinationReservation)?,
            )
        };
        Ok(ResidentPortSettlementRequest {
            resume_ip,
            continuation_ip,
            destination,
            prepared_destination,
            tail,
            _retained_owner: owner,
            argument_count,
            callee,
            recipe: Box::new(Some(recipe)),
            _thread_bound: core::marker::PhantomData,
        })
    }

    pub(crate) fn prepare_operand(
        &mut self,
        operand: &Operand,
        destination: Register,
        owner: &ExecutionModuleDispatchBorrow,
        resume_ip: usize,
    ) -> Result<PreparedOperand, InterpError> {
        match operand {
            Operand::Register(reg @ Register::X(index)) => {
                let index = usize::from(*index);
                if index < self.x_regs.len() {
                    Ok(PreparedOperand::Register(*reg))
                } else if index < X_REG_COUNT {
                    Ok(PreparedOperand::UnwrittenX)
                } else {
                    Err(InterpError::RegisterOutOfBounds { reg: *reg })
                }
            }
            Operand::Register(reg @ Register::Y(index)) => {
                if usize::from(*index) < self.y_top {
                    Ok(PreparedOperand::Register(*reg))
                } else {
                    Err(InterpError::RegisterOutOfBounds { reg: *reg })
                }
            }
            Operand::Literal(value) => {
                let owner = owner.shared_dispatch_borrow();
                let destination = self.reserve_operand_destination(destination)?;
                resume_ip
                    .checked_add(1)
                    .ok_or(OperandMaterializationFailure::DestinationReservation)?;
                let plan = match value.as_ref() {
                    ModuleValue::Small(value) => ResidentOperandPlan::Small(*value),
                    ModuleValue::Atom(atom) => {
                        if owner.activated_module().atom(*atom).is_none() {
                            return Err(OperandMaterializationFailure::ForeignLocus.into());
                        }
                        ResidentOperandPlan::Atom(*atom)
                    }
                    ModuleValue::Nil => ResidentOperandPlan::Nil,
                    ModuleValue::Image(index) => {
                        if owner.module().literal_image.get(*index).is_none() {
                            return Err(OperandMaterializationFailure::ForeignLocus.into());
                        }
                        ResidentOperandPlan::Image(*index)
                    }
                };
                if let Some(holder) = self.resident_operand.as_ref() {
                    if holder.resume_ip == resume_ip
                        && holder.plan == plan
                        && holder.destination == destination
                        && holder.owner.same_dispatch_owner(&owner)
                        && holder.values.len() == 1
                        && holder.ready
                    {
                        return Ok(PreparedOperand::Resident {
                            generation: holder.generation,
                        });
                    }
                    return Err(OperandMaterializationFailure::StaleRequest.into());
                }
                let generation = self
                    .next_resident_operand_generation
                    .ok_or(OperandMaterializationFailure::GenerationExhausted)?;
                let mut values = Vec::new();
                values
                    .try_reserve_exact(1)
                    .map_err(|_| OperandMaterializationFailure::HolderAllocation)?;
                if values.capacity() != 1 {
                    return Err(OperandMaterializationFailure::HolderAllocation.into());
                }
                values.push(self.nil_word);
                let next_generation = generation
                    .get()
                    .checked_add(1)
                    .and_then(core::num::NonZeroU64::new);
                let holder = ResidentOperandCohort {
                    generation,
                    resume_ip,
                    owner: owner.shared(),
                    plan,
                    destination,
                    values: values.into_boxed_slice(),
                    ready: false,
                };

                // A literal move has no resident register source. Once every
                // fallible request resource above is ready, the old destination
                // is semantically dead even while the same instruction waits for
                // its activated literal. Retire that exact word before publishing
                // the holder so a preceding live-prefix collection cannot leave a
                // dead direct word outside the current owner in the complete
                // suspended root inventory. Register moves, including src == dst,
                // never enter this branch.
                *self.prepared_operand_destination_slot(destination) = self.nil_word;
                self.next_resident_operand_generation = next_generation;
                self.resident_operand = Some(holder);
                Err(InterpError::OperandMaterializationRequested {
                    request: OperandMaterializationRequest {
                        generation,
                        resume_ip,
                        owner,
                        plan,
                        destination,
                        value: **value,
                        _thread_bound: core::marker::PhantomData,
                    },
                })
            }
        }
    }

    pub(crate) fn write_process_word(
        &mut self,
        destination: Register,
        value: ProcessWord,
    ) -> Result<(), InterpError> {
        match destination {
            Register::X(index) => {
                let index = usize::from(index);
                if !self.ensure_x(index) {
                    return Err(InterpError::RegisterOutOfBounds { reg: destination });
                }
                self.x_regs[index] = value;
            }
            Register::Y(index) => {
                let index = usize::from(index);
                if index >= self.y_top {
                    return Err(InterpError::RegisterOutOfBounds { reg: destination });
                }
                self.y_stack[self.y_top - 1 - index] = value;
            }
        }
        Ok(())
    }

    pub(crate) fn resident_process_word(
        &self,
        coordinate: Register,
    ) -> Result<ProcessWord, InterpError> {
        match coordinate {
            Register::X(index) => {
                let index = usize::from(index);
                if let Some(word) = self.x_regs.get(index) {
                    Ok(*word)
                } else if index < X_REG_COUNT {
                    Ok(self.nil_word)
                } else {
                    Err(InterpError::RegisterOutOfBounds { reg: coordinate })
                }
            }
            Register::Y(index) => {
                let index = usize::from(index);
                if index < self.y_top {
                    Ok(self.y_stack[self.y_top - 1 - index])
                } else {
                    Err(InterpError::RegisterOutOfBounds { reg: coordinate })
                }
            }
        }
    }

    pub(crate) fn prepared_operand_destination_slot(
        &mut self,
        destination: ResidentOperandDestination,
    ) -> &mut ProcessWord {
        match destination {
            ResidentOperandDestination::X {
                index,
                required_len,
            } => {
                assert!(self.x_regs.capacity() >= required_len);
                if self.x_regs.len() < required_len {
                    self.x_regs.resize(required_len, self.nil_word);
                }
                &mut self.x_regs[index]
            }
            ResidentOperandDestination::Y { physical_index } => &mut self.y_stack[physical_index],
        }
    }

    pub(crate) fn prepare_select_val(
        &mut self,
        source: &Operand,
        fail: Label,
        cases: &[(ModuleValue, Label)],
        owner: ExecutionModuleDispatchBorrow,
        resume_ip: usize,
    ) -> Result<Label, InterpError> {
        if cases.is_empty() {
            return Ok(fail);
        }

        let literal_source = matches!(source, Operand::Literal(_));
        if let Some(holder) = self.resident_select_val.as_ref() {
            let labels_match = holder.labels.len() == cases.len()
                && holder
                    .labels
                    .iter()
                    .copied()
                    .eq(cases.iter().map(|(_, label)| *label));
            if holder.resume_ip == resume_ip
                && holder.fail == fail
                && holder.literal_source == literal_source
                && holder.values.len() == cases.len() + 1
                && holder.owner.same_dispatch_owner(&owner)
                && labels_match
                && let Some(target) = holder.target
            {
                let generation = holder.generation;
                let retired = self
                    .resident_select_val
                    .take()
                    .expect("a ready select_val cohort remains installed");
                assert_eq!(retired.generation, generation);
                return Ok(target);
            }
            return Err(SelectValMaterializationFailure::StaleRequest.into());
        }

        let source_word = match source {
            Operand::Literal(_) => self.nil_word,
            Operand::Register(reg @ Register::X(index)) => {
                let index = usize::from(*index);
                if index >= X_REG_COUNT {
                    return Err(InterpError::RegisterOutOfBounds { reg: *reg });
                }
                self.x_regs.get(index).copied().unwrap_or(self.nil_word)
            }
            Operand::Register(reg @ Register::Y(index)) => {
                let index = usize::from(*index);
                if index >= self.y_top {
                    return Err(InterpError::RegisterOutOfBounds { reg: *reg });
                }
                self.y_stack[self.y_top - 1 - index]
            }
        };

        let activated_count = cases
            .len()
            .checked_add(usize::from(literal_source))
            .ok_or(SelectValMaterializationFailure::HolderAllocation)?;
        let mut activated = Vec::new();
        activated
            .try_reserve_exact(activated_count)
            .map_err(|_| SelectValMaterializationFailure::HolderAllocation)?;
        if activated.capacity() != activated_count {
            return Err(SelectValMaterializationFailure::HolderAllocation.into());
        }
        if let Operand::Literal(value) = source {
            activated.push(ResidentActivatedOperandCoordinate {
                owner: ResidentActivatedOperandOwner::Execution,
                value: **value,
            });
        }
        for (value, _) in cases {
            activated.push(ResidentActivatedOperandCoordinate {
                owner: ResidentActivatedOperandOwner::Execution,
                value: *value,
            });
        }

        let value_count = cases
            .len()
            .checked_add(1)
            .ok_or(SelectValMaterializationFailure::HolderAllocation)?;
        let mut values = Vec::new();
        values
            .try_reserve_exact(value_count)
            .map_err(|_| SelectValMaterializationFailure::HolderAllocation)?;
        if values.capacity() != value_count {
            return Err(SelectValMaterializationFailure::HolderAllocation.into());
        }
        values.resize(value_count, self.nil_word);
        values[0] = source_word;

        let mut labels = Vec::new();
        labels
            .try_reserve_exact(cases.len())
            .map_err(|_| SelectValMaterializationFailure::HolderAllocation)?;
        if labels.capacity() != cases.len() {
            return Err(SelectValMaterializationFailure::HolderAllocation.into());
        }
        labels.extend(cases.iter().map(|(_, label)| *label));

        let generation = self
            .next_resident_select_val_generation
            .ok_or(SelectValMaterializationFailure::GenerationExhausted)?;
        self.resident_select_val = Some(ResidentSelectValCohort {
            generation,
            resume_ip,
            owner: owner.shared(),
            fail,
            labels: labels.into_boxed_slice(),
            values: values.into_boxed_slice(),
            literal_source,
            target: None,
        });
        self.next_resident_select_val_generation = generation
            .get()
            .checked_add(1)
            .and_then(core::num::NonZeroU64::new);
        Err(InterpError::SelectValMaterializationRequested {
            request: SelectValMaterializationRequest {
                generation,
                resume_ip,
                owner,
                literal_source,
                case_count: cases.len(),
                values: activated.into_boxed_slice(),
                _thread_bound: core::marker::PhantomData,
            },
        })
    }

    pub(crate) fn validate_resident_select_val_request(
        &self,
        request: &SelectValMaterializationRequest,
    ) -> Result<(), SelectValMaterializationFailure> {
        let holder = self
            .resident_select_val
            .as_ref()
            .ok_or(SelectValMaterializationFailure::StaleRequest)?;
        if holder.generation != request.generation
            || holder.resume_ip != request.resume_ip
            || !holder.owner.same_dispatch_owner(&request.owner)
            || holder.literal_source != request.literal_source
            || holder.labels.len() != request.case_count
            || request.case_count.checked_add(1) != Some(holder.values.len())
            || holder.target.is_some()
        {
            return Err(SelectValMaterializationFailure::StaleRequest);
        }
        Ok(())
    }

    // Keep both exact generation owners and their prepared input cohorts
    // explicit at the single record-materialization admission boundary.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn request_put_record_materialization(
        &mut self,
        destination: Register,
        execution_owner: ExecutionModuleDispatchBorrow,
        definition_owner: Option<ExecutionModuleDispatchBorrow>,
        kind: PutRecordMaterializationKind,
        existing_inputs: Vec<ProcessWord>,
        activated: Vec<ResidentActivatedOperandCoordinate>,
        recipe: PutRecordBuildRecipe,
    ) -> Result<DispatchStep, InterpError> {
        if self.resident_put_record.is_some() {
            return Err(PutRecordMaterializationFailure::StaleRequest.into());
        }
        let activated_count = activated.len();
        #[cfg(feature = "native-record-admission-buffer-reuse")]
        let activated = if activated.capacity() == activated_count {
            activated.into_boxed_slice()
        } else {
            let mut exact_activated = Vec::new();
            exact_activated
                .try_reserve_exact(activated_count)
                .map_err(|_| PutRecordMaterializationFailure::HolderAllocation)?;
            if exact_activated.capacity() != activated_count {
                return Err(PutRecordMaterializationFailure::HolderAllocation.into());
            }
            exact_activated.extend(activated);
            exact_activated.into_boxed_slice()
        };
        #[cfg(not(feature = "native-record-admission-buffer-reuse"))]
        let activated = {
            let mut exact_activated = Vec::new();
            exact_activated
                .try_reserve_exact(activated_count)
                .map_err(|_| PutRecordMaterializationFailure::HolderAllocation)?;
            if exact_activated.capacity() != activated_count {
                return Err(PutRecordMaterializationFailure::HolderAllocation.into());
            }
            exact_activated.extend(activated);
            exact_activated.into_boxed_slice()
        };
        let prepared_destination = self
            .reserve_operand_destination(destination)
            .map_err(|_| PutRecordMaterializationFailure::DestinationReservation)?;
        let continuation_ip = self
            .ip
            .checked_add(1)
            .ok_or(PutRecordMaterializationFailure::DestinationReservation)?;
        let existing_input_count = existing_inputs.len();
        let value_count = existing_input_count
            .checked_add(1)
            .ok_or(PutRecordMaterializationFailure::HolderAllocation)?;
        #[cfg(feature = "native-record-admission-buffer-reuse")]
        let values = if existing_inputs.capacity() == existing_input_count {
            let mut values = existing_inputs;
            if values.try_reserve_exact(1).is_ok() && values.capacity() == value_count {
                values.push(self.nil_word);
                values
            } else {
                let mut exact_values = Vec::new();
                exact_values
                    .try_reserve_exact(value_count)
                    .map_err(|_| PutRecordMaterializationFailure::HolderAllocation)?;
                if exact_values.capacity() != value_count {
                    return Err(PutRecordMaterializationFailure::HolderAllocation.into());
                }
                exact_values.extend(values);
                exact_values.push(self.nil_word);
                exact_values
            }
        } else {
            let mut exact_values = Vec::new();
            exact_values
                .try_reserve_exact(value_count)
                .map_err(|_| PutRecordMaterializationFailure::HolderAllocation)?;
            if exact_values.capacity() != value_count {
                return Err(PutRecordMaterializationFailure::HolderAllocation.into());
            }
            exact_values.extend(existing_inputs);
            exact_values.push(self.nil_word);
            exact_values
        };
        #[cfg(not(feature = "native-record-admission-buffer-reuse"))]
        let mut values = Vec::new();
        #[cfg(not(feature = "native-record-admission-buffer-reuse"))]
        values
            .try_reserve_exact(value_count)
            .map_err(|_| PutRecordMaterializationFailure::HolderAllocation)?;
        #[cfg(not(feature = "native-record-admission-buffer-reuse"))]
        values.extend(existing_inputs);
        #[cfg(not(feature = "native-record-admission-buffer-reuse"))]
        values.push(self.nil_word);
        #[cfg(not(feature = "native-record-admission-buffer-reuse"))]
        if values.capacity() != value_count {
            return Err(PutRecordMaterializationFailure::HolderAllocation.into());
        }
        let generation = self
            .next_resident_put_record_generation
            .ok_or(PutRecordMaterializationFailure::GenerationExhausted)?;
        self.next_resident_put_record_generation = generation
            .get()
            .checked_add(1)
            .and_then(core::num::NonZeroU64::new);
        self.resident_put_record = Some(ResidentPutRecordCohort {
            generation,
            resume_ip: self.ip,
            continuation_ip,
            destination,
            prepared_destination,
            execution_owner: execution_owner.shared(),
            definition_owner: definition_owner.as_ref().map(|owner| owner.shared()),
            existing_input_count,
            kind,
            values: values.into_boxed_slice(),
            ready: false,
        });
        Err(InterpError::PutRecordMaterializationRequested {
            request: PutRecordMaterializationRequest {
                generation,
                resume_ip: self.ip,
                destination,
                execution_owner,
                definition_owner,
                existing_input_count,
                kind,
                activated,
                recipe,
                _thread_bound: core::marker::PhantomData,
            },
        })
    }

    pub(crate) fn validate_put_record_request(
        &self,
        request: &PutRecordMaterializationRequest,
    ) -> Result<(), PutRecordMaterializationFailure> {
        let holder = self
            .resident_put_record
            .as_ref()
            .ok_or(PutRecordMaterializationFailure::StaleRequest)?;
        let definitions_match = match (&holder.definition_owner, &request.definition_owner) {
            (Some(holder), Some(request)) => holder.same_activated_generation(request),
            (None, None) => true,
            _ => false,
        };
        if holder.generation != request.generation
            || holder.resume_ip != request.resume_ip
            || holder.destination != request.destination
            || !holder
                .execution_owner
                .same_dispatch_owner(&request.execution_owner)
            || !definitions_match
            || holder.existing_input_count != request.existing_input_count
            || holder.kind != request.kind
            || holder.values.len() != holder.existing_input_count + 1
            || !self.prepared_operand_destination_matches(
                holder.destination,
                holder.prepared_destination,
            )
            || holder.ready
        {
            return Err(PutRecordMaterializationFailure::StaleRequest);
        }
        Ok(())
    }

    pub(crate) fn finish_ready_put_record(
        &mut self,
        destination: Register,
        owner: &ExecutionModuleDispatchBorrow,
    ) -> Result<bool, PutRecordMaterializationFailure> {
        let Some(holder) = self.resident_put_record.as_ref() else {
            return Ok(false);
        };
        if holder.resume_ip != self.ip
            || holder.destination != destination
            || !holder.execution_owner.same_dispatch_owner(owner)
            || holder.kind != PutRecordMaterializationKind::Record
            || !holder.ready
        {
            return Err(PutRecordMaterializationFailure::StaleRequest);
        }
        let holder = self
            .resident_put_record
            .take()
            .expect("a ready put_record holder remains installed");
        let value = holder
            .values
            .last()
            .copied()
            .ok_or(PutRecordMaterializationFailure::StaleRequest)?;
        *self.prepared_operand_destination_slot(holder.prepared_destination) = value;
        self.ip = holder.continuation_ip;
        Ok(true)
    }

    pub(crate) fn prepare_module_info(
        &mut self,
        owner: ExecutionModuleDispatchBorrow,
        module: Atom,
        key: ModuleInfoKey,
        stripped: bool,
        resume_ip: usize,
        site: ModuleInfoDispatchSite,
    ) -> Result<ProcessWord, InterpError> {
        if let Some(holder) = self.resident_module_info.as_ref() {
            if holder.resume_ip == resume_ip
                && holder.site == site
                && holder.module == module
                && holder.key == key
                && holder.owner.same_activated_generation(&owner)
                && holder.ready
            {
                let ready = self
                    .resident_module_info
                    .take()
                    .expect("a matched module-info holder remains present");
                return Ok(ready.value);
            }
            return Err(ModuleInfoMaterializationFailure::StaleRequest.into());
        }

        let literals = prepare_module_info_literals(&owner, key, stripped)?;
        let generation = self
            .next_resident_module_info_generation
            .ok_or(ModuleInfoMaterializationFailure::GenerationExhausted)?;
        self.next_resident_module_info_generation = generation
            .get()
            .checked_add(1)
            .and_then(core::num::NonZeroU64::new);
        self.resident_module_info = Some(ResidentModuleInfoCohort {
            generation,
            resume_ip,
            site,
            owner: owner.shared(),
            module: module.clone(),
            key,
            value: self.nil_word,
            ready: false,
        });
        Err(InterpError::ModuleInfoMaterializationRequested {
            request: ModuleInfoMaterializationRequest {
                generation,
                resume_ip,
                site,
                owner,
                module,
                key,
                stripped,
                literals: literals.into_boxed_slice(),
                _thread_bound: core::marker::PhantomData,
            },
        })
    }

    pub(crate) fn validate_module_info_request(
        &self,
        request: &ModuleInfoMaterializationRequest,
    ) -> Result<(), ModuleInfoMaterializationFailure> {
        let holder = self
            .resident_module_info
            .as_ref()
            .ok_or(ModuleInfoMaterializationFailure::StaleRequest)?;
        if holder.generation != request.generation
            || holder.resume_ip != request.resume_ip
            || holder.site != request.site
            || holder.module != request.module
            || holder.key != request.key
            || !holder.owner.same_dispatch_owner(&request.owner)
            || holder.ready
        {
            return Err(ModuleInfoMaterializationFailure::StaleRequest);
        }
        Ok(())
    }

    pub(crate) fn is_ready_module_info_replay(
        &self,
        resume_ip: usize,
        site: ModuleInfoDispatchSite,
    ) -> bool {
        self.resident_module_info.as_ref().is_some_and(|holder| {
            holder.ready && holder.resume_ip == resume_ip && holder.site == site
        })
    }
}
