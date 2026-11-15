//! Lexical semantic operands and resident settlement.

use crate::*;

impl<'a, 'heap> ProcessBifCtx<'a, 'heap> {
    /// Lend this slot's sole Task workspace through all nested dispatch.
    #[doc(hidden)]
    pub fn with_lexical_semantics<R>(
        &mut self,
        workspace: &'a mut PreparedLexicalSemanticWorkspace,
        read_used_this_lease: &'a mut bool,
        zero_charge_lexical_root_admissions: &'a mut usize,
        run: impl FnOnce(&mut Self) -> R,
    ) -> R {
        assert!(
            self.lexical_semantics.is_none(),
            "one scheduler lease joins one lexical semantic workspace"
        );
        self.lexical_semantics = Some(ProcessBifLexicalSemantics {
            workspace,
            read_used_this_lease,
            zero_charge_lexical_root_admissions,
        });
        let result = run(self);
        self.lexical_semantics = None;
        result
    }
}

/// Per-VM scheduler info for `erlang:system_info/1`.
#[derive(Debug, Clone, Copy)]
pub struct SchedulerInfo {
    /// Total scheduler count (`system_info(schedulers)`), fixed at pool startup.
    pub scheduler_count: u32,
    /// Online scheduler count (`system_info(schedulers_online)`), the mutable
    /// value `erlang:system_flag(schedulers_online, N)` sets. Snapshotted from
    /// `VmRegistries::online_schedulers` each slot as a detached-context
    /// fallback; scheduled `system_info` calls read the live VM atomic so a
    /// same-slot change is visible immediately. Bounded by `scheduler_count`.
    pub online_count: u32,
    /// One-based ID of the scheduler driving this slot (`scheduler_id`).
    pub scheduler_id: u32,
    /// Whether SMP is enabled (`smp_support`).
    pub smp_support: bool,
    /// Distribution buffer busy limit in bytes (`+zdbbl`).
    ///
    /// OTP default: 1 048 576 bytes (1 MB, `ERTS_DE_BUSY_LIMIT` in
    /// `erts/emulator/beam/dist.h`). Surfaced by
    /// `erlang:system_info(dist_buf_busy_limit)`.
    pub dist_buf_busy_limit: u64,
}

// ---------------------------------------------------------------------------
// Test-only ProcessBifCtx constructor
// ---------------------------------------------------------------------------

#[cfg(test)]
pub(crate) struct TestBifServices {
    prepared_code: Arc<dreamvm_bif_erlang::prepared_code::PreparedCodeRegistry>,
    code_load_epoch: Arc<CodeLoadEpoch>,
    init_started_gate: Arc<InitStartedGate>,
}

#[cfg(test)]
impl TestBifServices {
    pub(crate) fn new() -> Self {
        Self {
            prepared_code: Arc::new(dreamvm_bif_erlang::prepared_code::PreparedCodeRegistry::new()),
            code_load_epoch: Arc::new(CodeLoadEpoch::new()),
            init_started_gate: Arc::new(InitStartedGate::new()),
        }
    }
}

#[cfg(test)]
impl<'a, 'heap> ProcessBifCtx<'a, 'heap> {
    /// Build a minimal `ProcessBifCtx` for unit tests.
    ///
    /// Shared handles borrow the test's owned fixture. Optional capabilities
    /// start absent; tests can lend additional owners for their exact scope.
    pub(crate) fn for_test(
        table: &'a mut ProcessTable,
        process_bif_table: &'a ProcessBifTable,
        atom_table: &'a AtomTable,
        handles: &'a TestBifServices,
    ) -> Self {
        let services = table.process_services();
        ProcessBifCtx {
            resident_ops: ResidentOps::bind(table),

            term_context: None,

            lexical_semantics: None,
            services: ProcessServicesCtx::Owned(services),

            vm_registries: None,
            current_process: None,
            running_slot: None,
            process_bif_table,
            native_entry_lookup: None,
            atom_table,
            prepared_code: &handles.prepared_code,
            native_local_entry_probe: None,
            code_load_epoch: &handles.code_load_epoch,

            resident_ets_registry: None,
            port_table: None,
            module_table: None,
            code_server: None,
            code_path: None,
            code_service: None,
            init_args: None,
            init_started_gate: &handles.init_started_gate,
            halt_request: None,
            halt_caller: false,
            persistent_term_table: None,
            scheduler_info: None,
        }
    }

    pub(crate) fn for_test_with_resident_ops(
        resident_ops: ResidentOps<'a, 'heap>,
        process_bif_table: &'a ProcessBifTable,
        atom_table: &'a AtomTable,
        handles: &'a TestBifServices,
        services: dreamvm_process::ProcessServices,
        term_context: Option<&'a dreamvm_process::ProcessTermContext<'heap>>,
    ) -> Self {
        ProcessBifCtx {
            resident_ops,
            term_context,
            lexical_semantics: None,
            services: ProcessServicesCtx::Owned(services),
            vm_registries: None,
            current_process: None,
            running_slot: None,
            process_bif_table,
            native_entry_lookup: None,
            atom_table,
            prepared_code: &handles.prepared_code,
            native_local_entry_probe: None,
            code_load_epoch: &handles.code_load_epoch,
            resident_ets_registry: None,
            port_table: None,
            module_table: None,
            code_server: None,
            code_path: None,
            code_service: None,
            init_args: None,
            init_started_gate: &handles.init_started_gate,
            halt_request: None,
            halt_caller: false,
            persistent_term_table: None,
            scheduler_info: None,
        }
    }
}

// InterpError transports completed, move-only scheduler handoffs inline.
// Boxing its Err path would allocate after effects or during storage refusal.
#[allow(clippy::result_large_err)]
impl ProcessImpl {
    fn reserve_fresh_resident_lexical_pair_roots(
        &mut self,
        required: usize,
    ) -> Result<(), PreparedLexicalSemanticWorkspaceRejection> {
        if !self.resident_lexical_semantic.is_clear() {
            self.resident_lexical_semantic.clear();
            return Err(PreparedLexicalSemanticWorkspaceRejection::PurposeMismatch);
        }
        let holder = self.resident_lexical_semantic.try_ensure_mut()?;
        holder
            .roots
            .try_reserve_exact(required)
            .map_err(|_| PreparedLexicalSemanticWorkspaceRejection::Allocation)?;
        holder.semantics.ensure_allocated()?;
        Ok(())
    }

    fn promote_fresh_resident_lexical_pair(
        &mut self,
        resume_ip: usize,
        purpose: PreparedLexicalSemanticPurpose,
        left: Option<ProcessWord>,
        right: Option<ProcessWord>,
    ) -> Result<(), PreparedLexicalSemanticWorkspaceRejection> {
        let required = usize::from(left.is_some()) + usize::from(right.is_some());
        let Some(holder) = self.resident_lexical_semantic.as_mut_opt() else {
            return Err(PreparedLexicalSemanticWorkspaceRejection::PurposeMismatch);
        };
        if holder.identity.is_some()
            || !holder.roots.is_empty()
            || holder.semantic_root_admission.is_some()
            || holder.roots.capacity() < required
        {
            holder.clear();
            return Err(PreparedLexicalSemanticWorkspaceRejection::PurposeMismatch);
        }
        let left_role = left.map(|word| {
            let role = holder.roots.len();
            holder.roots.push(word);
            role
        });
        let right_role = right.map(|word| {
            let role = holder.roots.len();
            holder.roots.push(word);
            role
        });
        holder.identity = Some(ResidentLexicalSemanticIdentity::Pair {
            resume_ip,
            purpose,
            left_role,
            right_role,
        });
        Ok(())
    }

    pub(crate) fn prepare_resident_lexical_pair(
        &mut self,
        resume_ip: usize,
        purpose: PreparedLexicalSemanticPurpose,
        left: Option<ProcessWord>,
        right: Option<ProcessWord>,
    ) -> Result<(Option<usize>, Option<usize>), PreparedLexicalSemanticWorkspaceRejection> {
        let required = usize::from(left.is_some()) + usize::from(right.is_some());
        if self.resident_lexical_semantic.identity().is_none() {
            if !self.resident_lexical_semantic.is_clear() {
                self.resident_lexical_semantic.clear();
                return Err(PreparedLexicalSemanticWorkspaceRejection::PurposeMismatch);
            }
            let holder = self.resident_lexical_semantic.try_ensure_mut()?;
            holder
                .roots
                .try_reserve_exact(required)
                .map_err(|_| PreparedLexicalSemanticWorkspaceRejection::Allocation)?;
            holder.semantics.ensure_allocated()?;
            let left_role = left.map(|word| {
                let role = holder.roots.len();
                holder.roots.push(word);
                role
            });
            let right_role = right.map(|word| {
                let role = holder.roots.len();
                holder.roots.push(word);
                role
            });
            holder.identity = Some(ResidentLexicalSemanticIdentity::Pair {
                resume_ip,
                purpose,
                left_role,
                right_role,
            });
            return Ok((left_role, right_role));
        }
        let holder = self.resident_lexical_semantic.allocated_mut();
        let Some(ResidentLexicalSemanticIdentity::Pair {
            resume_ip: retained_ip,
            purpose: retained_purpose,
            left_role,
            right_role,
        }) = holder.identity
        else {
            return Err(PreparedLexicalSemanticWorkspaceRejection::PurposeMismatch);
        };
        if retained_ip != resume_ip
            || retained_purpose != purpose
            || left_role.and_then(|role| holder.roots.get(role).copied()) != left
            || right_role.and_then(|role| holder.roots.get(role).copied()) != right
        {
            holder.clear();
            return Err(PreparedLexicalSemanticWorkspaceRejection::PublicationChanged);
        }
        Ok((left_role, right_role))
    }

    fn prepare_resident_lexical_hash(
        &mut self,
        resume_ip: usize,
        root: ProcessWord,
    ) -> Result<usize, PreparedLexicalSemanticWorkspaceRejection> {
        if self.resident_lexical_semantic.identity().is_none() {
            if !self.resident_lexical_semantic.is_clear() {
                self.resident_lexical_semantic.clear();
                return Err(PreparedLexicalSemanticWorkspaceRejection::PurposeMismatch);
            }
            let holder = self.resident_lexical_semantic.try_ensure_mut()?;
            holder
                .roots
                .try_reserve_exact(1)
                .map_err(|_| PreparedLexicalSemanticWorkspaceRejection::Allocation)?;
            holder.semantics.ensure_allocated()?;
            holder.roots.push(root);
            holder.identity = Some(ResidentLexicalSemanticIdentity::Hash {
                resume_ip,
                root_role: 0,
            });
            return Ok(0);
        }
        let holder = self.resident_lexical_semantic.allocated_mut();
        let Some(ResidentLexicalSemanticIdentity::Hash {
            resume_ip: retained_ip,
            root_role,
        }) = holder.identity
        else {
            return Err(PreparedLexicalSemanticWorkspaceRejection::PurposeMismatch);
        };
        if retained_ip != resume_ip || holder.roots.get(root_role).copied() != Some(root) {
            holder.clear();
            return Err(PreparedLexicalSemanticWorkspaceRejection::PublicationChanged);
        }
        Ok(root_role)
    }

    fn prepare_resident_lexical_semantic_root(
        &mut self,
        resume_ip: usize,
        need: PreparedMapUpdateResidentSemanticRootNeed,
    ) -> Result<LexicalSemanticRootAdmission, PreparedLexicalSemanticWorkspaceRejection> {
        let Some(holder) = self.resident_lexical_semantic.as_mut_opt() else {
            return Err(PreparedLexicalSemanticWorkspaceRejection::PurposeMismatch);
        };
        let retained_ip = match holder.identity {
            Some(ResidentLexicalSemanticIdentity::Pair { resume_ip, .. })
            | Some(ResidentLexicalSemanticIdentity::Hash { resume_ip, .. }) => resume_ip,
            None => return Err(PreparedLexicalSemanticWorkspaceRejection::PurposeMismatch),
        };
        if retained_ip != resume_ip
            || holder.semantic_root_admission.is_some()
            || !holder.semantics.expects_resident_semantic_root(&need)
        {
            return Err(PreparedLexicalSemanticWorkspaceRejection::PurposeMismatch);
        }
        holder
            .roots
            .try_reserve(1)
            .map_err(|_| PreparedLexicalSemanticWorkspaceRejection::Allocation)?;
        let target_role = holder.roots.len();
        holder.roots.push(self.nil_word);
        holder.semantic_root_admission = Some(target_role);
        Ok(LexicalSemanticRootAdmission {
            resume_ip,
            source_role: need.source_role(),
            target_role,
            need,
            fulfillment: MapUpdateSemanticRootFulfillmentState::Pending,
        })
    }

