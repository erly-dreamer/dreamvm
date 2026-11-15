//! Resident operand targets.

use crate::*;

// Preserve inline scheduler handoffs without allocating on the Err path.
#[allow(clippy::result_large_err)]
impl ProcessImpl {
    /// Validate one request and retain its allocation-free destination.
    #[doc(hidden)]
    pub fn prepare_resident_operand_target(
        &self,
        request: &OperandMaterializationRequest,
    ) -> Result<PreparedResidentOperandTarget, OperandMaterializationFailure> {
        self.validate_resident_operand_request(request)?;
        Ok(PreparedResidentOperandTarget {
            generation: request.generation,
            _thread_bound: core::marker::PhantomData,
        })
    }

    /// Retire one exact unpublished request after any precommit failure.
    #[doc(hidden)]
    pub fn abort_resident_operand(
        &mut self,
        request: OperandMaterializationRequest,
    ) -> Result<(), OperandMaterializationFailure> {
        self.validate_resident_operand_request(&request)?;
        let retired = self
            .resident_operand
            .take()
            .ok_or(OperandMaterializationFailure::StaleRequest)?;
        if retired.generation != request.generation {
            self.resident_operand = Some(retired);
            return Err(OperandMaterializationFailure::StaleRequest);
        }
        Ok(())
    }

