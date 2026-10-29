//! Resident config-fd settlement.

use crate::*;

// Preserve inline scheduler handoffs without allocating on the Err path.
#[allow(clippy::result_large_err)]
impl ProcessImpl {
    pub(crate) fn prepare_selected_init_config_fd(
        &mut self,
        site: ResidentStatelessBifSite,
        tail: bool,
        owner: ExecutionModuleDispatchBorrow,
        init: Arc<InitArgs>,
        domain: dreamvm_term::VmIdentityDomain,
        set: bool,
    ) -> Result<(), InterpError> {
        let target = ResidentBifTarget::InitConfigFd { set };
        let count = if set { 2 } else { 1 };
        if let Some(holder) = self.gates.resident_stateless_bif().as_ref() {
            if holder.resume_ip != self.ip
                || holder.target != target
                || holder.site != site
                || holder.destination != Register::X(0)
                || holder.fail != Label::NO_FAIL
                || holder.tail != tail
                || !holder.owner.same_dispatch_owner(&owner)
                || holder.arguments.len() != count
                || !holder.config_fd.as_ref().is_some_and(|call| {
                    Arc::ptr_eq(&call.init, &init) && call.domain.same_vm(&domain)
                })
            {
                return Err(ResidentStatelessBifFailure::StaleRequest.into());
            }
            if holder.terminal.is_some() {
                return Ok(());
            }
            return Err(InterpError::StatelessBifDispatchRequested {
                request: ResidentStatelessBifRequest {
                    generation: holder.generation,
                    resume_ip: holder.resume_ip,
                    target,
                    site,
                    destination: Register::X(0),
                    fail: Label::NO_FAIL,
                    tail,
                    owner,
                    activated: Box::default(),
                    literal_slots: Box::default(),
                    inline_admission: None,
                    _thread_bound: core::marker::PhantomData,
                },
            });
        }
        let inputs = self
            .x_regs
            .get(..count)
            .ok_or(ResidentStatelessBifFailure::ForeignOperand)?;
        let mut arguments = Vec::new();
        arguments
            .try_reserve_exact(count)
            .map_err(|_| ResidentStatelessBifFailure::HolderAllocation)?;
        arguments.extend_from_slice(inputs);
        let config_fd = selected_config_fd::ConfigFdCallOwner::prepare(init, domain, set)?;
        let result = self.reserve_resident_stateless_bif(
            target,
            site,
            Register::X(0),
            Label::NO_FAIL,
            tail,
            owner,
            arguments,
            Vec::new(),
            Vec::new(),
            None,
        );
        if matches!(
            &result,
            Err(InterpError::StatelessBifDispatchRequested { .. })
        ) {
            self.gates
                .resident_stateless_bif_mut()
                .as_mut()
                .expect("the configuration request installs its holder")
                .config_fd = Some(config_fd);
        }
        result
    }