    /// Lend the exact logical lexical source and pending tail slot for a
    /// synchronous semantic projection that does not move resident storage.
    ///
    /// # Errors
    /// Invalid purpose, instruction, role or placeholder refuses before projection.
    #[doc(hidden)]
    pub fn with_resident_lexical_semantic_root_slots<Error>(
        &mut self,
        admission: &mut LexicalSemanticRootAdmission,
        project: impl FnOnce(
            u64,
            usize,
            &PreparedMapUpdateResidentSemanticRootNeed,
            ProcessWord,
            &mut ProcessWord,
        ) -> Result<(), Error>,
    ) -> Result<Result<(), Error>, PreparedLexicalSemanticWorkspaceRejection> {
        let Some(holder) = self.resident_lexical_semantic.as_mut_opt() else {
            return Err(PreparedLexicalSemanticWorkspaceRejection::PurposeMismatch);
        };
        let resume_ip = match holder.identity {
            Some(ResidentLexicalSemanticIdentity::Pair { resume_ip, .. })
            | Some(ResidentLexicalSemanticIdentity::Hash { resume_ip, .. }) => resume_ip,
            None => return Err(PreparedLexicalSemanticWorkspaceRejection::PurposeMismatch),
        };
        if resume_ip != admission.resume_ip
            || holder.semantic_root_admission != Some(admission.target_role)
            || holder.roots.len() != admission.target_role.saturating_add(1)
            || admission.source_role >= admission.target_role
            || !holder
                .semantics
                .expects_resident_semantic_root(&admission.need)
            || holder.roots.get(admission.target_role).copied() != Some(self.nil_word)
        {
            return Err(PreparedLexicalSemanticWorkspaceRejection::PurposeMismatch);
        }
        let generation = u64::try_from(resume_ip)
            .ok()
            .and_then(|ip| ip.checked_add(1))
            .ok_or(PreparedLexicalSemanticWorkspaceRejection::PurposeMismatch)?;
        let source = *holder
            .roots
            .get(admission.source_role)
            .ok_or(PreparedLexicalSemanticWorkspaceRejection::PurposeMismatch)?;
        if !admission.begin_fulfillment() {
            return Err(PreparedLexicalSemanticWorkspaceRejection::PurposeMismatch);
        }
        let outcome = project(
            generation,
            admission.source_role,
            &admission.need,
            source,
            &mut holder.roots[admission.target_role],
        );
        match &outcome {
            Ok(()) => admission.mark_fulfilled(),
            Err(_) => admission.restore_unfulfilled(),
        }
        Ok(outcome)
    }

    /// Bind one root filled by the selected nonmoving projection.
    #[doc(hidden)]
    pub fn finish_resident_lexical_semantic_root(
        &mut self,
        admission: LexicalSemanticRootAdmission,
    ) -> Result<(), PreparedLexicalSemanticWorkspaceRejection> {
        let Some(holder) = self.resident_lexical_semantic.as_mut_opt() else {
            return Err(PreparedLexicalSemanticWorkspaceRejection::PurposeMismatch);
        };
        if admission.fulfillment != MapUpdateSemanticRootFulfillmentState::Fulfilled
            || holder.semantic_root_admission != Some(admission.target_role)
            || holder.roots.len() != admission.target_role.saturating_add(1)
            || !holder
                .semantics
                .expects_resident_semantic_root(&admission.need)
        {
            return Err(PreparedLexicalSemanticWorkspaceRejection::PurposeMismatch);
        }
        holder
            .semantics
            .allocated_mut()
            .bind_resident_semantic_root(&admission.need, admission.target_role)
            .map_err(map_map_update_semantic_plan_rejection_to_lexical)?;
        holder.semantic_root_admission = None;
        Ok(())
    }

    /// Retire one unfilled tail placeholder.
    #[doc(hidden)]
    pub fn cancel_resident_lexical_semantic_root(
        &mut self,
        admission: LexicalSemanticRootAdmission,
    ) -> Result<(), PreparedLexicalSemanticWorkspaceRejection> {
        let Some(holder) = self.resident_lexical_semantic.as_mut_opt() else {
            return Err(PreparedLexicalSemanticWorkspaceRejection::PurposeMismatch);
        };
        if admission.fulfillment == MapUpdateSemanticRootFulfillmentState::Fulfilled
            || holder.semantic_root_admission != Some(admission.target_role)
            || holder.roots.len() != admission.target_role.saturating_add(1)
            || !holder
                .semantics
                .expects_resident_semantic_root(&admission.need)
        {
            return Err(PreparedLexicalSemanticWorkspaceRejection::PurposeMismatch);
        }
        holder.roots.pop();
        holder.semantic_root_admission = None;
        Ok(())
    }

    #[doc(hidden)]
    pub fn finish_resident_lexical_semantic(&mut self) {
        self.resident_lexical_semantic.clear();
    }
}

// Preserve inline scheduler handoffs without allocating on the Err path.
#[allow(clippy::result_large_err)]
impl ProcessImpl {
    /// Mint one move-only lexical authority for the current selected dispatch.
    ///
    /// The scheduler consumes this immediately around one stopped root
    /// transaction. The token is never installed in interpreter or scheduler
    /// continuation state.
    #[doc(hidden)]
    pub fn current_dispatch_literal_semantic_authority(
        &self,
    ) -> Option<CurrentDispatchLiteralSemanticAuthority> {
        let owner = if let Some(owner) = self.dispatch_module.as_ref() {
            crate::CurrentDispatchLiteralOwner::Dispatch(owner.dispatch_borrow())
        } else {
            crate::CurrentDispatchLiteralOwner::Module(Arc::clone(self.module.as_ref()?))
        };
        Some(CurrentDispatchLiteralSemanticAuthority {
            owner,
            _thread_bound: core::marker::PhantomData,
        })
    }
}