    /// Mint the exact infallible postcommit partition for one prepared target.
    #[doc(hidden)]
    pub fn resident_operand_result_partition(
        &mut self,
        target: PreparedResidentOperandTarget,
    ) -> ResidentOperandResultPartition<'_> {
        let holder = self
            .resident_operand
            .as_deref_mut()
            .expect("a prepared operand target retains its resident holder");
        assert_eq!(holder.generation, target.generation);
        assert!(!holder.ready);
        assert_eq!(holder.values.len(), 1);
        ResidentOperandResultPartition {
            holder,
            _thread_bound: core::marker::PhantomData,
        }
    }

    /// Validate one activated list projection before its heap transaction.
    #[doc(hidden)]
    pub fn prepare_list_deconstruction_target(
        &self,
        request: &ListDeconstructionRequest,
    ) -> Result<PreparedListDeconstructionTarget, ListDeconstructionFailure> {
        let same_owner = self
            .dispatch_module
            .as_ref()
            .is_some_and(|owner| request.owner.same_owner(owner));
        let destinations_valid = match request.destination {
            ListDeconstructionDestination::Head { register, prepared }
            | ListDeconstructionDestination::Tail { register, prepared } => {
                self.prepared_operand_destination_matches(register, prepared)
            }
            ListDeconstructionDestination::HeadTail {
                head_register,
                head_prepared,
                tail_register,
                tail_prepared,
            } => {
                self.prepared_operand_destination_matches(head_register, head_prepared)
                    && self.prepared_operand_destination_matches(tail_register, tail_prepared)
            }
        };
        if self.ip != request.resume_ip
            || request.continuation_ip != request.resume_ip.saturating_add(1)
            || !same_owner
            || !destinations_valid
        {
            return Err(ListDeconstructionFailure::StaleRequest);
        }
        Ok(PreparedListDeconstructionTarget {
            continuation_ip: request.continuation_ip,
            destination: request.destination,
            _thread_bound: core::marker::PhantomData,
        })
    }

    /// Retire one exact unpublished list projection after a precommit failure.
    #[doc(hidden)]
    pub fn abort_list_deconstruction(
        &self,
        request: ListDeconstructionRequest,
    ) -> Result<(), ListDeconstructionFailure> {
        let _prepared = self.prepare_list_deconstruction_target(&request)?;
        drop(request);
        Ok(())
    }

    /// Commit one already installed and projected cons without a failure edge.
    #[doc(hidden)]
    pub fn finish_list_deconstruction(
        &mut self,
        target: PreparedListDeconstructionTarget,
        head: ProcessWord,
        tail: ProcessWord,
    ) {
        self.commit_list_deconstruction(target, head, tail);
    }

    /// Validate one activated tuple-child request before its heap transaction.
    #[doc(hidden)]
    pub fn prepare_tuple_element_projection_target(
        &self,
        request: &TupleElementProjectionRequest,
    ) -> Result<PreparedTupleElementProjectionTarget, TupleElementProjectionFailure> {
        let same_owner = self
            .dispatch_module
            .as_ref()
            .is_some_and(|owner| request.owner.same_owner(owner));
        if self.ip != request.resume_ip
            || request.continuation_ip != request.resume_ip.saturating_add(1)
            || !same_owner
            || !self.prepared_operand_destination_matches(
                request.destination,
                request.prepared_destination,
            )
        {
            return Err(TupleElementProjectionFailure::StaleRequest);
        }
        Ok(PreparedTupleElementProjectionTarget {
            continuation_ip: request.continuation_ip,
            prepared_destination: request.prepared_destination,
            _thread_bound: core::marker::PhantomData,
        })
    }

    /// Retire one exact unpublished tuple-child request after precommit failure.
    #[doc(hidden)]
    pub fn abort_tuple_element_projection(
        &self,
        request: TupleElementProjectionRequest,
    ) -> Result<(), TupleElementProjectionFailure> {
        let _prepared = self.prepare_tuple_element_projection_target(&request)?;
        drop(request);
        Ok(())
    }

    /// Publish one already installed tuple child without a failure edge.
    #[doc(hidden)]
    pub fn finish_tuple_element_projection(
        &mut self,
        target: PreparedTupleElementProjectionTarget,
        value: ProcessWord,
    ) {
        self.commit_tuple_element_projection(target, value);
    }

    /// Validate one shallow tuple-update request before heap preparation.
    #[doc(hidden)]
    pub fn prepare_update_record_materialization_target(
        &self,
        request: &UpdateRecordMaterializationRequest,
    ) -> Result<PreparedUpdateRecordMaterializationTarget, UpdateRecordMaterializationFailure> {
        let same_owner = self
            .dispatch_module
            .as_ref()
            .is_some_and(|owner| request.owner.same_owner(owner));
        if self.ip != request.resume_ip
            || request.continuation_ip != request.resume_ip.saturating_add(1)
            || !same_owner
            || !self.prepared_operand_destination_matches(
                request.destination,
                request.prepared_destination,
            )
        {
            return Err(UpdateRecordMaterializationFailure::StaleRequest);
        }
        Ok(PreparedUpdateRecordMaterializationTarget {
            continuation_ip: request.continuation_ip,
            prepared_destination: request.prepared_destination,
            _thread_bound: core::marker::PhantomData,
        })
    }

    /// Pin only the exact register cohort of an unpublished record request.
    ///
    /// # Errors
    /// Returns a stale target, allocation, or owner-projection refusal before mutation.
    #[doc(hidden)]
    pub fn pin_update_record_materialization_roots(
        &self,
        request: &UpdateRecordMaterializationRequest,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
    ) -> Result<Vec<dreamvm_term::RegionSetPinnedTerm>, UpdateRecordMaterializationFailure> {
        let _prepared = self.prepare_update_record_materialization_target(request)?;
        let mut pins = Vec::new();
        pins.try_reserve_exact(request.registers.len())
            .map_err(|_| UpdateRecordMaterializationFailure::RootInventory)?;
        for register in &request.registers {
            let word = match *register {
                Register::X(index)
                    if usize::from(index) < self.x_regs.len()
                        || usize::from(index) < X_REG_COUNT =>
                {
                    self.x_regs
                        .get(usize::from(index))
                        .copied()
                        .unwrap_or(self.nil_word)
                }
                Register::Y(index) if usize::from(index) < self.y_top => {
                    self.y_stack[self.y_top - 1 - usize::from(index)]
                }
                _ => return Err(UpdateRecordMaterializationFailure::StaleRequest),
            };
            pins.push(
                scope
                    .with_term_ref(word, |value| {
                        dreamvm_gc::ProcessTermScope::pin_term_ref(&value)
                    })
                    .map_err(|_| UpdateRecordMaterializationFailure::ForeignLocus)?
                    .map_err(|_| UpdateRecordMaterializationFailure::ForeignLocus)?,
            );
        }
        Ok(pins)
    }

    /// Retire one exact unpublished tuple-update request.
    #[doc(hidden)]
    pub fn abort_update_record_materialization(
        &self,
        request: UpdateRecordMaterializationRequest,
    ) -> Result<(), UpdateRecordMaterializationFailure> {
        let _prepared = self.prepare_update_record_materialization_target(&request)?;
        drop(request);
        Ok(())
    }

    /// Publish one committed shallow tuple update with no failure edge.
    #[doc(hidden)]
    pub fn finish_update_record_materialization(
        &mut self,
        target: PreparedUpdateRecordMaterializationTarget,
        value: ProcessWord,
    ) {
        self.commit_update_record_materialization(target, value);
    }

    /// Lend the exact task-private receive candidate.
    ///
    /// The callback cannot retain the candidate reference. The process-owned
    /// terminal validates it against the inventoried mailbox payload directly;
    /// later writes to the original destination register are irrelevant.
    #[doc(hidden)]
    pub fn with_resident_receive_removal_source<R>(
        &self,
        request: &ResidentReceiveRemovalRequest,
        read: impl for<'candidate> FnOnce(&'candidate dreamvm_process::ResidentReceiveCandidate) -> R,
    ) -> Result<R, ResidentReceiveFailure> {
        let Some(crate::ResidentReceiveCandidateHolder::Selected {
            candidate,
            selection_ip,
        }) = self.resident_receive_candidate.as_ref()
        else {
            return Err(ResidentReceiveFailure::StaleCandidate);
        };
        if candidate.generation() != request.generation
            || *selection_ip != request.selection_ip
            || request.resume_ip != self.ip
        {
            return Err(ResidentReceiveFailure::StaleCandidate);
        }
        Ok(read(candidate))
    }

    /// Finish one trace-settled selected receive exactly once.
    #[doc(hidden)]
    pub fn finish_resident_receive_removal(&mut self, request: ResidentReceiveRemovalRequest) {
        self.with_resident_receive_removal_source(&request, |_| ())
            .expect("a prevalidated selected receive remains exact through commit");
        let next_ip = request
            .resume_ip
            .checked_add(1)
            .expect("a live remove_message instruction has one successor slot");
        let Some(crate::ResidentReceiveCandidateHolder::Selected { selection_ip, .. }) =
            self.resident_receive_candidate.take()
        else {
            unreachable!("a prevalidated selected receive retains its candidate barrier");
        };
        assert_eq!(selection_ip, request.selection_ip);
        self.ip = next_ip;
    }

    /// Retire the rootless receive barrier during contained process exit.
    #[doc(hidden)]
    pub fn abort_resident_receive_candidate(&mut self) {
        self.resident_receive_candidate = None;
    }

    /// Check the original selected seat before required self-signal service.
    #[doc(hidden)]
    pub fn validate_receive_candidate_before_self_signal_drain(
        &self,
        inbox: &dreamvm_process::Inbox,
    ) -> Result<(), dreamvm_process::ResidentReceiveCandidateRejection> {
        if let Some(crate::ResidentReceiveCandidateHolder::Selected { candidate, .. }) =
            &self.resident_receive_candidate
        {
            inbox.validate_receive_candidate_before_self_signal_drain(candidate)?;
        }
        Ok(())
    }

    /// Refresh the same scalar seat after its required prefix settles.
    #[doc(hidden)]
    pub fn refresh_receive_candidate_after_self_signal_drain(
        &mut self,
        inbox: &mut dreamvm_process::Inbox,
    ) -> Result<(), dreamvm_process::ResidentReceiveCandidateRejection> {
        if let Some(crate::ResidentReceiveCandidateHolder::Selected { candidate, .. }) =
            &mut self.resident_receive_candidate
        {
            inbox.refresh_receive_candidate_after_self_signal_drain(candidate)?;
        }
        Ok(())
    }

    /// Whether ordinary ingress must remain behind one active receive scan.
    #[doc(hidden)]
    #[must_use]
    pub fn has_active_resident_receive_candidate(&self) -> bool {
        matches!(
            self.resident_receive_candidate,
            Some(crate::ResidentReceiveCandidateHolder::Selected { .. })
        )
    }

    /// Retain the one current BEAM cursor after an implicit query receive.
    ///
    /// This replaces only the scalar selection barrier. Its old matched word
    /// remains in the ordinary register and Inbox root inventories.
    #[doc(hidden)]
    pub fn authorize_current_receive_cursor(&mut self) {
        self.resident_receive_candidate = Some(crate::ResidentReceiveCandidateHolder::Current);
    }

    /// Validate one SelectVal request before entering the complete root scope.
    #[doc(hidden)]
    pub fn prepare_resident_select_val_target(
        &self,
        request: &SelectValMaterializationRequest,
    ) -> Result<PreparedResidentSelectValTarget, SelectValMaterializationFailure> {
        self.validate_resident_select_val_request(request)?;
        Ok(PreparedResidentSelectValTarget {
            generation: request.generation,
            _thread_bound: core::marker::PhantomData,
        })
    }

    /// Retire one exact unpublished SelectVal request after precommit failure.
    #[doc(hidden)]
    pub fn abort_resident_select_val(
        &mut self,
        request: SelectValMaterializationRequest,
    ) -> Result<(), SelectValMaterializationFailure> {
        self.validate_resident_select_val_request(&request)?;
        let retired = self
            .cold
            .as_mut_opt()
            .and_then(|cold| cold.resident_select_val.take())
            .ok_or(SelectValMaterializationFailure::StaleRequest)?;
        if retired.generation != request.generation {
            self.cold.ensure_mut().resident_select_val = Some(retired);
            return Err(SelectValMaterializationFailure::StaleRequest);
        }
        Ok(())
    }

    /// Validate one fresh-record request before entering the root scope.
    #[doc(hidden)]
    pub fn prepare_resident_put_record_target(
        &self,
        request: &PutRecordMaterializationRequest,
    ) -> Result<PreparedResidentPutRecordTarget, PutRecordMaterializationFailure> {
        self.validate_put_record_request(request)?;
        Ok(PreparedResidentPutRecordTarget {
            generation: request.generation,
            _thread_bound: core::marker::PhantomData,
        })
    }

    /// Retire one exact unpublished fresh-record request.
    #[doc(hidden)]
    pub fn abort_resident_put_record(
        &mut self,
        request: PutRecordMaterializationRequest,
    ) -> Result<(), PutRecordMaterializationFailure> {
        self.validate_put_record_request(&request)?;
        self.cold
            .as_mut_opt()
            .and_then(|cold| cold.resident_put_record.take())
            .ok_or(PutRecordMaterializationFailure::StaleRequest)?;
        Ok(())
    }

    /// Mint the sole postcommit result partition for a fresh record.
    #[doc(hidden)]
    pub fn resident_put_record_result_partition(
        &mut self,
        target: PreparedResidentPutRecordTarget,
    ) -> ResidentPutRecordResultPartition<'_> {
        let holder = self
            .cold
            .as_mut_opt()
            .and_then(|cold| cold.resident_put_record.as_deref_mut())
            .expect("a prepared put_record target retains its holder");
        assert_eq!(holder.generation, target.generation);
        let result = holder
            .values
            .last_mut()
            .expect("a put_record holder reserves one result slot");
        ResidentPutRecordResultPartition {
            slot: result,
            ready: &mut holder.ready,
            _thread_bound: core::marker::PhantomData,
        }
    }

    /// Replace one committed semantic failure with its resident exception.
    #[doc(hidden)]
    pub fn finish_resident_put_record_exception(
        &mut self,
        request: PutRecordMaterializationRequest,
    ) -> Result<(), PutRecordMaterializationFailure> {
        let holder = self
            .cold
            .resident_put_record
            .as_ref()
            .ok_or(PutRecordMaterializationFailure::StaleRequest)?;
        if holder.generation != request.generation
            || holder.kind != PutRecordMaterializationKind::Exception
            || !holder.ready
        {
            return Err(PutRecordMaterializationFailure::StaleRequest);
        }
        let holder = self
            .cold
            .as_mut_opt()
            .and_then(|cold| cold.resident_put_record.take())
            .expect("a ready put_record exception holder remains installed");
        let mut roles = [self.nil_word; dreamvm_error::RESIDENT_EXCEPTION_TERM_CAPACITY];
        roles[0] = *holder
            .values
            .last()
            .expect("a put_record exception reserves one result slot");
        let exception = ResidentExceptionInstallMetadata::fresh_reason(dreamvm_error::Class::Error)
            .finish_installed(roles, self.nil_word);
        self.install_resident_exception(exception);
        Ok(())
    }

    /// Mint the sole postcommit publication partition for this SelectVal batch.
    #[doc(hidden)]
    pub fn resident_select_val_result_partition(
        &mut self,
        target: &PreparedResidentSelectValTarget,
    ) -> ResidentSelectValResultPartition<'_> {
        let holder = self
            .cold
            .as_mut_opt()
            .and_then(|cold| cold.resident_select_val.as_deref_mut())
            .expect("a prepared select_val target retains its resident holder");
        assert_eq!(holder.generation, target.generation);
        assert!(holder.target.is_none());
        ResidentSelectValResultPartition {
            holder,
            _thread_bound: core::marker::PhantomData,
        }
    }

    /// Select the exact target through owner-joined lexical resident views.
    #[doc(hidden)]
    pub fn complete_resident_select_val(
        &mut self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        target: PreparedResidentSelectValTarget,
    ) -> Result<(), SelectValMaterializationFailure> {
        let holder = self
            .cold
            .as_mut_opt()
            .and_then(|cold| cold.resident_select_val.as_mut())
            .ok_or(SelectValMaterializationFailure::StaleRequest)?;
        if holder.generation != target.generation
            || holder.target.is_some()
            || holder.values.len() != holder.labels.len() + 1
        {
            return Err(SelectValMaterializationFailure::StaleRequest);
        }

        let source = holder.values[0];
        // OTP select_val compares scalar case words directly. A valid source
        // from another family misses every case, including a closure or list.
        let source_class = scope
            .with_term_ref(source, |value| value.class())
            .map_err(|_| SelectValMaterializationFailure::Projection)?
            .map_err(|_| SelectValMaterializationFailure::Projection)?;
        if !matches!(
            source_class,
            LexicalTermClass::Integer | LexicalTermClass::Float | LexicalTermClass::Atom
        ) {
            holder.target = Some(holder.fail);
            return Ok(());
        }

        let indexed = if holder.labels.len() >= DreamModule::SELECT_VAL_INDEX_MIN_CASES {
            let small = scope
                .with_term_ref(source, |value| value.as_small())
                .map_err(|_| SelectValMaterializationFailure::Projection)?;
            small.and_then(|value| {
                holder
                    .owner
                    .module()
                    .select_val_index_lookup(holder.resume_ip, value)
            })
        } else {
            None
        };

        let target = match indexed {
            Some(Some(target)) => target,
            Some(None) => holder.fail,
            None => {
                let mut target = holder.fail;
                for (case, label) in holder.values[1..].iter().zip(holder.labels.iter()) {
                    let equal = scope
                        .with_term_ref_pair(source, *case, |source, case| {
                            source.select_val_exact_scalar_equal(&case)
                        })
                        .map_err(|_| SelectValMaterializationFailure::Projection)?
                        .map_err(|_| SelectValMaterializationFailure::Projection)?
                        .ok_or(SelectValMaterializationFailure::InvalidCaseFamily)?;
                    if equal {
                        target = *label;
                        break;
                    }
                }
                target
            }
        };
        holder.target = Some(target);
        Ok(())
    }
}