    fn config_fd_call_mut(
        &mut self,
        target: PreparedResidentStatelessBifTarget,
    ) -> Result<&mut selected_config_fd::ConfigFdCall, ResidentStatelessBifFailure> {
        let holder = self
            .gates
            .resident_stateless_bif_mut()
            .as_mut()
            .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
        if holder.generation != target.generation || holder.terminal.is_some() {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        holder
            .config_fd
            .as_deref_mut()
            .ok_or(ResidentStatelessBifFailure::StaleRequest)
    }

    /// Whether this exact configuration call owns its bounded source detach.
    #[doc(hidden)]
    pub fn init_config_fd_detach_installed(
        &mut self,
        target: PreparedResidentStatelessBifTarget,
    ) -> Result<bool, ResidentStatelessBifFailure> {
        Ok(self.config_fd_call_mut(target)?.detach.is_some())
    }

    /// Detach arbitrary authored keys and values under the complete inventory.
    #[doc(hidden)]
    pub fn start_init_config_fd_detach(
        &mut self,
        target: PreparedResidentStatelessBifTarget,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        Result<(), dreamvm_gc::ProcessOwnedTermCohortDetachFailure>,
        ResidentStatelessBifFailure,
    > {
        let holder = self
            .gates
            .resident_stateless_bif_mut()
            .as_mut()
            .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
        let holder = &mut **holder;
        let call = holder
            .config_fd
            .as_mut()
            .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
        if holder.generation != target.generation
            || holder.terminal.is_some()
            || call.detach.is_some()
            || call.sources.is_some()
            || holder.arguments.len() != if call.set { 2 } else { 1 }
        {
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

    /// Resume the retained configuration source session without input replay.
    #[doc(hidden)]
    pub fn with_init_config_fd_detach_mut<R>(
        &mut self,
        target: PreparedResidentStatelessBifTarget,
        use_detach: impl FnOnce(&mut dreamvm_gc::ProcessOwnedTermCohortDetachSession) -> R,
    ) -> Result<R, ResidentStatelessBifFailure> {
        let detach = self
            .config_fd_call_mut(target)?
            .detach
            .as_mut()
            .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
        Ok(use_detach(detach))
    }

    /// Withdraw the ready session before its existing cohort publication.
    #[doc(hidden)]
    pub fn take_init_config_fd_detach(
        &mut self,
        target: PreparedResidentStatelessBifTarget,
    ) -> Result<dreamvm_gc::ProcessOwnedTermCohortDetachSession, ResidentStatelessBifFailure> {
        self.config_fd_call_mut(target)?
            .detach
            .take()
            .ok_or(ResidentStatelessBifFailure::StaleRequest)
    }

    /// Retain the exact authored source cohort across every cache retry.
    #[doc(hidden)]
    pub fn finish_init_config_fd_detach(
        &mut self,
        target: PreparedResidentStatelessBifTarget,
        cohort: dreamvm_term::OwnedTermCohort,
    ) -> Result<(), (ResidentStatelessBifFailure, dreamvm_term::OwnedTermCohort)> {
        let call = match self.config_fd_call_mut(target) {
            Ok(call) => call,
            Err(failure) => return Err((failure, cohort)),
        };
        if call.detach.is_some()
            || call.sources.is_some()
            || cohort.len() != if call.set { 2 } else { 1 }
        {
            return Err((ResidentStatelessBifFailure::StaleRequest, cohort));
        }
        let mut sources = cohort.into_terms();
        let key = sources
            .next()
            .expect("the configuration cohort retains its key");
        let value = if call.set {
            Some(sources.next().expect("the setter cohort retains its value"))
        } else {
            None
        };
        assert!(sources.next().is_none());
        call.sources = Some(selected_config_fd::ConfigFdSources { key, value });
        Ok(())
    }

    /// Start the updated-map detach while its exact map result stays inventoried.
    #[doc(hidden)]
    pub fn start_init_config_fd_result_detach(
        &mut self,
        target: PreparedResidentStatelessBifTarget,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        Result<(), dreamvm_gc::ProcessOwnedTermCohortDetachFailure>,
        ResidentStatelessBifFailure,
    > {
        let map = self
            .resident_map_update
            .as_deref()
            .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
        if map.completion
            != (ResidentMapUpdateCompletion::InitConfigFd {
                generation: target.generation,
                imported: true,
            })
            || map.stage != ResidentMapUpdateStage::PointsComplete
            || !map.result_initialized
        {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        let result = map.result;
        let call = self.config_fd_call_mut(target)?;
        if !call.set
            || !call.map_ready
            || call.detach.is_some()
            || call.result.is_some()
            || call.sources.is_none()
        {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        match scope.start_owned_term_cohort_detach(lease, vec![result]) {
            Ok(detach) => {
                call.detach = Some(detach);
                Ok(Ok(()))
            }
            Err(failure) => Ok(Err(failure)),
        }
    }

    /// Retain the updated canonical map before acquiring cache publication credit.
    #[doc(hidden)]
    pub fn finish_init_config_fd_result_detach(
        &mut self,
        target: PreparedResidentStatelessBifTarget,
        cohort: dreamvm_term::OwnedTermCohort,
    ) -> Result<(), (ResidentStatelessBifFailure, dreamvm_term::OwnedTermCohort)> {
        let call = match self.config_fd_call_mut(target) {
            Ok(call) => call,
            Err(failure) => return Err((failure, cohort)),
        };
        if !call.set
            || !call.map_ready
            || call.detach.is_some()
            || call.result.is_some()
            || cohort.len() != 1
        {
            return Err((ResidentStatelessBifFailure::StaleRequest, cohort));
        }
        let mut roles = cohort.into_terms();
        call.result = Some(
            roles
                .next()
                .expect("the updated-map cohort retains its sole role"),
        );
        assert!(roles.next().is_none());
        Ok(())
    }

    /// Advance the retained canonical configuration source recipe.
    #[doc(hidden)]
    pub fn advance_init_config_fd_source(
        &mut self,
        target: PreparedResidentStatelessBifTarget,
    ) -> Result<InitConfigFdSourceAction, ResidentStatelessBifFailure> {
        self.config_fd_call_mut(target)?.advance_source()
    }

    /// Capture the current cache only after the caller holder is admitted.
    #[doc(hidden)]
    pub fn capture_init_config_fd_snapshot(
        &mut self,
        target: PreparedResidentStatelessBifTarget,
        domain: &dreamvm_term::VmIdentityDomain,
    ) -> Result<(), ResidentStatelessBifFailure> {
        let call = self.config_fd_call_mut(target)?;
        if !call.domain.same_vm(domain) || call.snapshot.is_some() {
            return Err(ResidentStatelessBifFailure::ForeignOperand);
        }
        let snapshot = call
            .init
            .config_descriptors
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .snapshot(domain)
            .map_err(|failure| match failure {
                selected_config_fd::ConfigFdCacheFailure::Capacity => {
                    ResidentStatelessBifFailure::HolderAllocation
                }
                selected_config_fd::ConfigFdCacheFailure::ForeignVm => {
                    ResidentStatelessBifFailure::ForeignOperand
                }
            })?;
        call.snapshot = Some(snapshot);
        Ok(())
    }

    /// Observe the next closed configuration operation without lending sources.
    #[doc(hidden)]
    pub fn init_config_fd_status(
        &mut self,
        target: PreparedResidentStatelessBifTarget,
    ) -> Result<InitConfigFdStatus, ResidentStatelessBifFailure> {
        Ok(self.config_fd_call_mut(target)?.status())
    }

    /// Retain resource refusal for the ordinary selected exception terminal.
    #[doc(hidden)]
    pub fn init_config_fd_system_limit(
        &mut self,
        target: PreparedResidentStatelessBifTarget,
    ) -> Result<(), ResidentStatelessBifFailure> {
        if let Some(map) = self.resident_map_update.as_deref()
            && !matches!(map.completion, ResidentMapUpdateCompletion::InitConfigFd { generation, .. }
                if generation == target.generation)
        {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        self.config_fd_call_mut(target)?.system_limit = true;
        // Only this closed map purpose can be present. Its result was never
        // published to X0; authored arguments and detach roots remain in the
        // stateless holder until the ordinary exception terminal completes.
        // No configuration cache lock is held during recipe retirement.
        self.resident_map_update = None;
        Ok(())
    }

    /// Restart only pure destination planning after artifact import refusal.
    #[doc(hidden)]
    pub fn retry_init_config_fd_artifact(
        &mut self,
        target: PreparedResidentStatelessBifTarget,
    ) -> Result<(), ResidentStatelessBifFailure> {
        self.config_fd_call_mut(target)?.restart_artifact_plan()
    }

    /// Retain one imported launch value without compiling its source again.
    #[doc(hidden)]
    pub fn complete_init_config_fd_artifact(
        &mut self,
        target: PreparedResidentStatelessBifTarget,
        value: OwnedTerm,
    ) -> Result<(), ResidentStatelessBifFailure> {
        self.config_fd_call_mut(target)?.complete_artifact(value)
    }

    /// Restore the exact launch-map roles and plan after prepublication refusal.
    #[doc(hidden)]
    pub fn restore_init_config_fd_launch_map(
        &mut self,
        target: PreparedResidentStatelessBifTarget,
        plan: PreparedTermBuildPlan,
        values: Vec<OwnedTerm>,
    ) -> Result<(), ResidentStatelessBifFailure> {
        self.config_fd_call_mut(target)?
            .restore_launch_map(plan, values)
    }

    /// Retain the canonical launch-map result before caller publication.
    #[doc(hidden)]
    pub fn complete_init_config_fd_launch_map(
        &mut self,
        target: PreparedResidentStatelessBifTarget,
        map: OwnedTerm,
    ) -> Result<(), ResidentStatelessBifFailure> {
        self.config_fd_call_mut(target)?.complete_launch_map(map)
    }

    /// Charge actual configuration source work through the process cost policy.
    #[doc(hidden)]
    pub fn charge_init_config_fd_work(&mut self, work: usize) {
        self.charge_raw_reductions(u32::try_from(work).unwrap_or(u32::MAX));
    }

    /// Resolve one arbitrary key through the existing canonical map lookup.
    #[doc(hidden)]
    pub fn advance_init_config_fd_lookup(
        &mut self,
        target: PreparedResidentStatelessBifTarget,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(bool, usize), (ResidentStatelessBifFailure, usize)> {
        self.config_fd_call_mut(target)
            .map_err(|failure| (failure, 0))?
            .advance_lookup(lease)
    }

    /// Observe the immutable return source before any cache lock is acquired.
    #[doc(hidden)]
    pub fn init_config_fd_return_source(
        &mut self,
        target: PreparedResidentStatelessBifTarget,
    ) -> Result<OwnedTerm, ResidentStatelessBifFailure> {
        let call = self.config_fd_call_mut(target)?;
        if call.result.is_none() || call.set && !call.map_ready {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        Ok(if call.set {
            OwnedTerm::portable_atom(erly_symbols::Atom::known("ok"))
        } else {
            call.result
                .as_ref()
                .expect("the lookup retains its result")
                .clone()
        })
    }

    /// Publish the prepared terminal and canonical cache under one version credit.
    ///
    /// A stale snapshot publishes neither. Authored sources survive the retry.
    /// Displaced owners retire only after releasing the cache write lock.
    #[doc(hidden)]
    pub fn publish_init_config_fd(
        &mut self,
        target: PreparedResidentStatelessBifTarget,
        mut terminal: dreamvm_gc::ProcessBuiltTerm,
    ) -> Result<(bool, bool), ResidentStatelessBifFailure> {
        use selected_config_fd::ConfigFdCacheFailure as CacheFailure;
        let call = self.config_fd_call_mut(target)?;
        if call.detach.is_some() || call.result.is_none() || call.set && !call.map_ready {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        let init = Arc::clone(&call.init);
        let domain = call.domain.clone();
        let snapshot = call
            .snapshot
            .as_ref()
            .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
        let version = snapshot.version();
        let mutating = call.set || snapshot.is_launch();
        let map = if call.set {
            call.result.as_ref()
        } else {
            call.map.as_ref()
        }
        .ok_or(ResidentStatelessBifFailure::StaleRequest)?
        .clone();
        let literal_area_admissions = terminal.take_literal_area_admission_custody();
        let classify = |failure| match failure {
            CacheFailure::Capacity => ResidentStatelessBifFailure::HolderAllocation,
            CacheFailure::ForeignVm => ResidentStatelessBifFailure::ForeignOperand,
        };
        let mut cache = init
            .config_descriptors
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let displaced = match cache
            .publication_credit(version, &domain, mutating)
            .map_err(classify)?
        {
            Some(credit) => {
                // The exclusive process borrow preserves the validated holder
                // throughout credit, terminal assignment, and cache publication.
                let holder = self
                    .gates
                    .resident_stateless_bif_mut()
                    .as_mut()
                    .expect("the credited cache retains its caller");
                terminal.publish_into(&mut holder.result);
                holder.terminal = Some(ResidentStatelessBifTerminal::Return);
                Some(credit.publish(map))
            }
            None => None,
        };
        drop(cache);
        let Some(displaced) = displaced else {
            let snapshot = init
                .config_descriptors
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .snapshot(&domain)
                .map_err(classify)?;
            let call = self.config_fd_call_mut(target)?;
            call.snapshot = Some(snapshot);
            call.map = None;
            call.lookup = None;
            call.result = None;
            call.import = None;
            call.map_ready = false;
            call.map_install = None;
            self.resident_map_update = None;
            return Ok((false, false));
        };
        self.resident_map_update = None;
        let retirement_incident =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(displaced))).is_err();
        drop(literal_area_admissions);
        Ok((true, retirement_incident))
    }

    /// Reserve one configuration association in the existing map transaction.
    /// Imported roots have purpose roles, never fabricated opcode coordinates.
    #[doc(hidden)]
    pub fn prepare_init_config_fd_map(
        &mut self,
        target: PreparedResidentStatelessBifTarget,
    ) -> Result<MapUpdateSettlementRequest, MapUpdateSettlementFailure> {
        fn boxed<T, const N: usize>(
            values: [T; N],
        ) -> Result<Box<[T]>, MapUpdateSettlementFailure> {
            let mut retained = Vec::new();
            retained
                .try_reserve_exact(N)
                .map_err(|_| MapUpdateSettlementFailure::Allocation)?;
            if retained.capacity() != N {
                return Err(MapUpdateSettlementFailure::Allocation);
            }
            retained.extend(values);
            Ok(retained.into_boxed_slice())
        }
        let stateless = self
            .gates
            .resident_stateless_bif()
            .as_ref()
            .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
        let call = stateless
            .config_fd
            .as_ref()
            .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
        if stateless.generation != target.generation || stateless.terminal.is_some() || !call.set {
            return Err(MapUpdateSettlementFailure::StaleRequest);
        }
        if let Some(holder) = self.resident_map_update.as_deref() {
            if !matches!(holder.completion, ResidentMapUpdateCompletion::InitConfigFd { generation, .. } if generation == target.generation)
                || holder.resume_ip != self.ip
                || !holder.owner.same_dispatch_owner(&stateless.owner)
            {
                return Err(MapUpdateSettlementFailure::StaleRequest);
            }
            return Ok(MapUpdateSettlementRequest {
                generation: holder.generation,
                resume_ip: holder.resume_ip,
                live: holder.live,
                y_extent: holder.y_extent,
                owner: holder.owner.shared(),
                _thread_bound: core::marker::PhantomData,
            });
        }
        let map = call
            .map
            .as_ref()
            .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
        let sources = call
            .sources
            .as_ref()
            .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
        let value = sources
            .value
            .as_ref()
            .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
        let mut owned = Vec::new();
        owned
            .try_reserve_exact(3)
            .map_err(|_| MapUpdateSettlementFailure::Allocation)?;
        owned.extend([map.clone(), sources.key.clone(), value.clone()]);
        let plan = PreparedTermBuildPlan::build(3, |builder, roots| {
            let map = builder.existing(
                roots
                    .get(0)
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            )?;
            let key = builder.existing(
                roots
                    .get(1)
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            )?;
            let value = builder.existing(
                roots
                    .get(2)
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            )?;
            let triple = builder.tuple(&[map, key, value])?;
            builder.select_result(triple)
        })
        .map_err(|failure| match failure {
            RegionSetTermBuildRejection::Allocation | RegionSetTermBuildRejection::Capacity => {
                MapUpdateSettlementFailure::Allocation
            }
            _ => MapUpdateSettlementFailure::InvalidInstruction,
        })?;
        let owner = stateless.owner.shared();
        let resume_ip = stateless.resume_ip;
        let generation = self
            .next_map_update_generation
            .ok_or(MapUpdateSettlementFailure::Allocation)?;
        let prior = self
            .resident_process_word(Register::X(0))
            .map_err(|_| MapUpdateSettlementFailure::RootInventory)?;
        let roots = boxed([self.nil_word, self.nil_word, self.nil_word, prior])?;
        let pairs = boxed([(
            ResidentMapUpdateOperandLocus::Resident(1),
            ResidentMapUpdateOperandLocus::Resident(2),
        )])?;
        let pair_order = boxed([0usize])?;
        let pair_scratch = boxed([0usize])?;
        // The shared selected-group consumer publishes into pre-admitted
        // selection storage, just as it does for opcode-authored pairs.
        let mut selections = Vec::new();
        selections
            .try_reserve_exact(1)
            .map_err(|_| MapUpdateSettlementFailure::Allocation)?;
        if selections.capacity() != 1 {
            return Err(MapUpdateSettlementFailure::Allocation);
        }
        let dst = self
            .reserve_operand_destination(Register::X(0))
            .map_err(|_| MapUpdateSettlementFailure::Allocation)?;
        let holder_storage =
            try_map_holder_storage().map_err(|_| MapUpdateSettlementFailure::Allocation)?;
        self.resident_map_update = Some(ResidentMapUpdateOwner::from_reserved(
            holder_storage,
            ResidentMapUpdateHolder {
                completion: ResidentMapUpdateCompletion::InitConfigFd {
                    generation: target.generation,
                    imported: false,
                },
                generation,
                resume_ip,
                next_ip: resume_ip,
                bif_tail: false,
                owner: owner.shared(),
                operation: ResidentMapUpdateOperation::Assoc,
                fail: Label::NO_FAIL,
                fail_ip: None,
                destination: Register::X(0),
                dst,
                live: self.x_regs.len(),
                y_extent: self.y_top,
                source: ResidentMapUpdateOperandLocus::Resident(0),
                resolved_source_role: Some(0),
                pairs,
                resident_coordinates: Box::new([]),
                activated_values: Box::new([]),
                resolved_activated_roles: Box::new([]),
                destination_root_ordinal: 3,
                roots,
                semantic_roots: Vec::new(),
                semantic_root_prefix: 0,
                semantic_root_admission: None,
                result: self.nil_word,
                result_initialized: false,
                pair_order,
                pair_scratch,
                selections,
                direct_hamt_candidates: None,
                source_kind: None,
                candidate_semantics: PreparedMapUpdateCandidateSemanticWorkspace::new(),
                resident_candidate_root: None,
                flat_promotion_hashes: Vec::new(),
                flat_promotion_roles: Vec::new(),
                flat_promotion_order: Vec::new(),
                current_result_semantic_ordinal: None,
                pending_point: None,
                prepared_action: None,
                stage: ResidentMapUpdateStage::ClassifySource,
            },
        ));
        self.next_map_update_generation = generation
            .get()
            .checked_add(1)
            .and_then(core::num::NonZeroU64::new);
        self.config_fd_call_mut(target)
            .map_err(|_| MapUpdateSettlementFailure::StaleRequest)?
            .map_install = Some((owned, plan));
        Ok(MapUpdateSettlementRequest {
            generation,
            resume_ip,
            live: self.x_regs.len(),
            y_extent: self.y_top,
            owner,
            _thread_bound: core::marker::PhantomData,
        })
    }

    /// Withdraw the exact map-source roles once for destination installation.
    #[doc(hidden)]
    pub fn take_init_config_fd_map_source(
        &mut self,
        target: PreparedResidentStatelessBifTarget,
    ) -> Result<Option<(Vec<OwnedTerm>, PreparedTermBuildPlan)>, ResidentStatelessBifFailure> {
        Ok(self.config_fd_call_mut(target)?.map_install.take())
    }

    /// Restore a source-bearing map import receipt before publication.
    #[doc(hidden)]
    pub fn restore_init_config_fd_map_source(
        &mut self,
        target: PreparedResidentStatelessBifTarget,
        owned: Vec<OwnedTerm>,
        plan: PreparedTermBuildPlan,
    ) -> Result<(), ResidentStatelessBifFailure> {
        let call = self.config_fd_call_mut(target)?;
        if call.map_install.is_some() {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        call.map_install = Some((owned, plan));
        Ok(())
    }

    /// Install only a scope-validated built triple into its inventoried roles.
    #[doc(hidden)]
    pub fn install_init_config_fd_map_source(
        &mut self,
        target: PreparedResidentStatelessBifTarget,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        built: dreamvm_gc::ProcessBuiltTerm,
    ) -> Result<(), ResidentStatelessBifFailure> {
        let holder = self
            .resident_map_update
            .as_deref_mut()
            .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
        if holder.completion
            != (ResidentMapUpdateCompletion::InitConfigFd {
                generation: target.generation,
                imported: false,
            })
            || holder.stage != ResidentMapUpdateStage::ClassifySource
            || holder.roots.len() != 4
        {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        let _literal_area_admissions = scope
            .unpack_built_tuple_into_slice(built, &mut holder.roots[..3])
            .map_err(|_| ResidentStatelessBifFailure::Dispatch)?;
        holder.completion = ResidentMapUpdateCompletion::InitConfigFd {
            generation: target.generation,
            imported: true,
        };
        Ok(())
    }
}