impl ProcessImpl {
    /// Settle one original map operation under its existing lexical term lender.
    ///
    /// The caller must enforce a clear lexical semantic workspace without an
    /// instruction barrier while retaining the original execution owner.
    /// This method cannot check that workspace. An escaped request retains its
    /// produced progress and pending custody for ordinary settlement.
    ///
    /// # Errors
    ///
    /// The outer error returns the original request for ordinary settlement.
    /// The inner error reports the original operation's terminal failure.
    ///
    /// # Panics
    ///
    /// Panics if a validated holder disappears during its exclusive lender or
    /// a prepared point loses its one-shot promotion custody.
    #[allow(
        clippy::result_large_err,
        reason = "escape preserves original move-only request custody"
    )]
    #[doc(hidden)]
    pub fn try_settle_lexical_map_update(
        &mut self,
        request: MapUpdateSettlementRequest,
        terms: &dreamvm_process::ProcessTermContext<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Result<(), MapUpdateSettlementFailure>, MapUpdateSettlementRequest> {
        use MapUpdateSettlementAction as Action;
        use MapUpdateSettlementFailure as Failure;
        use MapUpdateSettlementProgress as Progress;
        use dreamvm_gc::ProcessRegionMapUpdatePointFailure as PointFailure;
        use dreamvm_term::RegionSetMapUpdatePointRejection as PointRejection;

        // BIF calls share Opcode completion but can owe a tail return on the
        // next dispatcher entry. Only the actual update opcodes continue here.
        if !matches!(
            request.owner.module().instructions.get(request.resume_ip),
            Some(Instruction::PutMapAssoc { .. } | Instruction::PutMapExact { .. })
        ) {
            return Err(request);
        }
        if !self.resident_map_update.as_deref().is_some_and(|holder| {
            holder.completion == ResidentMapUpdateCompletion::Opcode
                && matches!(
                    holder.operation,
                    ResidentMapUpdateOperation::Assoc | ResidentMapUpdateOperation::Exact
                )
                && holder.prepared_action.is_none()
                && holder.pending_point.is_none()
        }) {
            return Err(request);
        }
        let result = (|| {
            for _ in 0..64 {
                let progress = match self.drive_map_update_settlement(&request, terms, lease) {
                    Ok(progress) => progress,
                    Err(failure) => return Err(Err(failure)),
                };
                match progress {
                    Progress::Action(Action::NeedActivatedOperand {
                        mut admission,
                        literals,
                    }) => {
                        let nonmoving = terms
                            .try_install_inline_module_literal_batch(lease, literals)
                            .and_then(|attempt| match attempt {
                                Ok(built) => Ok(Ok(built)),
                                Err(literals) => terms.try_install_direct_module_literal_batch(
                                    lease,
                                    literals,
                                    |work| {
                                        self.charge_resident_yielding_reductions(
                                            u32::try_from(work.div_ceil(32)).unwrap_or(u32::MAX),
                                        );
                                    },
                                ),
                            });
                        match nonmoving {
                            Ok(Ok(built)) => {
                                let mut values = built.into_values();
                                let Some(sole) = values.next().filter(|_| values.next().is_none())
                                else {
                                    let _ = self
                                        .cancel_map_update_activated_operand_admission(admission);
                                    return Err(Err(Failure::InvalidInstruction));
                                };
                                if !admission.begin_fulfillment() {
                                    return Err(Err(Failure::StaleRequest));
                                }
                                if let Err(failure) = self
                                    .finish_map_update_activated_operand_admission(admission, sole)
                                {
                                    return Err(Err(failure));
                                }
                                continue;
                            }
                            Ok(Err(literals)) => {
                                return Err(Ok(Progress::Action(Action::NeedActivatedOperand {
                                    admission,
                                    literals,
                                })));
                            }
                            Err((literals, failure)) => {
                                let retirement_incident = literals.retire_contained();
                                if let Err(cancel) =
                                    self.cancel_map_update_activated_operand_admission(admission)
                                {
                                    return Err(Err(cancel));
                                }
                                if !failure.retirement_incident
                                    && !retirement_incident
                                    && matches!(
                                        failure.rejection,
                                        dreamvm_term::RegionSetFragmentInstallRejection::AllocationFailure
                                    )
                                {
                                    return Err(Ok(Progress::Action(Action::Service {
                                        allocation_retry: true,
                                    })));
                                }
                                return Err(Err(Failure::InvalidInstruction));
                            }
                        }
                    }
                    Progress::Action(Action::NeedResidentSemanticRoot { mut admission }) => {
                        let fulfilled = self.with_resident_map_update_semantic_root_slots(
                            &request,
                            &mut admission,
                            |generation, source_role, need, source, target| {
                                terms.fulfill_nonmoving_map_update_resident_semantic_root(
                                    lease,
                                    source,
                                    generation,
                                    source_role,
                                    need,
                                    target,
                                )
                            },
                        );
                        match fulfilled {
                            Ok(Ok(())) => {
                                if let Err(failure) =
                                    self.finish_map_update_semantic_root_admission(admission)
                                {
                                    return Err(Err(failure));
                                }
                                continue;
                            }
                            Ok(Err(
                                dreamvm_gc::ProcessRegionMapUpdateSemanticRootFailure::Resolve(
                                    dreamvm_term::PreparedMapUpdateSemanticPlanRejection::Allocation,
                                ),
                            )) => {
                                if let Err(failure) =
                                    self.cancel_map_update_semantic_root_admission(admission)
                                {
                                    return Err(Err(failure));
                                }
                                return Err(Ok(Progress::Action(Action::Service {
                                    allocation_retry: true,
                                })));
                            }
                            Ok(Err(fused_failure)) => {
                                let failure = match fused_failure {
                                    dreamvm_gc::ProcessRegionMapUpdateSemanticRootFailure::TermDomain(_)
                                    | dreamvm_gc::ProcessRegionMapUpdateSemanticRootFailure::Resolve(
                                        dreamvm_term::PreparedMapUpdateSemanticPlanRejection::TermDomain(_)
                                        | dreamvm_term::PreparedMapUpdateSemanticPlanRejection::MapRoot
                                        | dreamvm_term::PreparedMapUpdateSemanticPlanRejection::Candidate,
                                    ) => Failure::InvalidInstruction,
                                    dreamvm_gc::ProcessRegionMapUpdateSemanticRootFailure::Inventory(_)
                                    | dreamvm_gc::ProcessRegionMapUpdateSemanticRootFailure::RootOrdinal => {
                                        Failure::RootInventory
                                    }
                                    dreamvm_gc::ProcessRegionMapUpdateSemanticRootFailure::Resolve(
                                        dreamvm_term::PreparedMapUpdateSemanticPlanRejection::SourceChanged
                                        | dreamvm_term::PreparedMapUpdateSemanticPlanRejection::RoleMismatch
                                        | dreamvm_term::PreparedMapUpdateSemanticPlanRejection::PlanIdentityMismatch
                                        | dreamvm_term::PreparedMapUpdateSemanticPlanRejection::BindingExpired,
                                    ) => Failure::StaleRequest,
                                    dreamvm_gc::ProcessRegionMapUpdateSemanticRootFailure::Resolve(
                                        dreamvm_term::PreparedMapUpdateSemanticPlanRejection::Allocation,
                                    ) => unreachable!(),
                                };
                                return Err(Err(failure));
                            }
                            Err(_) => return Err(Err(Failure::InvalidInstruction)),
                        }
                    }
                    Progress::Action(Action::NeedPointInstall {
                        selection,
                        current_map_role,
                        key_role,
                        value_role,
                        hash,
                        route,
                        promotion,
                    }) => {
                        let mut promotion_slot = Some(promotion);
                        let local = self.with_map_update_point_install_slots(
                            &request,
                            selection,
                            current_map_role,
                            key_role,
                            value_role,
                            hash,
                            route,
                            |current_map, key, value| {
                                terms.try_install_nonmoving_map_update_point(
                                    lease,
                                    request.update_generation(),
                                    current_map,
                                    key,
                                    value,
                                    hash,
                                    route,
                                    promotion_slot
                                        .take()
                                        .expect("one lexical point consumes its promotion once"),
                                )
                            },
                        );
                        let (failure, promotion) = match local {
                            Ok(Ok(dreamvm_gc::ProcessRegionMapUpdatePointAttempt::Committed(
                                commit,
                            ))) => {
                                if commit.retirement_incident {
                                    return Err(Err(Failure::InvalidInstruction));
                                }
                                match self.finish_map_update_point_install(&request, selection) {
                                    Ok(true) => return Ok(Ok(true)),
                                    Ok(false) => continue,
                                    Err(failure) => return Ok(Err(failure)),
                                }
                            }
                            Ok(Ok(
                                dreamvm_gc::ProcessRegionMapUpdatePointAttempt::NeedsInventory(
                                    pending,
                                ),
                            )) => {
                                self.resident_map_update
                                    .as_deref_mut()
                                    .expect("validated original map holder")
                                    .pending_point = Some(pending);
                                return Err(Ok(Progress::Action(Action::NeedPointInstall {
                                    selection,
                                    current_map_role,
                                    key_role,
                                    value_role,
                                    hash,
                                    route,
                                    promotion: None,
                                })));
                            }
                            Err(failure) => (
                                failure,
                                promotion_slot
                                    .take()
                                    .expect("refused point lender retains promotion"),
                            ),
                            Ok(Err(PointFailure::RootScratchAllocationFailure { promotion }))
                            | Ok(Err(PointFailure::Prepare {
                                rejection: PointRejection::Allocation,
                                promotion,
                            })) => (Failure::Allocation, promotion),
                            Ok(Err(PointFailure::Install(mut failure)))
                                if failure.rejection == PointRejection::Allocation =>
                            {
                                (Failure::Allocation, failure.receipt.take_flat_promotion())
                            }
                            Ok(Err(PointFailure::Prepare { promotion, .. }))
                            | Ok(Err(PointFailure::TermDomain { promotion, .. })) => {
                                (Failure::StaleRequest, promotion)
                            }
                            Ok(Err(PointFailure::Install(mut failure))) => {
                                (Failure::StaleRequest, failure.receipt.take_flat_promotion())
                            }
                            Ok(Err(PointFailure::Inventory { promotion, .. }))
                            | Ok(Err(PointFailure::CommitInvariant { promotion })) => {
                                (Failure::RootInventory, promotion)
                            }
                        };
                        if let Some(promotion) = promotion
                            && let Err(failure) = self
                                .restore_map_update_flat_promotion(&request, selection, promotion)
                        {
                            return Err(Err(failure));
                        }
                        return Err(Err(failure));
                    }
                    other => return Err(Ok(other)),
                }
            }
            Err(Ok(Progress::BoundReached))
        })();
        match result {
            Ok(Ok(false)) => Ok(Ok(())),
            Ok(Ok(true)) => match self.finish_map_update_settlement(&request) {
                Ok(()) => Ok(Ok(())),
                Err(failure) => {
                    let failure = self
                        .abort_map_update_settlement(request)
                        .err()
                        .unwrap_or(failure);
                    Ok(Err(failure))
                }
            },
            Ok(Err(failure)) => {
                let failure = self
                    .abort_map_update_settlement(request)
                    .err()
                    .unwrap_or(failure);
                Ok(Err(failure))
            }
            Err(action) => {
                self.resident_map_update
                    .as_deref_mut()
                    .expect("original map holder survives its action")
                    .prepared_action = Some(action);
                Err(request)
            }
        }
    }

    /// Settle one original map operation under its existing lexical term lender.
    ///
    /// The caller must enforce a clear lexical semantic workspace without an
    /// instruction barrier while retaining the original execution owner.
    /// This method cannot check that workspace. An escaped request retains its
    /// produced progress and pending custody for ordinary settlement.
    ///
    /// # Errors
    ///
    /// The outer error returns the original request for ordinary settlement.
    /// The inner error reports the original operation's terminal failure.
    ///
    /// # Panics
    ///
    /// Panics if a validated holder disappears during its exclusive lender or
    /// a prepared point loses its one-shot promotion custody.
    #[allow(
        clippy::result_large_err,
        reason = "escape preserves original move-only request custody"
    )]
    #[doc(hidden)]
    pub fn try_settle_lexical_get_map_elements(
        &mut self,
        mut request: GetMapElementsSettlementRequest,
        terms: &dreamvm_process::ProcessTermContext<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Result<(), GetMapElementsSettlementFailure>, GetMapElementsSettlementRequest> {
        if !self
            .resident_get_map_elements
            .as_deref()
            .is_some_and(|holder| holder.kind == ResidentMapQueryKind::GetMapElements)
        {
            return Err(request);
        }
        let progress = (|| {
            let action =
                self.start_or_resume_get_map_elements_settlement(&request, terms, lease)?;
            match action {
                GetMapElementsSettlementAction::Ready => {
                    let selection = self.take_get_map_elements_selection(&request)?;
                    let capability = request.lexical_semantic_capability();
                    match terms.try_install_resident_get_map_elements_selection(
                        lease,
                        selection,
                        &capability,
                    ) {
                        Ok(Ok(results)) => {
                            // The original request is move-only. Complete using its
                            // same identity, leaving this caller no escape obligation.
                            Ok(Err(results))
                        }
                        Ok(Err(selection)) => {
                            self.resident_get_map_elements
                                .as_deref_mut()
                                .expect("validated original map holder")
                                .selection = Some(selection);
                            Ok(Ok(GetMapElementsOpcodeProgress::Ready))
                        }
                        Err((selection, failure)) => {
                            if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                drop(selection)
                            }))
                            .is_err()
                            {
                                return Err(GetMapElementsSettlementFailure::HeapInstall);
                            }
                            Err(match failure.rejection {
                                dreamvm_term::RegionSetPersistentMapPairRejection::Allocation => {
                                    GetMapElementsSettlementFailure::Allocation
                                }
                                _ => GetMapElementsSettlementFailure::HeapInstall,
                            })
                        }
                    }
                }
                GetMapElementsSettlementAction::Service { allocation_retry } => {
                    Ok(Ok(GetMapElementsOpcodeProgress::Service {
                        allocation_retry,
                    }))
                }
                GetMapElementsSettlementAction::NeedResidentSemanticRoot { admission } => {
                    Ok(Ok(GetMapElementsOpcodeProgress::NeedResidentSemanticRoot {
                        admission,
                    }))
                }
                GetMapElementsSettlementAction::Missing => {
                    Ok(Ok(GetMapElementsOpcodeProgress::Missing))
                }
                _ => unreachable!("the original GetMapElements opcode cannot produce a BIF action"),
            }
        })();
        match progress {
            Ok(Err(results)) => Ok(self.finish_get_map_elements_settlement(request, results)),
            Ok(Ok(progress)) => {
                request.prepared_progress = Some(Ok(progress));
                Err(request)
            }
            Err(failure) => {
                request.prepared_progress = Some(Err(failure));
                Err(request)
            }
        }
    }
}

// Dispatch returns move-only scheduler handoffs through InterpError; preserve
// those inline after effects and when allocation admission is refused.
#[allow(clippy::result_large_err)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn shared_selected_semantic_pair(
    process: &mut ProcessImpl,
    module: &ActivatedExecutionModule,
    terms: &dreamvm_process::ProcessTermContext<'_>,
    context: &mut ProcessBifLexicalSemantics<'_>,
    lease: &SchedulerTermLease,
    left_coordinate: &Operand,
    resident_left: Option<ProcessWord>,
    right_coordinate: &Operand,
    resident_right: Option<ProcessWord>,
    ip: usize,
    fcalls: &mut i32,
    purpose: PreparedLexicalSemanticPurpose,
) -> Result<PreparedLexicalSemanticResult, InterpError> {
    const SEMANTIC_SLICE_WORK: usize = 64;
    context
        .workspace
        .begin_instruction_barrier(ip, purpose)
        .map_err(InterpError::LexicalSemanticFailure)?;

    match context.workspace.try_reserve_pair_capacity(1, 0) {
        Ok(()) => {}
        Err(PreparedLexicalSemanticWorkspaceRejection::Allocation) => {
            return Err(InterpError::LexicalSemanticService {
                resume_ip: ip,
                allocation_retry: true,
            });
        }
        Err(rejection) => {
            context.workspace.finish_instruction_barrier();
            return Err(InterpError::LexicalSemanticFailure(rejection));
        }
    }

    if context.workspace.pending_pair_capacity().is_some() {
        match context.workspace.try_reserve_pending_pair_capacity() {
            Ok(()) => {}
            Err(PreparedLexicalSemanticWorkspaceRejection::Allocation) => {
                return Err(InterpError::LexicalSemanticService {
                    resume_ip: ip,
                    allocation_retry: true,
                });
            }
            Err(rejection) => {
                context.workspace.finish_instruction_barrier();
                return Err(InterpError::LexicalSemanticFailure(rejection));
            }
        }
    }

    if *context.read_used_this_lease {
        return Err(InterpError::LexicalSemanticService {
            resume_ip: ip,
            allocation_retry: false,
        });
    }

    let left = match resident_left {
        Some(left) => LexicalSemanticOperand::Resident(left),
        None => match resolve_lexical_semantic_operand(left_coordinate, process, module) {
            Ok(left) => left,
            Err(rejection) => {
                context.workspace.finish_instruction_barrier();
                return Err(rejection);
            }
        },
    };
    let right = match resident_right {
        Some(right) => LexicalSemanticOperand::Resident(right),
        None => match resolve_lexical_semantic_operand(right_coordinate, process, module) {
            Ok(right) => right,
            Err(rejection) => {
                context.workspace.finish_instruction_barrier();
                return Err(rejection);
            }
        },
    };
    let capability = module.lexical_semantic_capability();
    *context.read_used_this_lease = true;
    let resident_left = match left {
        LexicalSemanticOperand::Resident(word) => Some(word),
        LexicalSemanticOperand::Activated(_) => None,
    };
    let resident_right = match right {
        LexicalSemanticOperand::Resident(word) => Some(word),
        LexicalSemanticOperand::Activated(_) => None,
    };
    if resident_left.is_some() || resident_right.is_some() {
        let optimistic_pair = matches!(
            purpose,
            PreparedLexicalSemanticPurpose::ExactEquality
                | PreparedLexicalSemanticPurpose::EquivalentEquality
                | PreparedLexicalSemanticPurpose::ArithmeticOrder
                | PreparedLexicalSemanticPurpose::TotalOrder
        ) && process.resident_lexical_semantic.identity().is_none();
        let mut transient_roots = [process.nil_word; 2];
        let mut transient_root_count = 0;
        let (left_role, right_role) = if optimistic_pair {
            let required =
                usize::from(resident_left.is_some()) + usize::from(resident_right.is_some());
            match process.reserve_fresh_resident_lexical_pair_roots(required) {
                Ok(()) => {
                    let left_role = resident_left.map(|word| {
                        let role = transient_root_count;
                        transient_roots[role] = word;
                        transient_root_count += 1;
                        role
                    });
                    let right_role = resident_right.map(|word| {
                        let role = transient_root_count;
                        transient_roots[role] = word;
                        transient_root_count += 1;
                        role
                    });
                    (left_role, right_role)
                }
                Err(PreparedLexicalSemanticWorkspaceRejection::Allocation) => {
                    return Err(InterpError::LexicalSemanticService {
                        resume_ip: ip,
                        allocation_retry: true,
                    });
                }
                Err(rejection) => {
                    process.finish_resident_lexical_semantic();
                    context.workspace.finish_instruction_barrier();
                    return Err(InterpError::LexicalSemanticFailure(rejection));
                }
            }
        } else {
            match process.prepare_resident_lexical_pair(ip, purpose, resident_left, resident_right)
            {
                Ok(roles) => roles,
                Err(PreparedLexicalSemanticWorkspaceRejection::Allocation) => {
                    return Err(InterpError::LexicalSemanticService {
                        resume_ip: ip,
                        allocation_retry: true,
                    });
                }
                Err(rejection) => {
                    process.finish_resident_lexical_semantic();
                    context.workspace.finish_instruction_barrier();
                    return Err(InterpError::LexicalSemanticFailure(rejection));
                }
            }
        };
        #[allow(
            clippy::large_enum_variant,
            reason = "keep the move-only interpreter error inline without boxing"
        )]
        enum LoanOutcome {
            Progress(
                Result<
                    PreparedMapUpdateCandidateSemanticProgress,
                    dreamvm_term::PreparedMapUpdateCandidateSemanticFailure,
                >,
            ),
            Service {
                allocation_retry: bool,
            },
            PromotionFailure {
                work_charged: usize,
                rejection: PreparedLexicalSemanticWorkspaceRejection,
            },
            RootFailure(PreparedLexicalSemanticWorkspaceRejection),
            OperandFailure(InterpError),
        }

        let loan_outcome = terms.with_yielding_semantic_pair_loan(|loan| {
            let mut promoted = !optimistic_pair;
            loop {
                let progress = {
                    let holder = process.resident_lexical_semantic.allocated_mut();
                    let roots = if optimistic_pair && !promoted {
                        PreparedMapUpdateResidentRootSet::new(
                            &transient_roots[..transient_root_count],
                            &[],
                        )
                    } else {
                        let base_len =
                            usize::from(left_role.is_some()) + usize::from(right_role.is_some());
                        let (base_roots, semantic_roots) = holder.roots.split_at(base_len);
                        PreparedMapUpdateResidentRootSet::new(base_roots, semantic_roots)
                    };
                    advance_rooted_lexical_semantic_operands(
                        loan,
                        lease,
                        holder.semantics.allocated_mut(),
                        roots,
                        ip,
                        &capability,
                        purpose,
                        &left,
                        left_role,
                        &right,
                        right_role,
                        SEMANTIC_SLICE_WORK,
                    )
                };
                let progress = match progress {
                    Ok(progress) => progress,
                    Err(error) => return LoanOutcome::OperandFailure(error),
                };
                let retained_work = match &progress {
                    Ok(PreparedMapUpdateCandidateSemanticProgress::Pending { work_charged })
                    | Ok(PreparedMapUpdateCandidateSemanticProgress::NeedPairCapacity {
                        work_charged,
                        ..
                    })
                    | Ok(
                        PreparedMapUpdateCandidateSemanticProgress::NeedResidentIdentityCapacity {
                            work_charged,
                        },
                    )
                    | Ok(PreparedMapUpdateCandidateSemanticProgress::NeedMapScheduleCapacity {
                        work_charged,
                    })
                    | Ok(PreparedMapUpdateCandidateSemanticProgress::NeedResidentSemanticRoot {
                        work_charged,
                        ..
                    })
                    | Ok(
                        PreparedMapUpdateCandidateSemanticProgress::RetireDuplicateResidentRoot {
                            work_charged,
                            ..
                        },
                    ) => Some(*work_charged),
                    _ => None,
                };
                if optimistic_pair
                    && !promoted
                    && let Some(work_charged) = retained_work
                {
                    if let Err(rejection) = process.promote_fresh_resident_lexical_pair(
                        ip,
                        purpose,
                        resident_left,
                        resident_right,
                    ) {
                        return LoanOutcome::PromotionFailure {
                            work_charged,
                            rejection,
                        };
                    }
                    promoted = true;
                }

                let Ok(PreparedMapUpdateCandidateSemanticProgress::NeedResidentSemanticRoot {
                    work_charged,
                    need,
                }) = progress
                else {
                    return LoanOutcome::Progress(progress);
                };
                charge_lexical_semantic_work(
                    fcalls,
                    &mut process.virtual_reduction_adjustment,
                    work_charged,
                );
                let mut admission = match process.prepare_resident_lexical_semantic_root(ip, need) {
                    Ok(admission) => admission,
                    Err(PreparedLexicalSemanticWorkspaceRejection::Allocation) => {
                        return LoanOutcome::Service {
                            allocation_retry: true,
                        };
                    }
                    Err(rejection) => return LoanOutcome::RootFailure(rejection),
                };
                let fulfilled = process.with_resident_lexical_semantic_root_slots(
                    &mut admission,
                    |generation, source_role, need, source, target| {
                        loan.fulfill_lexical(
                            lease,
                            &capability,
                            source,
                            generation,
                            source_role,
                            need,
                            target,
                        )
                    },
                );
                match fulfilled {
                    Ok(Ok(())) => {}
                    Ok(Err(dreamvm_term::PreparedMapUpdateSemanticPlanRejection::Allocation)) => {
                        let _ = process.cancel_resident_lexical_semantic_root(admission);
                        return LoanOutcome::Service {
                            allocation_retry: true,
                        };
                    }
                    Ok(Err(rejection)) => {
                        let _ = process.cancel_resident_lexical_semantic_root(admission);
                        return LoanOutcome::RootFailure(
                            map_map_update_semantic_plan_rejection_to_lexical(rejection),
                        );
                    }
                    Err(rejection) => {
                        let _ = process.cancel_resident_lexical_semantic_root(admission);
                        return LoanOutcome::RootFailure(rejection);
                    }
                }
                if let Err(rejection) = process.finish_resident_lexical_semantic_root(admission) {
                    return LoanOutcome::RootFailure(rejection);
                }

                if *fcalls <= 0 {
                    return LoanOutcome::Service {
                        allocation_retry: false,
                    };
                }
                if work_charged == 0 {
                    if *context.zero_charge_lexical_root_admissions >= 128 {
                        return LoanOutcome::Service {
                            allocation_retry: false,
                        };
                    }
                    *context.zero_charge_lexical_root_admissions += 1;
                }
            }
        });
        let progress = match loan_outcome {
            LoanOutcome::Progress(progress) => progress,
            LoanOutcome::Service { allocation_retry } => {
                return Err(InterpError::LexicalSemanticService {
                    resume_ip: ip,
                    allocation_retry,
                });
            }
            LoanOutcome::PromotionFailure {
                work_charged,
                rejection,
            } => {
                charge_lexical_semantic_work(
                    fcalls,
                    &mut process.virtual_reduction_adjustment,
                    work_charged,
                );
                process.finish_resident_lexical_semantic();
                context.workspace.finish_instruction_barrier();
                return Err(InterpError::LexicalSemanticFailure(rejection));
            }
            LoanOutcome::RootFailure(rejection) => {
                process.finish_resident_lexical_semantic();
                context.workspace.finish_instruction_barrier();
                return Err(InterpError::LexicalSemanticFailure(rejection));
            }
            LoanOutcome::OperandFailure(error) => {
                process.finish_resident_lexical_semantic();
                return Err(error);
            }
        };
        return match progress {
            Ok(PreparedMapUpdateCandidateSemanticProgress::Pending { work_charged }) => {
                charge_lexical_semantic_work(
                    fcalls,
                    &mut process.virtual_reduction_adjustment,
                    work_charged,
                );
                Err(InterpError::LexicalSemanticService {
                    resume_ip: ip,
                    allocation_retry: false,
                })
            }
            Ok(PreparedMapUpdateCandidateSemanticProgress::NeedPairCapacity {
                work_charged,
                ..
            }) => {
                charge_lexical_semantic_work(
                    fcalls,
                    &mut process.virtual_reduction_adjustment,
                    work_charged,
                );
                let allocation_retry = match classify_resident_lexical_capacity_reservation(
                    process
                        .resident_lexical_semantic
                        .allocated_mut()
                        .semantics
                        .allocated_mut()
                        .try_reserve_pending_pair_capacity(),
                    ip,
                ) {
                    Ok(allocation_retry) => allocation_retry,
                    Err(error) => {
                        process.finish_resident_lexical_semantic();
                        if matches!(error, InterpError::LexicalSemanticFailure(_)) {
                            context.workspace.finish_instruction_barrier();
                        }
                        return Err(error);
                    }
                };
                Err(InterpError::LexicalSemanticService {
                    resume_ip: ip,
                    allocation_retry,
                })
            }
            Ok(PreparedMapUpdateCandidateSemanticProgress::NeedResidentIdentityCapacity {
                work_charged,
            }) => {
                charge_lexical_semantic_work(
                    fcalls,
                    &mut process.virtual_reduction_adjustment,
                    work_charged,
                );
                let allocation_retry = match classify_resident_lexical_capacity_reservation(
                    process
                        .resident_lexical_semantic
                        .allocated_mut()
                        .semantics
                        .allocated_mut()
                        .try_reserve_pending_resident_identity_capacity(),
                    ip,
                ) {
                    Ok(allocation_retry) => allocation_retry,
                    Err(error) => {
                        process.finish_resident_lexical_semantic();
                        if matches!(error, InterpError::LexicalSemanticFailure(_)) {
                            context.workspace.finish_instruction_barrier();
                        }
                        return Err(error);
                    }
                };
                Err(InterpError::LexicalSemanticService {
                    resume_ip: ip,
                    allocation_retry,
                })
            }
            Ok(PreparedMapUpdateCandidateSemanticProgress::NeedMapScheduleCapacity {
                work_charged,
            }) => {
                charge_lexical_semantic_work(
                    fcalls,
                    &mut process.virtual_reduction_adjustment,
                    work_charged,
                );
                let allocation_retry = match classify_resident_lexical_capacity_reservation(
                    process
                        .resident_lexical_semantic
                        .allocated_mut()
                        .semantics
                        .allocated_mut()
                        .try_reserve_pending_map_schedule_capacity(),
                    ip,
                ) {
                    Ok(allocation_retry) => allocation_retry,
                    Err(error) => {
                        process.finish_resident_lexical_semantic();
                        if matches!(error, InterpError::LexicalSemanticFailure(_)) {
                            context.workspace.finish_instruction_barrier();
                        }
                        return Err(error);
                    }
                };
                Err(InterpError::LexicalSemanticService {
                    resume_ip: ip,
                    allocation_retry,
                })
            }
            Ok(PreparedMapUpdateCandidateSemanticProgress::NeedResidentSemanticRootPair {
                ..
            }) => {
                process.finish_resident_lexical_semantic();
                Err(InterpError::LexicalSemanticFailure(
                    PreparedLexicalSemanticWorkspaceRejection::PurposeMismatch,
                ))
            }
            Ok(PreparedMapUpdateCandidateSemanticProgress::NeedResidentSemanticRoot {
                work_charged,
                need,
            }) => {
                charge_lexical_semantic_work(
                    fcalls,
                    &mut process.virtual_reduction_adjustment,
                    work_charged,
                );
                let admission = match process.prepare_resident_lexical_semantic_root(ip, need) {
                    Ok(admission) => admission,
                    Err(PreparedLexicalSemanticWorkspaceRejection::Allocation) => {
                        return Err(InterpError::LexicalSemanticService {
                            resume_ip: ip,
                            allocation_retry: true,
                        });
                    }
                    Err(rejection) => {
                        process.finish_resident_lexical_semantic();
                        context.workspace.finish_instruction_barrier();
                        return Err(InterpError::LexicalSemanticFailure(rejection));
                    }
                };
                Err(InterpError::LexicalSemanticRootRequested {
                    resume_ip: ip,
                    admission,
                })
            }
            Ok(PreparedMapUpdateCandidateSemanticProgress::RetireDuplicateResidentRoot {
                work_charged,
                duplicate_role,
                canonical_role,
            }) => {
                charge_lexical_semantic_work(
                    fcalls,
                    &mut process.virtual_reduction_adjustment,
                    work_charged,
                );
                let holder = process.resident_lexical_semantic.allocated_mut();
                if duplicate_role.checked_add(1) != Some(holder.roots.len())
                    || canonical_role >= duplicate_role
                    || holder.semantic_root_admission.is_some()
                {
                    holder.clear();
                    return Err(InterpError::LexicalSemanticFailure(
                        PreparedLexicalSemanticWorkspaceRejection::PurposeMismatch,
                    ));
                }
                holder.roots.pop();
                Err(InterpError::LexicalSemanticService {
                    resume_ip: ip,
                    allocation_retry: false,
                })
            }
            Ok(PreparedMapUpdateCandidateSemanticProgress::Ready {
                work_charged,
                equal,
            }) => {
                charge_lexical_semantic_work(
                    fcalls,
                    &mut process.virtual_reduction_adjustment,
                    work_charged,
                );
                process.finish_resident_lexical_semantic();
                context.workspace.finish_instruction_barrier();
                release_completed_lexical_semantic_read(
                    &process.resident_lexical_semantic,
                    context,
                    *fcalls,
                );
                Ok(PreparedLexicalSemanticResult::Equality(equal))
            }
            Ok(PreparedMapUpdateCandidateSemanticProgress::ReadyOrder {
                work_charged,
                order,
            }) => {
                charge_lexical_semantic_work(
                    fcalls,
                    &mut process.virtual_reduction_adjustment,
                    work_charged,
                );
                process.finish_resident_lexical_semantic();
                context.workspace.finish_instruction_barrier();
                release_completed_lexical_semantic_read(
                    &process.resident_lexical_semantic,
                    context,
                    *fcalls,
                );
                Ok(PreparedLexicalSemanticResult::Ordering(order))
            }
            Ok(PreparedMapUpdateCandidateSemanticProgress::ReadyMembership {
                work_charged,
                selected,
            }) => {
                charge_lexical_semantic_work(
                    fcalls,
                    &mut process.virtual_reduction_adjustment,
                    work_charged,
                );
                process.finish_resident_lexical_semantic();
                Ok(PreparedLexicalSemanticResult::Membership(selected))
            }
            Ok(
                PreparedMapUpdateCandidateSemanticProgress::NeedHashCapacity { .. }
                | PreparedMapUpdateCandidateSemanticProgress::ReadyRoutedMembership { .. }
                | PreparedMapUpdateCandidateSemanticProgress::ReadyHash { .. },
            ) => {
                process.finish_resident_lexical_semantic();
                Err(InterpError::LexicalSemanticFailure(
                    PreparedLexicalSemanticWorkspaceRejection::PurposeMismatch,
                ))
            }
            Err(failure) => {
                charge_lexical_semantic_work(
                    fcalls,
                    &mut process.virtual_reduction_adjustment,
                    failure.work_charged,
                );
                let rejection = match failure.rejection {
                    dreamvm_term::PreparedMapUpdateCandidateSemanticRejection::Plan(rejection) => {
                        map_map_update_semantic_plan_rejection_to_lexical(rejection)
                    }
                    dreamvm_term::PreparedMapUpdateCandidateSemanticRejection::Semantic(
                        rejection,
                    ) => rejection,
                };
                process.finish_resident_lexical_semantic();
                match rejection {
                    PreparedLexicalSemanticWorkspaceRejection::PublicationChanged
                    | PreparedLexicalSemanticWorkspaceRejection::ActivatedOwnerChanged => {
                        Err(InterpError::LexicalSemanticService {
                            resume_ip: ip,
                            allocation_retry: false,
                        })
                    }
                    rejection => {
                        context.workspace.finish_instruction_barrier();
                        Err(InterpError::LexicalSemanticFailure(rejection))
                    }
                }
            }
        };
    }
    let attempt = match start_or_resume_lexical_semantic_operands(
        terms,
        context.workspace,
        &capability,
        purpose,
        &left,
        &right,
        SEMANTIC_SLICE_WORK,
    ) {
        Ok(attempt) => attempt,
        Err(rejection) => {
            context.workspace.finish_instruction_barrier();
            return Err(rejection);
        }
    };
    match attempt {
        Ok(PreparedLexicalSemanticWorkspaceProgress::Pending { work_charged }) => {
            charge_lexical_semantic_work(
                fcalls,
                &mut process.virtual_reduction_adjustment,
                work_charged,
            );
            Err(InterpError::LexicalSemanticService {
                resume_ip: ip,
                allocation_retry: false,
            })
        }
        Ok(PreparedLexicalSemanticWorkspaceProgress::NeedCapacity {
            work_charged,
            required_tasks: _,
            required_seen: _,
        }) => {
            charge_lexical_semantic_work(
                fcalls,
                &mut process.virtual_reduction_adjustment,
                work_charged,
            );
            let allocation_retry = match context.workspace.try_reserve_pending_pair_capacity() {
                Ok(()) => false,
                Err(PreparedLexicalSemanticWorkspaceRejection::Allocation) => true,
                Err(rejection) => {
                    context.workspace.finish_instruction_barrier();
                    return Err(InterpError::LexicalSemanticFailure(rejection));
                }
            };
            Err(InterpError::LexicalSemanticService {
                resume_ip: ip,
                allocation_retry,
            })
        }
        Ok(PreparedLexicalSemanticWorkspaceProgress::Ready {
            work_charged,
            result,
        }) => {
            charge_lexical_semantic_work(
                fcalls,
                &mut process.virtual_reduction_adjustment,
                work_charged,
            );
            if !matches!(
                purpose,
                PreparedLexicalSemanticPurpose::MapMembership
                    | PreparedLexicalSemanticPurpose::GetMapElements
            ) {
                context.workspace.finish_instruction_barrier();
            }
            release_completed_lexical_semantic_read(
                &process.resident_lexical_semantic,
                context,
                *fcalls,
            );
            Ok(result)
        }
        Err(failure) => {
            charge_lexical_semantic_work(
                fcalls,
                &mut process.virtual_reduction_adjustment,
                failure.work_charged,
            );
            match failure.rejection {
                PreparedLexicalSemanticWorkspaceRejection::PublicationChanged
                | PreparedLexicalSemanticWorkspaceRejection::ActivatedOwnerChanged => {
                    Err(InterpError::LexicalSemanticService {
                        resume_ip: ip,
                        allocation_retry: false,
                    })
                }
                rejection => {
                    context.workspace.finish_instruction_barrier();
                    Err(InterpError::LexicalSemanticFailure(rejection))
                }
            }
        }
    }
}

/// Decide either equality relation before acquiring a semantic workspace.
#[allow(clippy::result_large_err)]
pub(crate) fn shared_selected_equality(
    process: &ProcessImpl,
    module: &ActivatedExecutionModule,
    terms: &dreamvm_process::ProcessTermContext<'_>,
    identity_domain: &dreamvm_term::VmIdentityDomain,
    left: &Operand,
    right: &Operand,
    purpose: PreparedLexicalSemanticPurpose,
) -> Result<bool, InterpError> {
    let equivalent = match purpose {
        PreparedLexicalSemanticPurpose::ExactEquality => false,
        PreparedLexicalSemanticPurpose::EquivalentEquality => true,
        _ => {
            return Err(InterpError::LexicalSemanticFailure(
                PreparedLexicalSemanticWorkspaceRejection::PurposeMismatch,
            ));
        }
    };
    if !module.belongs_to_vm(identity_domain) {
        return Err(InterpError::ForeignActivatedOperand);
    }
    let left_probe = selected_exact_probe(left, process, module, terms)?;
    let right_probe = selected_exact_probe(right, process, module, terms)?;
    match (&left_probe, &right_probe) {
        (LexicalExactProbe::Immediate(left), LexicalExactProbe::Immediate(right)) => {
            return Ok(left == right);
        }
        (
            LexicalExactProbe::Immediate(LexicalExactImmediate::Atom(_)),
            LexicalExactProbe::OtherClass(class),
        )
        | (
            LexicalExactProbe::OtherClass(class),
            LexicalExactProbe::Immediate(LexicalExactImmediate::Atom(_)),
        ) if *class != LexicalTermClass::Atom => return Ok(false),
        (
            LexicalExactProbe::Immediate(LexicalExactImmediate::Nil),
            LexicalExactProbe::OtherClass(class),
        )
        | (
            LexicalExactProbe::OtherClass(class),
            LexicalExactProbe::Immediate(LexicalExactImmediate::Nil),
        ) if *class != LexicalTermClass::Nil => return Ok(false),
        _ => {}
    }
    let left = resolve_lexical_semantic_operand(left, process, module)?;
    let right = resolve_lexical_semantic_operand(right, process, module)?;
    let projection = |rejection| {
        InterpError::LexicalSemanticFailure(match rejection {
            RegionSetTermProjectionRejection::Allocation => {
                PreparedLexicalSemanticWorkspaceRejection::Allocation
            }
            _ => PreparedLexicalSemanticWorkspaceRejection::OwnerStorageMalformed,
        })
    };
    terms.with_term_read_loan(|loan| match (&left, &right) {
        (LexicalSemanticOperand::Resident(left), LexicalSemanticOperand::Resident(right)) => loan
            .with_term_ref_pair(*left, *right, |left, right| {
                if equivalent {
                    left.equivalent_equal(&right)
                } else {
                    left.exact_equal(&right)
                }
            })
            .map_err(|_| InterpError::MalformedLexicalOperand)?
            .map_err(projection),
        (LexicalSemanticOperand::Resident(word), LexicalSemanticOperand::Activated(literal))
        | (LexicalSemanticOperand::Activated(literal), LexicalSemanticOperand::Resident(word)) => {
            loan.with_term_ref(*word, |resident| {
                literal.with_term_ref(|literal| {
                    if equivalent {
                        resident.equivalent_equal_activated(&literal)
                    } else {
                        resident.exact_equal_activated(&literal)
                    }
                })
            })
            .map_err(|_| InterpError::MalformedLexicalOperand)?
            .map_err(|_| InterpError::MalformedLexicalOperand)?
            .map_err(projection)
        }
        (LexicalSemanticOperand::Activated(left), LexicalSemanticOperand::Activated(right)) => left
            .with_term_ref(|left| {
                right.with_term_ref(|right| {
                    if equivalent {
                        left.equivalent_equal(&right)
                    } else {
                        left.exact_equal(&right)
                    }
                })
            })
            .map_err(|_| InterpError::MalformedLexicalOperand)?
            .map_err(|_| InterpError::MalformedLexicalOperand)?
            .map_err(projection),
    })
}

#[allow(clippy::result_large_err)]
impl<'a, 'ctx, 'term_scope> Dispatcher<'a, 'ctx, 'term_scope> {
    pub(crate) fn selected_semantic_hash_with_resident(
        &mut self,
        operand: &Operand,
        resident: Option<ProcessWord>,
        ip: usize,
        fcalls: &mut i32,
    ) -> Result<u64, InterpError> {
        const SEMANTIC_SLICE_WORK: usize = 64;

        let Self {
            process,
            cur_module,
            proc_ctx,
            ..
        } = self;
        let proc_ctx = proc_ctx
            .as_deref_mut()
            .ok_or(InterpError::LexicalSemanticWorkspaceRequested { resume_ip: ip })?;
        let terms = proc_ctx
            .term_context
            .ok_or(InterpError::MissingLexicalTermLender)?;
        let holder = &process.resident_lexical_semantic;
        let no_pending_hash = holder.is_clear()
            && proc_ctx.lexical_semantics.as_ref().is_none_or(|context| {
                context.workspace.is_clear() && !context.workspace.has_instruction_barrier()
            });
        if no_pending_hash {
            let source = match resident {
                Some(word) => LexicalSemanticOperand::Resident(word),
                None => resolve_lexical_semantic_operand(
                    operand,
                    process,
                    cur_module.activated_module(),
                )?,
            };
            if let LexicalSemanticOperand::Resident(word) = source {
                let ready = with_selected_resident_term(terms, word, |value| {
                    value
                        .try_exact_hash_bounded(SEMANTIC_SLICE_WORK)
                        .map_err(|_| ())
                })
                .map_err(|_| InterpError::MalformedLexicalOperand)?;
                if let Some((hash, work_charged)) = ready {
                    charge_lexical_semantic_work(
                        fcalls,
                        &mut process.virtual_reduction_adjustment,
                        work_charged,
                    );
                    return Ok(hash);
                }
            }
        }
        let context = proc_ctx
            .lexical_semantics
            .as_mut()
            .ok_or(InterpError::LexicalSemanticWorkspaceRequested { resume_ip: ip })?;
        context
            .workspace
            .begin_instruction_barrier(ip, PreparedLexicalSemanticPurpose::ExactHash)
            .map_err(InterpError::LexicalSemanticFailure)?;
        if context.workspace.pending_hash_capacity().is_some() {
            match context.workspace.try_reserve_pending_hash_capacity() {
                Ok(()) => {}
                Err(PreparedLexicalSemanticWorkspaceRejection::Allocation) => {
                    return Err(InterpError::LexicalSemanticService {
                        resume_ip: ip,
                        allocation_retry: true,
                    });
                }
                Err(rejection) => {
                    context.workspace.finish_instruction_barrier();
                    return Err(InterpError::LexicalSemanticFailure(rejection));
                }
            }
        }
        if *context.read_used_this_lease {
            return Err(InterpError::LexicalSemanticService {
                resume_ip: ip,
                allocation_retry: false,
            });
        }
        let module = cur_module.activated_module();
        let operand = match resident {
            Some(word) => LexicalSemanticOperand::Resident(word),
            None => match resolve_lexical_semantic_operand(operand, process, module) {
                Ok(operand) => operand,
                Err(rejection) => {
                    context.workspace.finish_instruction_barrier();
                    return Err(rejection);
                }
            },
        };
        let capability = module.lexical_semantic_capability();
        *context.read_used_this_lease = true;
        if let LexicalSemanticOperand::Resident(word) = operand {
            let role = match process.prepare_resident_lexical_hash(ip, word) {
                Ok(role) => role,
                Err(PreparedLexicalSemanticWorkspaceRejection::Allocation) => {
                    return Err(InterpError::LexicalSemanticService {
                        resume_ip: ip,
                        allocation_retry: true,
                    });
                }
                Err(rejection) => {
                    process.finish_resident_lexical_semantic();
                    context.workspace.finish_instruction_barrier();
                    return Err(InterpError::LexicalSemanticFailure(rejection));
                }
            };
            let progress = proc_ctx.resident_ops.with_term_domain_lease(|lease| {
                start_or_resume_rooted_lexical_semantic_hash(
                    terms,
                    lease,
                    process.resident_lexical_semantic.allocated_mut(),
                    ip,
                    &capability,
                    role,
                    SEMANTIC_SLICE_WORK,
                )
            });
            return match progress {
                Ok(PreparedMapUpdateCandidateSemanticProgress::Pending { work_charged }) => {
                    charge_lexical_semantic_work(
                        fcalls,
                        &mut process.virtual_reduction_adjustment,
                        work_charged,
                    );
                    Err(InterpError::LexicalSemanticService {
                        resume_ip: ip,
                        allocation_retry: false,
                    })
                }
                Ok(PreparedMapUpdateCandidateSemanticProgress::NeedHashCapacity {
                    work_charged,
                    ..
                }) => {
                    charge_lexical_semantic_work(
                        fcalls,
                        &mut process.virtual_reduction_adjustment,
                        work_charged,
                    );
                    let allocation_retry = match classify_resident_lexical_capacity_reservation(
                        process
                            .resident_lexical_semantic
                            .allocated_mut()
                            .semantics
                            .allocated_mut()
                            .try_reserve_pending_hash_capacity(),
                        ip,
                    ) {
                        Ok(allocation_retry) => allocation_retry,
                        Err(error) => {
                            process.finish_resident_lexical_semantic();
                            if matches!(error, InterpError::LexicalSemanticFailure(_)) {
                                context.workspace.finish_instruction_barrier();
                            }
                            return Err(error);
                        }
                    };
                    Err(InterpError::LexicalSemanticService {
                        resume_ip: ip,
                        allocation_retry,
                    })
                }
                Ok(PreparedMapUpdateCandidateSemanticProgress::NeedResidentIdentityCapacity {
                    work_charged,
                }) => {
                    charge_lexical_semantic_work(
                        fcalls,
                        &mut process.virtual_reduction_adjustment,
                        work_charged,
                    );
                    let allocation_retry = match classify_resident_lexical_capacity_reservation(
                        process
                            .resident_lexical_semantic
                            .allocated_mut()
                            .semantics
                            .allocated_mut()
                            .try_reserve_pending_resident_identity_capacity(),
                        ip,
                    ) {
                        Ok(allocation_retry) => allocation_retry,
                        Err(error) => {
                            process.finish_resident_lexical_semantic();
                            if matches!(error, InterpError::LexicalSemanticFailure(_)) {
                                context.workspace.finish_instruction_barrier();
                            }
                            return Err(error);
                        }
                    };
                    Err(InterpError::LexicalSemanticService {
                        resume_ip: ip,
                        allocation_retry,
                    })
                }
                Ok(PreparedMapUpdateCandidateSemanticProgress::NeedMapScheduleCapacity {
                    work_charged,
                }) => {
                    charge_lexical_semantic_work(
                        fcalls,
                        &mut process.virtual_reduction_adjustment,
                        work_charged,
                    );
                    let allocation_retry = match classify_resident_lexical_capacity_reservation(
                        process
                            .resident_lexical_semantic
                            .allocated_mut()
                            .semantics
                            .allocated_mut()
                            .try_reserve_pending_map_schedule_capacity(),
                        ip,
                    ) {
                        Ok(allocation_retry) => allocation_retry,
                        Err(error) => {
                            process.finish_resident_lexical_semantic();
                            if matches!(error, InterpError::LexicalSemanticFailure(_)) {
                                context.workspace.finish_instruction_barrier();
                            }
                            return Err(error);
                        }
                    };
                    Err(InterpError::LexicalSemanticService {
                        resume_ip: ip,
                        allocation_retry,
                    })
                }
                Ok(PreparedMapUpdateCandidateSemanticProgress::NeedResidentSemanticRootPair {
                    ..
                }) => {
                    process.finish_resident_lexical_semantic();
                    Err(InterpError::LexicalSemanticFailure(
                        PreparedLexicalSemanticWorkspaceRejection::PurposeMismatch,
                    ))
                }
                Ok(PreparedMapUpdateCandidateSemanticProgress::NeedResidentSemanticRoot {
                    work_charged,
                    need,
                }) => {
                    charge_lexical_semantic_work(
                        fcalls,
                        &mut process.virtual_reduction_adjustment,
                        work_charged,
                    );
                    let admission = match process.prepare_resident_lexical_semantic_root(ip, need) {
                        Ok(admission) => admission,
                        Err(PreparedLexicalSemanticWorkspaceRejection::Allocation) => {
                            return Err(InterpError::LexicalSemanticService {
                                resume_ip: ip,
                                allocation_retry: true,
                            });
                        }
                        Err(rejection) => {
                            process.finish_resident_lexical_semantic();
                            context.workspace.finish_instruction_barrier();
                            return Err(InterpError::LexicalSemanticFailure(rejection));
                        }
                    };
                    Err(InterpError::LexicalSemanticRootRequested {
                        resume_ip: ip,
                        admission,
                    })
                }
                Ok(PreparedMapUpdateCandidateSemanticProgress::RetireDuplicateResidentRoot {
                    work_charged,
                    duplicate_role,
                    canonical_role,
                }) => {
                    charge_lexical_semantic_work(
                        fcalls,
                        &mut process.virtual_reduction_adjustment,
                        work_charged,
                    );
                    let holder = process.resident_lexical_semantic.allocated_mut();
                    if duplicate_role.checked_add(1) != Some(holder.roots.len())
                        || canonical_role >= duplicate_role
                        || holder.semantic_root_admission.is_some()
                    {
                        holder.clear();
                        return Err(InterpError::LexicalSemanticFailure(
                            PreparedLexicalSemanticWorkspaceRejection::PurposeMismatch,
                        ));
                    }
                    holder.roots.pop();
                    Err(InterpError::LexicalSemanticService {
                        resume_ip: ip,
                        allocation_retry: false,
                    })
                }
                Ok(PreparedMapUpdateCandidateSemanticProgress::ReadyHash {
                    work_charged,
                    hash,
                }) => {
                    charge_lexical_semantic_work(
                        fcalls,
                        &mut process.virtual_reduction_adjustment,
                        work_charged,
                    );
                    process.finish_resident_lexical_semantic();
                    context.workspace.finish_instruction_barrier();
                    release_completed_lexical_semantic_read(
                        &process.resident_lexical_semantic,
                        context,
                        *fcalls,
                    );
                    Ok(hash)
                }
                Ok(
                    PreparedMapUpdateCandidateSemanticProgress::NeedPairCapacity { .. }
                    | PreparedMapUpdateCandidateSemanticProgress::Ready { .. }
                    | PreparedMapUpdateCandidateSemanticProgress::ReadyOrder { .. }
                    | PreparedMapUpdateCandidateSemanticProgress::ReadyRoutedMembership { .. }
                    | PreparedMapUpdateCandidateSemanticProgress::ReadyMembership { .. },
                ) => {
                    process.finish_resident_lexical_semantic();
                    Err(InterpError::LexicalSemanticFailure(
                        PreparedLexicalSemanticWorkspaceRejection::PurposeMismatch,
                    ))
                }
                Err(failure) => {
                    charge_lexical_semantic_work(
                        fcalls,
                        &mut process.virtual_reduction_adjustment,
                        failure.work_charged,
                    );
                    let rejection = match failure.rejection {
                        dreamvm_term::PreparedMapUpdateCandidateSemanticRejection::Plan(
                            rejection,
                        ) => map_map_update_semantic_plan_rejection_to_lexical(rejection),
                        dreamvm_term::PreparedMapUpdateCandidateSemanticRejection::Semantic(
                            rejection,
                        ) => rejection,
                    };
                    process.finish_resident_lexical_semantic();
                    match rejection {
                        PreparedLexicalSemanticWorkspaceRejection::PublicationChanged
                        | PreparedLexicalSemanticWorkspaceRejection::ActivatedOwnerChanged => {
                            Err(InterpError::LexicalSemanticService {
                                resume_ip: ip,
                                allocation_retry: false,
                            })
                        }
                        rejection => {
                            context.workspace.finish_instruction_barrier();
                            Err(InterpError::LexicalSemanticFailure(rejection))
                        }
                    }
                }
            };
        }
        let attempt = match start_or_resume_lexical_semantic_hash_operand(
            terms,
            context.workspace,
            &capability,
            &operand,
            SEMANTIC_SLICE_WORK,
        ) {
            Ok(attempt) => attempt,
            Err(rejection) => {
                context.workspace.finish_instruction_barrier();
                return Err(rejection);
            }
        };
        match attempt {
            Ok(PreparedLexicalSemanticWorkspaceProgress::Pending { work_charged }) => {
                charge_lexical_semantic_work(
                    fcalls,
                    &mut process.virtual_reduction_adjustment,
                    work_charged,
                );
                Err(InterpError::LexicalSemanticService {
                    resume_ip: ip,
                    allocation_retry: false,
                })
            }
            Ok(PreparedLexicalSemanticWorkspaceProgress::NeedCapacity { work_charged, .. }) => {
                charge_lexical_semantic_work(
                    fcalls,
                    &mut process.virtual_reduction_adjustment,
                    work_charged,
                );
                let allocation_retry = match context.workspace.try_reserve_pending_hash_capacity() {
                    Ok(()) => false,
                    Err(PreparedLexicalSemanticWorkspaceRejection::Allocation) => true,
                    Err(rejection) => {
                        context.workspace.finish_instruction_barrier();
                        return Err(InterpError::LexicalSemanticFailure(rejection));
                    }
                };
                Err(InterpError::LexicalSemanticService {
                    resume_ip: ip,
                    allocation_retry,
                })
            }
            Ok(PreparedLexicalSemanticWorkspaceProgress::Ready {
                work_charged,
                result: PreparedLexicalSemanticResult::Hash(hash),
            }) => {
                charge_lexical_semantic_work(
                    fcalls,
                    &mut process.virtual_reduction_adjustment,
                    work_charged,
                );
                context.workspace.finish_instruction_barrier();
                release_completed_lexical_semantic_read(
                    &process.resident_lexical_semantic,
                    context,
                    *fcalls,
                );
                Ok(hash)
            }
            Ok(PreparedLexicalSemanticWorkspaceProgress::Ready { .. }) => {
                context.workspace.finish_instruction_barrier();
                Err(InterpError::LexicalSemanticFailure(
                    PreparedLexicalSemanticWorkspaceRejection::PurposeMismatch,
                ))
            }
            Err(failure) => {
                charge_lexical_semantic_work(
                    fcalls,
                    &mut process.virtual_reduction_adjustment,
                    failure.work_charged,
                );
                match failure.rejection {
                    PreparedLexicalSemanticWorkspaceRejection::PublicationChanged
                    | PreparedLexicalSemanticWorkspaceRejection::ActivatedOwnerChanged => {
                        Err(InterpError::LexicalSemanticService {
                            resume_ip: ip,
                            allocation_retry: false,
                        })
                    }
                    rejection => {
                        context.workspace.finish_instruction_barrier();
                        Err(InterpError::LexicalSemanticFailure(rejection))
                    }
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn selected_semantic_pair_with_resident_operands(
        &mut self,
        left_coordinate: &Operand,
        resident_left: Option<ProcessWord>,
        right_coordinate: &Operand,
        resident_right: Option<ProcessWord>,
        ip: usize,
        fcalls: &mut i32,
        purpose: PreparedLexicalSemanticPurpose,
    ) -> Result<PreparedLexicalSemanticResult, InterpError> {
        let Self {
            process,
            cur_module,
            proc_ctx,
            ..
        } = self;
        let proc_ctx = proc_ctx
            .as_deref_mut()
            .ok_or(InterpError::LexicalSemanticWorkspaceRequested { resume_ip: ip })?;
        let terms = proc_ctx
            .term_context
            .ok_or(InterpError::MissingLexicalTermLender)?;
        let context = proc_ctx
            .lexical_semantics
            .as_mut()
            .ok_or(InterpError::LexicalSemanticWorkspaceRequested { resume_ip: ip })?;
        proc_ctx.resident_ops.with_term_domain_lease(|lease| {
            shared_selected_semantic_pair(
                process,
                cur_module.activated_module(),
                terms,
                context,
                lease,
                left_coordinate,
                resident_left,
                right_coordinate,
                resident_right,
                ip,
                fcalls,
                purpose,
            )
        })
    }

    pub(crate) fn selected_equality(
        &mut self,
        left: &Operand,
        right: &Operand,
        ip: usize,
        purpose: PreparedLexicalSemanticPurpose,
    ) -> Result<bool, InterpError> {
        let Self {
            process,
            cur_module,
            proc_ctx,
            ..
        } = self;
        let proc_ctx = proc_ctx
            .as_deref_mut()
            .ok_or(InterpError::LexicalSemanticWorkspaceRequested { resume_ip: ip })?;
        let terms = proc_ctx
            .term_context
            .ok_or(InterpError::MissingLexicalTermLender)?;
        shared_selected_equality(
            process,
            cur_module.activated_module(),
            terms,
            proc_ctx.services.identity_domain(),
            left,
            right,
            purpose,
        )
    }

    pub(crate) fn selected_arithmetic_order(
        &mut self,
        left: &Operand,
        right: &Operand,
        ip: usize,
        _fcalls: &mut i32,
    ) -> Result<std::cmp::Ordering, InterpError> {
        let proc_ctx = self
            .proc_ctx
            .as_deref()
            .ok_or(InterpError::LexicalSemanticWorkspaceRequested { resume_ip: ip })?;
        let terms = proc_ctx
            .term_context
            .ok_or(InterpError::MissingLexicalTermLender)?;
        let module = self.cur_module.activated_module();
        if !module.belongs_to_vm(proc_ctx.services.identity_domain()) {
            return Err(InterpError::ForeignActivatedOperand);
        }
        let left = resolve_lexical_semantic_operand(left, self.process, module)?;
        let right = resolve_lexical_semantic_operand(right, self.process, module)?;
        let projection = |rejection| {
            InterpError::LexicalSemanticFailure(match rejection {
                RegionSetTermProjectionRejection::Allocation => {
                    PreparedLexicalSemanticWorkspaceRejection::Allocation
                }
                _ => PreparedLexicalSemanticWorkspaceRejection::OwnerStorageMalformed,
            })
        };
        terms.with_term_read_loan(|loan| match (&left, &right) {
            (LexicalSemanticOperand::Resident(left), LexicalSemanticOperand::Resident(right)) => {
                loan.with_term_ref_pair(*left, *right, |left, right| left.arithmetic_cmp(&right))
                    .map_err(|_| InterpError::MalformedLexicalOperand)?
                    .map_err(projection)
            }
            (
                LexicalSemanticOperand::Resident(word),
                LexicalSemanticOperand::Activated(literal),
            ) => loan
                .with_term_ref(*word, |resident| {
                    literal.with_term_ref(|literal| resident.arithmetic_cmp_activated(&literal))
                })
                .map_err(|_| InterpError::MalformedLexicalOperand)?
                .map_err(|_| InterpError::MalformedLexicalOperand)?
                .map_err(projection),
            (
                LexicalSemanticOperand::Activated(literal),
                LexicalSemanticOperand::Resident(word),
            ) => loan
                .with_term_ref(*word, |resident| {
                    literal.with_term_ref(|literal| {
                        resident
                            .arithmetic_cmp_activated(&literal)
                            .map(std::cmp::Ordering::reverse)
                    })
                })
                .map_err(|_| InterpError::MalformedLexicalOperand)?
                .map_err(|_| InterpError::MalformedLexicalOperand)?
                .map_err(projection),
            (LexicalSemanticOperand::Activated(left), LexicalSemanticOperand::Activated(right)) => {
                left.with_term_ref(|left| right.with_term_ref(|right| left.arithmetic_cmp(&right)))
                    .map_err(|_| InterpError::MalformedLexicalOperand)?
                    .map_err(|_| InterpError::MalformedLexicalOperand)?
                    .map_err(projection)
            }
        })
    }
}

// Keep the canonical move-only interpreter handoff inline on the Err path.
#[allow(clippy::result_large_err)]
pub(crate) fn resolve_lexical_semantic_operand<'module>(
    operand: &Operand,
    process: &ProcessImpl,
    module: &'module ActivatedExecutionModule,
) -> Result<LexicalSemanticOperand<'module>, InterpError> {
    match operand {
        Operand::Literal(value) => module
            .operand(value)
            .map(LexicalSemanticOperand::Activated)
            .map_err(|_| InterpError::ForeignActivatedOperand),
        Operand::Register(reg @ Register::X(index)) => {
            let index = usize::from(*index);
            if let Some(word) = process.x_regs.get(index) {
                Ok(LexicalSemanticOperand::Resident(*word))
            } else if index < X_REG_COUNT {
                Ok(LexicalSemanticOperand::Resident(process.nil_word))
            } else {
                Err(InterpError::RegisterOutOfBounds { reg: *reg })
            }
        }
        Operand::Register(reg @ Register::Y(index)) => {
            let index = usize::from(*index);
            if index < process.y_top {
                Ok(LexicalSemanticOperand::Resident(
                    process.y_stack[process.y_top - 1 - index],
                ))
            } else {
                Err(InterpError::RegisterOutOfBounds { reg: *reg })
            }
        }
    }
}

// Keep the canonical move-only interpreter handoff inline on the Err path.
#[allow(clippy::result_large_err)]
pub(crate) fn start_or_resume_lexical_semantic_hash_operand(
    terms: &dreamvm_process::ProcessTermContext<'_>,
    workspace: &mut PreparedLexicalSemanticWorkspace,
    capability: &ActivatedModuleLiteralSemanticCapability<'_>,
    operand: &LexicalSemanticOperand<'_>,
    work_budget: usize,
) -> Result<
    Result<
        PreparedLexicalSemanticWorkspaceProgress,
        dreamvm_term::PreparedLexicalSemanticWorkspaceFailure,
    >,
    InterpError,
> {
    match operand {
        LexicalSemanticOperand::Resident(word) => Ok(terms.start_or_resume_lexical_semantic_hash(
            workspace,
            capability,
            PreparedLexicalSemanticOperandRef::Resident(*word),
            work_budget,
        )),
        LexicalSemanticOperand::Activated(value) => value
            .with_term_ref(|value| {
                terms.start_or_resume_lexical_semantic_hash(
                    workspace,
                    capability,
                    PreparedLexicalSemanticOperandRef::Activated(&value),
                    work_budget,
                )
            })
            .map_err(|_| InterpError::MalformedLexicalOperand),
    }
}

// Keep the canonical move-only interpreter handoff inline on the Err path.
#[allow(clippy::result_large_err)]
pub(crate) fn start_or_resume_lexical_semantic_operands(
    terms: &dreamvm_process::ProcessTermContext<'_>,
    workspace: &mut PreparedLexicalSemanticWorkspace,
    capability: &ActivatedModuleLiteralSemanticCapability<'_>,
    purpose: PreparedLexicalSemanticPurpose,
    left: &LexicalSemanticOperand<'_>,
    right: &LexicalSemanticOperand<'_>,
    work_budget: usize,
) -> Result<
    Result<
        PreparedLexicalSemanticWorkspaceProgress,
        dreamvm_term::PreparedLexicalSemanticWorkspaceFailure,
    >,
    InterpError,
> {
    match (left, right) {
        (LexicalSemanticOperand::Resident(left), LexicalSemanticOperand::Resident(right)) => {
            Ok(terms.start_or_resume_lexical_semantic_pair(
                workspace,
                capability,
                purpose,
                PreparedLexicalSemanticOperandRef::Resident(*left),
                PreparedLexicalSemanticOperandRef::Resident(*right),
                work_budget,
            ))
        }
        (LexicalSemanticOperand::Resident(left), LexicalSemanticOperand::Activated(right)) => right
            .with_term_ref(|right| {
                terms.start_or_resume_lexical_semantic_pair(
                    workspace,
                    capability,
                    purpose,
                    PreparedLexicalSemanticOperandRef::Resident(*left),
                    PreparedLexicalSemanticOperandRef::Activated(&right),
                    work_budget,
                )
            })
            .map_err(|_| InterpError::MalformedLexicalOperand),
        (LexicalSemanticOperand::Activated(left), LexicalSemanticOperand::Resident(right)) => left
            .with_term_ref(|left| {
                terms.start_or_resume_lexical_semantic_pair(
                    workspace,
                    capability,
                    purpose,
                    PreparedLexicalSemanticOperandRef::Activated(&left),
                    PreparedLexicalSemanticOperandRef::Resident(*right),
                    work_budget,
                )
            })
            .map_err(|_| InterpError::MalformedLexicalOperand),
        (LexicalSemanticOperand::Activated(left), LexicalSemanticOperand::Activated(right)) => left
            .with_term_ref(|left| {
                right.with_term_ref(|right| {
                    terms.start_or_resume_lexical_semantic_pair(
                        workspace,
                        capability,
                        purpose,
                        PreparedLexicalSemanticOperandRef::Activated(&left),
                        PreparedLexicalSemanticOperandRef::Activated(&right),
                        work_budget,
                    )
                })
            })
            .map_err(|_| InterpError::MalformedLexicalOperand)?
            .map_err(|_| InterpError::MalformedLexicalOperand),
    }
}

#[allow(clippy::too_many_arguments)]
// Keep the canonical move-only interpreter handoff inline on the Err path.
#[allow(clippy::result_large_err)]
pub(crate) fn advance_rooted_lexical_semantic_operands(
    loan: &mut dreamvm_term::RegionSetSemanticPairLoan<'_>,
    lease: &SchedulerTermLease,
    workspace: &mut PreparedMapUpdateCandidateSemanticWorkspace,
    roots: PreparedMapUpdateResidentRootSet<'_>,
    resume_ip: usize,
    capability: &ActivatedModuleLiteralSemanticCapability<'_>,
    purpose: PreparedLexicalSemanticPurpose,
    left: &LexicalSemanticOperand<'_>,
    left_role: Option<usize>,
    right: &LexicalSemanticOperand<'_>,
    right_role: Option<usize>,
    work_budget: usize,
) -> Result<
    Result<
        PreparedMapUpdateCandidateSemanticProgress,
        dreamvm_term::PreparedMapUpdateCandidateSemanticFailure,
    >,
    InterpError,
> {
    let generation = u64::try_from(resume_ip)
        .ok()
        .and_then(|ip| ip.checked_add(1))
        .ok_or(InterpError::LexicalSemanticFailure(
            PreparedLexicalSemanticWorkspaceRejection::Capacity,
        ))?;
    match (left, right) {
        (LexicalSemanticOperand::Resident(left), LexicalSemanticOperand::Resident(right)) => {
            Ok(loan.advance_single_root(
                lease,
                generation,
                workspace,
                roots,
                capability,
                purpose,
                PreparedLexicalSemanticOperandRef::Resident(*left),
                left_role,
                None,
                PreparedLexicalSemanticOperandRef::Resident(*right),
                right_role,
                None,
                work_budget,
            ))
        }
        (LexicalSemanticOperand::Resident(left), LexicalSemanticOperand::Activated(right)) => right
            .with_term_ref(|right| {
                loan.advance_single_root(
                    lease,
                    generation,
                    workspace,
                    roots,
                    capability,
                    purpose,
                    PreparedLexicalSemanticOperandRef::Resident(*left),
                    left_role,
                    None,
                    PreparedLexicalSemanticOperandRef::Activated(&right),
                    None,
                    Some(1),
                    work_budget,
                )
            })
            .map_err(|_| InterpError::MalformedLexicalOperand),
        (LexicalSemanticOperand::Activated(left), LexicalSemanticOperand::Resident(right)) => left
            .with_term_ref(|left| {
                loan.advance_single_root(
                    lease,
                    generation,
                    workspace,
                    roots,
                    capability,
                    purpose,
                    PreparedLexicalSemanticOperandRef::Activated(&left),
                    None,
                    Some(0),
                    PreparedLexicalSemanticOperandRef::Resident(*right),
                    right_role,
                    None,
                    work_budget,
                )
            })
            .map_err(|_| InterpError::MalformedLexicalOperand),
        (LexicalSemanticOperand::Activated(left), LexicalSemanticOperand::Activated(right)) => left
            .with_term_ref(|left| {
                right.with_term_ref(|right| {
                    loan.advance_single_root(
                        lease,
                        generation,
                        workspace,
                        roots,
                        capability,
                        purpose,
                        PreparedLexicalSemanticOperandRef::Activated(&left),
                        None,
                        Some(0),
                        PreparedLexicalSemanticOperandRef::Activated(&right),
                        None,
                        Some(1),
                        work_budget,
                    )
                })
            })
            .map_err(|_| InterpError::MalformedLexicalOperand)?
            .map_err(|_| InterpError::MalformedLexicalOperand),
    }
}

pub(crate) fn start_or_resume_rooted_lexical_semantic_hash(
    terms: &dreamvm_process::ProcessTermContext<'_>,
    lease: &SchedulerTermLease,
    holder: &mut crate::ResidentLexicalSemanticHolderInner,
    resume_ip: usize,
    capability: &ActivatedModuleLiteralSemanticCapability<'_>,
    root_role: usize,
    work_budget: usize,
) -> Result<
    PreparedMapUpdateCandidateSemanticProgress,
    dreamvm_term::PreparedMapUpdateCandidateSemanticFailure,
> {
    let (base_roots, semantic_roots) = holder.roots.split_at(1);
    let generation = u64::try_from(resume_ip)
        .ok()
        .and_then(|ip| ip.checked_add(1))
        .unwrap_or(u64::MAX);
    terms.start_or_resume_map_update_rooted_hash(
        lease,
        generation,
        root_role,
        PreparedMapUpdateResidentRootSet::new(base_roots, semantic_roots),
        holder.semantics.allocated_mut(),
        capability,
        work_budget,
    )
}

pub(crate) fn release_completed_lexical_semantic_read(
    holder: &ResidentLexicalSemanticHolder,
    context: &mut ProcessBifLexicalSemantics<'_>,
    fcalls: i32,
) {
    if fcalls > 0
        && holder.is_clear()
        && context.workspace.is_clear()
        && !context.workspace.has_instruction_barrier()
    {
        *context.read_used_this_lease = false;
    }
}

// Atomic instruction preparation keeps its bounded physical slices even after
// this allowance is spent. Its next authored checkpoint still owns renewal.
pub(crate) fn charge_lexical_semantic_work(
    fcalls: &mut i32,
    virtual_reduction_adjustment: &mut i64,
    work_charged: usize,
) {
    let charge = i32::try_from(work_charged).unwrap_or(i32::MAX);
    let before = *fcalls;
    *fcalls = fcalls.saturating_sub(charge);
    *virtual_reduction_adjustment =
        virtual_reduction_adjustment.saturating_add(i64::from(before) - i64::from(*fcalls));
}

pub(crate) fn map_map_update_semantic_plan_failure(
    rejection: PreparedMapUpdateSemanticPlanRejection,
) -> MapUpdateSettlementFailure {
    match rejection {
        PreparedMapUpdateSemanticPlanRejection::Allocation => {
            MapUpdateSettlementFailure::Allocation
        }
        PreparedMapUpdateSemanticPlanRejection::TermDomain(_)
        | PreparedMapUpdateSemanticPlanRejection::MapRoot
        | PreparedMapUpdateSemanticPlanRejection::SourceChanged
        | PreparedMapUpdateSemanticPlanRejection::RoleMismatch
        | PreparedMapUpdateSemanticPlanRejection::PlanIdentityMismatch
        | PreparedMapUpdateSemanticPlanRejection::Candidate
        | PreparedMapUpdateSemanticPlanRejection::BindingExpired => {
            MapUpdateSettlementFailure::InvalidInstruction
        }
    }
}

pub(crate) fn map_map_update_semantic_plan_rejection_to_lexical(
    rejection: PreparedMapUpdateSemanticPlanRejection,
) -> PreparedLexicalSemanticWorkspaceRejection {
    match rejection {
        PreparedMapUpdateSemanticPlanRejection::Allocation => {
            PreparedLexicalSemanticWorkspaceRejection::Allocation
        }
        PreparedMapUpdateSemanticPlanRejection::SourceChanged => {
            PreparedLexicalSemanticWorkspaceRejection::PublicationChanged
        }
        PreparedMapUpdateSemanticPlanRejection::TermDomain(_)
        | PreparedMapUpdateSemanticPlanRejection::MapRoot
        | PreparedMapUpdateSemanticPlanRejection::RoleMismatch
        | PreparedMapUpdateSemanticPlanRejection::PlanIdentityMismatch
        | PreparedMapUpdateSemanticPlanRejection::Candidate
        | PreparedMapUpdateSemanticPlanRejection::BindingExpired => {
            PreparedLexicalSemanticWorkspaceRejection::OwnerStorageMalformed
        }
    }
}

// Keep the canonical move-only interpreter handoff inline on the Err path.
#[allow(clippy::result_large_err)]
pub(crate) fn classify_resident_lexical_capacity_reservation(
    result: Result<(), PreparedMapUpdateSemanticPlanRejection>,
    resume_ip: usize,
) -> Result<bool, InterpError> {
    match result {
        Ok(()) => Ok(false),
        Err(PreparedMapUpdateSemanticPlanRejection::Allocation) => Ok(true),
        Err(rejection) => {
            let rejection = map_map_update_semantic_plan_rejection_to_lexical(rejection);
            match rejection {
                PreparedLexicalSemanticWorkspaceRejection::PublicationChanged
                | PreparedLexicalSemanticWorkspaceRejection::ActivatedOwnerChanged => {
                    Err(InterpError::LexicalSemanticService {
                        resume_ip,
                        allocation_retry: false,
                    })
                }
                rejection => Err(InterpError::LexicalSemanticFailure(rejection)),
            }
        }
    }
}

/// Lend one selected source through its exact resident or activated owner.
///
/// The callback is higher-ranked, so neither owner-relative view can escape.
/// Classification and scalar child projection allocate nothing. Complex
/// comparison runs only through the Task-cold operand-local semantic workspace,
/// without creating an owning value or exposing a raw word.
// Keep the canonical move-only interpreter handoff inline on the Err path.
#[allow(clippy::result_large_err)]
pub(crate) fn with_lexical_operand<R>(
    op: &Operand,
    process: &ProcessImpl,
    module: &ActivatedExecutionModule,
    terms: &dreamvm_process::ProcessTermContext<'_>,
    read: impl for<'term> FnOnce(LexicalOperandRef<'term>) -> Result<R, InterpError>,
) -> Result<R, InterpError> {
    match op {
        Operand::Literal(value) => module
            .operand(value)
            .map_err(|_| InterpError::ForeignActivatedOperand)?
            .with_term_ref(|term| read(LexicalOperandRef::Activated(term)))
            .map_err(|_| InterpError::MalformedLexicalOperand)?,
        Operand::Register(_) => {
            let word = resident_lexical_word(op, process)?
                .expect("a resident register operand has one holder word");
            let mut read = Some(read);
            let mut result = None;
            terms
                .with_term_ref(word, &mut |term| {
                    let read = read
                        .take()
                        .expect("one resident operand invokes its lexical reader once");
                    result = Some(read(LexicalOperandRef::Resident(term)));
                })
                .map_err(|_| InterpError::MalformedLexicalOperand)?;
            result.expect("an admitted resident operand invokes its lexical reader")
        }
    }
}

#[allow(
    clippy::result_large_err,
    reason = "register bounds retain the interpreter's canonical move-only error inline"
)]
pub(crate) fn resident_lexical_word(
    op: &Operand,
    process: &ProcessImpl,
) -> Result<Option<ExecutionWord>, InterpError> {
    match op {
        Operand::Literal(_) => Ok(None),
        Operand::Register(reg @ Register::X(index)) => {
            let index = usize::from(*index);
            if let Some(word) = process.x_regs.get(index) {
                Ok(Some(*word))
            } else if index < X_REG_COUNT {
                Ok(Some(process.nil_word))
            } else {
                Err(InterpError::RegisterOutOfBounds { reg: *reg })
            }
        }
        Operand::Register(reg @ Register::Y(index)) => {
            let index = usize::from(*index);
            if index < process.y_top {
                Ok(Some(process.y_stack[process.y_top - 1 - index]))
            } else {
                Err(InterpError::RegisterOutOfBounds { reg: *reg })
            }
        }
    }
}
