//! Process apply scopes.

use crate::process_kernel::*;

impl ProcessKernel {
    /// Keep a failed pre-seating apply's producer through original-owner exit.
    /// Dropping its transport would leave cancellation armed and could turn
    /// an orderly deferred terminal into an untrappable kill.
    #[cfg(feature = "beam")]
    pub(crate) fn select_process_apply_admission_incident(
        &mut self,
        pid: &DreamPid,
        ack: dreamvm_node_substrate::ProcessApplyAck,
        incident: Option<crate::host_attachment::HostPanic>,
    ) -> Result<ResidentTerminalStart, ResidentTerminalPrepareError> {
        // This guard outlives any loan below. When the original hook has
        // already run, or the resident has gone, Closed settles directly.
        let mut ack = TerminalApplyAckRetirement(Some(ack));
        let contained = incident.is_some();
        let mut terminal = self.select_resident_exit_with_mode(
            pid,
            ExitReason::SystemLimit,
            ResidentExitMode::Ordinary,
            incident,
            None,
        )?;
        match &mut terminal {
            ResidentTerminalStart::Ready(selected) => {
                selected.prepared.absorb_holder_drop_panic |= contained;
                assert!(selected.prepared.cleanup.native_apply_ack.is_none());
                selected.prepared.cleanup.native_apply_ack = ack.0.take();
            }
            ResidentTerminalStart::Prepared(prepared) => {
                prepared.prepared.absorb_holder_drop_panic |= contained;
            }
            ResidentTerminalStart::Missing => {}
            ResidentTerminalStart::Deferred => {
                if let Some(mut lease) = self
                    .residents
                    .lease_pid(pid)
                    .map_err(ResidentTerminalPrepareError::Resident)?
                {
                    match lease.body_mut().pending_owner_exit.as_mut() {
                        Some(PendingSelectedResidentTerminal::Admission(admission)) => {
                            admission.containment |= contained;
                            admission.install_apply_ack(ack.0.take().expect("original producer"));
                        }
                        Some(PendingSelectedResidentTerminal::Prepare {
                            prepared,
                            containment,
                            ..
                        }) => {
                            prepared.absorb_holder_drop_panic |= contained;
                            *containment |= contained;
                            assert!(prepared.cleanup.native_apply_ack.is_none());
                            prepared.cleanup.native_apply_ack = ack.0.take();
                        }
                        Some(PendingSelectedResidentTerminal::LivePanic { prepared, .. }) => {
                            prepared.absorb_holder_drop_panic |= contained;
                            assert!(prepared.cleanup.native_apply_ack.is_none());
                            prepared.cleanup.native_apply_ack = ack.0.take();
                        }
                        Some(PendingSelectedResidentTerminal::DeferredOverride { .. })
                        | Some(PendingSelectedResidentTerminal::PreparedContainment { .. }) => {}
                        None => {
                            assert!(
                                !lease.process().has_pending_owner_exit_reason(),
                                "an unnotified retained terminal reason owns its paired pending purpose"
                            );
                        }
                    }
                    lease.finish_parked();
                }
            }
        }
        Ok(terminal)
    }

    #[cfg(feature = "beam")]
    pub(crate) fn begin_process_apply(&mut self, pid: &DreamPid, generation: u64) -> bool {
        if let Some(directory_generation) =
            self.state.pid_directory_handle().directory_generation(pid)
        {
            self.release_runtime_host_gate_for_effect(pid, directory_generation);
        }
        self.host_attachments.begin_process_apply(pid, generation)
    }

    /// Borrow the actual original execution home for one unpublished apply bank.
    #[cfg(feature = "beam")]
    fn with_process_apply_scope(
        &mut self,
        pid: &DreamPid,
        action: impl FnOnce(
            &mut dreamvm_gc::ProcessTermScope<'_>,
            &dreamvm_term::SchedulerTermLease,
            RootScope<'_>,
            RootCountPlan,
        ) -> Result<
            (
                dreamvm_interp::ProcessImpl,
                dreamvm_gc::ProcessLiteralAreaAdmissionCustody,
            ),
            ProcessApplyAdmissionFailure,
        >,
    ) -> Result<
        (
            dreamvm_interp::ProcessImpl,
            dreamvm_gc::ProcessLiteralAreaAdmissionCustody,
        ),
        ProcessApplyAdmissionFailure,
    > {
        if let Some(generation) = self.state.pid_directory_handle().directory_generation(pid) {
            self.release_runtime_host_gate_for_effect(pid, generation);
        }
        if let Some((directory, key)) = self.host_attachments.active_identity(pid) {
            let (state, residents, native_owner) = self
                .split_rust_host_gc_owner(pid, directory, RustHostEffectPurpose::Live)
                .map_err(|_| ProcessApplyAdmissionFailure::Closed)?;
            let Some(mut lease) = residents
                .lease_pid(pid)
                .map_err(|_| ProcessApplyAdmissionFailure::Closed)?
            else {
                return Err(ProcessApplyAdmissionFailure::Closed);
            };
            let term_lease = state.term_domain_lease();
            let result = lease
                .with_rust_host_gc_scope(key, |process, mut heap, mut store| {
                    process
                        .prepare_native_process_dictionary()
                        .map_err(|_| ProcessApplyAdmissionFailure::Resources)?;
                    let plan = RootCountPlan::rust_host(process);
                    let roots = RootScope::split_rust_host(
                        process,
                        RustHostResidentRootAuthorities {
                            state: state.gc_root_authorities(),
                            store: store.reborrow(),
                        },
                        native_owner.reborrow(),
                    );
                    action(&mut heap, term_lease, roots, plan)
                })
                .map_err(|_| ProcessApplyAdmissionFailure::Closed)?;
            lease.finish_parked();
            result
        } else {
            let (state, residents, absence) = self
                .split_resident_gc_owner(pid)
                .map_err(|_| ProcessApplyAdmissionFailure::Closed)?;
            let Some(mut lease) = residents
                .lease_pid(pid)
                .map_err(|_| ProcessApplyAdmissionFailure::Closed)?
            else {
                return Err(ProcessApplyAdmissionFailure::Closed);
            };
            let term_lease = state.term_domain_lease();
            let result = lease
                .with_active_beam(|scope| {
                    let (task, mut heap, store, mut resident) = scope.into_parts();
                    let fiber = resident.process().flags.is_fiber
                        && resident.process().pending_trap.is_some()
                        && task.process_apply_parent.is_none();
                    let callback = !resident.process().flags.is_fiber
                        && resident.process().pending_trap.is_none()
                        && (task.interp.has_parked_direct_process_bif_trap()
                            || task.has_pending_native_crash_report());
                    if !fiber && !callback {
                        return Err(ProcessApplyAdmissionFailure::Closed);
                    }
                    let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
                    let plan = RootCountPlan::running(
                        resident.process(),
                        &task.interp,
                        x_extent,
                        y_extent,
                        task.parked_apply_task(),
                    );
                    let mut task_roots = task.split_gc_roots();
                    let roots = RootScope::split_running(
                        resident.process_mut(),
                        &mut task_roots,
                        TaskNativeOwnerAuthority { absence },
                        x_extent,
                        y_extent,
                        BeamResidentRootAuthorities {
                            state: state.gc_root_authorities(),
                            store,
                        },
                    );
                    action(&mut heap, term_lease, roots, plan)
                })
                .map_err(|_| ProcessApplyAdmissionFailure::Closed)?;
            lease.finish_parked();
            result
        }
    }

    #[cfg(feature = "beam")]
    pub(crate) fn prepare_process_apply_interp(
        &mut self,
        pid: &DreamPid,
        arguments: Vec<OwnedTerm>,
    ) -> Result<
        (
            dreamvm_interp::ProcessImpl,
            dreamvm_gc::ProcessLiteralAreaAdmissionCustody,
        ),
        ProcessApplyAdmissionFailure,
    > {
        use dreamvm_gc::ProcessRegionOwnedTermImportBatchInstallPreparationFailure as ImportFailure;
        use dreamvm_interp::ProcessImpl;
        use dreamvm_term::OwnedTermImportBatchPreparationRejection as OwnedFailure;
        use dreamvm_term::RegionSetFragmentInstallRejection as InstallFailure;
        let atoms = Arc::clone(&self.atom_table);
        let argument_count = arguments.len();
        self.with_process_apply_scope(pid, |heap_scope, term_lease, roots, plan| {
            let mut literal_area_admissions =
                dreamvm_gc::ProcessLiteralAreaAdmissionCustody::default();
            let mut interp = ProcessImpl::prepare_selected_spawn_in_term_scope(
                pid.clone(),
                heap_scope,
                argument_count,
            )
            .ok_or(ProcessApplyAdmissionFailure::Resources)?;
            if argument_count != 0 {
                let mut retained_zero_roots = None;
                let mut arguments = Some(arguments);
                interp
                    .with_selected_spawn_argument_slots(argument_count, |outputs| {
                        let installer = heap_scope
                            .prepare_guarded_owned_term_import_batch_install(
                                term_lease,
                                &mut arguments,
                                |atom: erly_symbols::Atom| atoms.intern(atom.as_str()),
                                outputs,
                                |admission| {
                                    let inventory = crate::root_inventory::RootInventory::admit(
                                        roots, plan, admission,
                                    )?;
                                    let (roots, zero_roots) =
                                        inventory.into_process_region_install_parts();
                                    retained_zero_roots = Some(zero_roots);
                                    Ok::<_, crate::root_inventory::RootInventoryAdmissionError>(
                                        roots,
                                    )
                                },
                            )
                            .map_err(|failure| match failure {
                                ImportFailure::Inventory(
                                    crate::root_inventory::RootInventoryAdmissionError::Allocation,
                                )
                                | ImportFailure::RootScratchAllocationFailure
                                | ImportFailure::EncodeFenced
                                | ImportFailure::OwnedTerm(OwnedFailure::Storage) => {
                                    ProcessApplyAdmissionFailure::Resources
                                }
                                ImportFailure::Inventory(
                                    crate::root_inventory::RootInventoryAdmissionError::Region {
                                        ..
                                    }
                                    | crate::root_inventory::RootInventoryAdmissionError::Inventory(
                                        _,
                                    ),
                                )
                                | ImportFailure::TermDomain(_)
                                | ImportFailure::OutputArity { .. } => {
                                    ProcessApplyAdmissionFailure::Incident(None)
                                }
                                ImportFailure::OwnedTerm(_) => {
                                    ProcessApplyAdmissionFailure::Arguments
                                }
                            })?;
                        let commit = installer.install_import_batch().map_err(|failure| {
                            if failure.retirement_incident {
                                ProcessApplyAdmissionFailure::Incident(None)
                            } else {
                                match failure.rejection {
                                    InstallFailure::Capacity
                                    | InstallFailure::YoungBinaryVHeapAccountingOverflow
                                    | InstallFailure::AllocationFailure => {
                                        ProcessApplyAdmissionFailure::Resources
                                    }
                                    InstallFailure::OwnerStorageInvariant
                                    | InstallFailure::PreparationPanicked
                                    | InstallFailure::TermDomain(_)
                                    | InstallFailure::Root { .. }
                                    | InstallFailure::ExportedRootCountMismatch { .. } => {
                                        ProcessApplyAdmissionFailure::Incident(None)
                                    }
                                    InstallFailure::DestinationVmMismatch
                                    | InstallFailure::SourceVmMismatch
                                    | InstallFailure::InvalidSource => {
                                        ProcessApplyAdmissionFailure::Arguments
                                    }
                                }
                            }
                        })?;
                        literal_area_admissions =
                            dreamvm_gc::ProcessLiteralAreaAdmissionCustody::from_owned(
                                commit.literal_area_admissions,
                            );
                        drop(retained_zero_roots);
                        if commit.retirement_incident {
                            return Err(ProcessApplyAdmissionFailure::Incident(None));
                        }
                        Ok(())
                    })
                    .ok_or(ProcessApplyAdmissionFailure::Incident(None))??;
            }
            Ok((interp, literal_area_admissions))
        })
    }

    /// Admit one complete encoded MFA argument list into the original heap.
    #[cfg(feature = "beam")]
    pub(crate) fn prepare_process_encoded_apply_interp(
        &mut self,
        pid: &DreamPid,
        arity: usize,
        source: dreamvm_nif::EncodeSource,
        bridge: Option<(erly_symbols::Atom, erly_symbols::Atom)>,
    ) -> Result<
        (
            dreamvm_interp::ProcessImpl,
            dreamvm_gc::ProcessLiteralAreaAdmissionCustody,
        ),
        ProcessApplyAdmissionFailure,
    > {
        use ProcessApplyAdmissionFailure as Failure;
        use dreamvm_nif::EncodeRejection as EncodeFailure;

        // Borrow the source through encoding, keeping its destructor separate
        // from every formed owner and from the original resident lease.
        let encoding = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            source.prepare_in(self.state.identity_domain())
        }));
        let mut incident = None;
        let (owned, recipe, rejection) = match encoding {
            Ok(Ok(recipe)) => {
                let (owned, recipe) = recipe.into_parts();
                (Some(owned), Some(recipe), None)
            }
            Ok(Err(failure)) => {
                let (owned, rejection, panic) = failure.into_parts();
                incident = panic;
                let rejection = rejection.map(|rejection| match rejection {
                    EncodeFailure::Storage
                    | EncodeFailure::Plan(
                        dreamvm_term::RegionSetTermBuildRejection::Allocation
                        | dreamvm_term::RegionSetTermBuildRejection::Capacity,
                    ) => Failure::Resources,
                    _ => Failure::Arguments,
                });
                (Some(owned), None, rejection)
            }
            Err(panic) => {
                incident = Some(panic);
                (None, None, None)
            }
        };
        retain_first_panic(
            retire_selected_send_values(source).map_or(Ok(()), Err),
            &mut incident,
        );
        if incident.is_none() && rejection.is_none() {
            return self.prepare_process_recipe_apply_interp(pid, arity, owned, recipe, bridge);
        }
        retain_first_panic(
            retire_selected_send_values(owned).map_or(Ok(()), Err),
            &mut incident,
        );
        retain_first_panic(
            retire_selected_send_values(recipe).map_or(Ok(()), Err),
            &mut incident,
        );
        Err(match incident {
            Some(incident) => Failure::Incident(Some(incident)),
            None => rejection.expect("failed encoding retains its typed rejection"),
        })
    }

    /// Restore caller-sealed inert arguments into the original heap installer.
    #[cfg(feature = "beam")]
    pub(crate) fn prepare_process_prepared_apply_interp(
        &mut self,
        pid: &DreamPid,
        arity: usize,
        recipe: dreamvm_nif::EncodeRecipeTransfer,
        bridge: Option<(erly_symbols::Atom, erly_symbols::Atom)>,
    ) -> Result<
        (
            dreamvm_interp::ProcessImpl,
            dreamvm_gc::ProcessLiteralAreaAdmissionCustody,
        ),
        ProcessApplyAdmissionFailure,
    > {
        let (owned, recipe) = recipe.restore().into_parts();
        self.prepare_process_recipe_apply_interp(pid, arity, Some(owned), Some(recipe), bridge)
    }

    #[cfg(feature = "beam")]
    fn prepare_process_recipe_apply_interp(
        &mut self,
        pid: &DreamPid,
        arity: usize,
        mut owned: Option<Vec<dreamvm_term::OwnedTerm>>,
        mut recipe: Option<dreamvm_term::PreparedTermBuildPlan>,
        bridge: Option<(erly_symbols::Atom, erly_symbols::Atom)>,
    ) -> Result<
        (
            dreamvm_interp::ProcessImpl,
            dreamvm_gc::ProcessLiteralAreaAdmissionCustody,
        ),
        ProcessApplyAdmissionFailure,
    > {
        use ProcessApplyAdmissionFailure as Failure;
        use dreamvm_gc::ProcessRegionOwnedTermTermBuildPreparationFailure as PreparationFailure;
        use dreamvm_term::{
            OwnedTermImportBatchPreparationRejection as OwnedFailure,
            OwnedTermTermBuildPreparationRejection as BuildFailure,
            RegionSetFragmentInstallRejection as InstallFailure,
            RegionSetResidentListCell as ListCell,
            TermBuildPlanPreparationRejection as PlanFailure,
        };

        let mut incident = None;
        let transaction = {
            let atoms = Arc::clone(&self.atom_table);
            let prefix = bridge
                .map(|(module, function)| {
                    Ok::<_, Failure>((
                        atoms
                            .intern(module.as_str())
                            .map_err(|_| Failure::Resources)?,
                        atoms
                            .intern(function.as_str())
                            .map_err(|_| Failure::Resources)?,
                    ))
                })
                .transpose();
            match prefix {
                Err(failure) => Err(failure),
                Ok(prefix) => {
                    self.with_process_apply_scope(pid, |scope, term_lease, roots, plan| {
                        let mut literal_area_admissions =
                            dreamvm_gc::ProcessLiteralAreaAdmissionCustody::default();
                        let output_count = if prefix.is_some() { 3 } else { arity };
                        let mut interp =
                            dreamvm_interp::ProcessImpl::prepare_selected_spawn_in_term_scope(
                                pid.clone(),
                                scope,
                                output_count,
                            )
                            .ok_or(Failure::Resources)?;
                        let mut zero_roots = None;
                        let installer = scope
                            .prepare_guarded_owned_term_term_build(
                                term_lease,
                                &mut owned,
                                &mut recipe,
                                |atom: erly_symbols::Atom| atoms.intern(atom.as_str()),
                                |admission| {
                                    let inventory = crate::root_inventory::RootInventory::admit(
                                        roots, plan, admission,
                                    )?;
                                    let (roots, zero) =
                                        inventory.into_process_region_install_parts();
                                    zero_roots = Some(zero);
                                    Ok::<_, crate::root_inventory::RootInventoryAdmissionError>(
                                        roots,
                                    )
                                },
                            )
                            .map_err(|failure| match failure {
                                PreparationFailure::Inventory(
                                    crate::root_inventory::RootInventoryAdmissionError::Allocation,
                                )
                                | PreparationFailure::RootScratchAllocationFailure
                                | PreparationFailure::Build(BuildFailure::OwnedTerm(
                                    OwnedFailure::Storage,
                                ))
                                | PreparationFailure::Build(BuildFailure::Plan(
                                    PlanFailure::Allocation,
                                )) => Failure::Resources,
                                PreparationFailure::Build(BuildFailure::OwnedTerm(_)) => {
                                    Failure::Arguments
                                }
                                _ => Failure::Incident(None),
                            })?;
                        let commit = match installer.install_retaining_recipe() {
                            Ok((commit, source_owned, source_recipe)) => {
                                owned = Some(source_owned);
                                recipe = Some(source_recipe);
                                commit
                            }
                            Err(failure) => {
                                owned = Some(failure.owned);
                                recipe = Some(failure.plan);
                                return Err(if failure.failure.retirement_incident {
                                    Failure::Incident(None)
                                } else {
                                    match failure.failure.rejection {
                                        InstallFailure::Capacity
                                        | InstallFailure::YoungBinaryVHeapAccountingOverflow
                                        | InstallFailure::AllocationFailure => Failure::Resources,
                                        InstallFailure::DestinationVmMismatch
                                        | InstallFailure::SourceVmMismatch
                                        | InstallFailure::InvalidSource => Failure::Arguments,
                                        _ => Failure::Incident(None),
                                    }
                                });
                            }
                        };
                        let (mut built, _, _, retirement_incident) = commit.into_parts();
                        if retirement_incident {
                            return Err(Failure::Incident(None));
                        }
                        literal_area_admissions = built.take_literal_area_admission_custody();
                        let mut list = scope.nil();
                        built.publish_into(&mut list);
                        interp
                            .with_selected_spawn_argument_slots(output_count, |outputs| {
                                let mut tail = list;
                                let mut head = scope.nil();
                                {
                                    let mut argument_slots = outputs.iter_mut();
                                    for _ in 0..arity {
                                        if scope
                                            .project_list_cell_into(&mut tail, &mut head)
                                            .map_err(|_| Failure::Incident(None))?
                                            != ListCell::Cons
                                        {
                                            return Err(Failure::Arguments);
                                        }
                                        if prefix.is_none() {
                                            *argument_slots
                                                .next()
                                                .expect("admitted argument extent") = head;
                                        }
                                    }
                                }
                                if scope
                                    .project_list_cell_into(&mut tail, &mut head)
                                    .map_err(|_| Failure::Incident(None))?
                                    != ListCell::Nil
                                {
                                    return Err(Failure::Arguments);
                                }
                                if let Some((module, function)) = &prefix {
                                    outputs[0] =
                                        scope.atom(module).map_err(|_| Failure::Incident(None))?;
                                    outputs[1] = scope
                                        .atom(function)
                                        .map_err(|_| Failure::Incident(None))?;
                                    outputs[2] = list;
                                }
                                Ok(())
                            })
                            .ok_or(Failure::Incident(None))??;
                        drop(zero_roots);
                        Ok((interp, literal_area_admissions))
                    })
                }
            }
        };
        let transaction = match transaction {
            Err(Failure::Incident(panic)) => {
                retain_first_panic(panic.map_or(Ok(()), Err), &mut incident);
                Err(Failure::Incident(None))
            }
            result => result,
        };
        retain_first_panic(
            retire_selected_send_values(owned).map_or(Ok(()), Err),
            &mut incident,
        );
        retain_first_panic(
            retire_selected_send_values(recipe).map_or(Ok(()), Err),
            &mut incident,
        );
        if let Some(incident) = incident {
            Err(Failure::Incident(Some(incident)))
        } else {
            transaction
        }
    }

    #[cfg(feature = "beam")]
    pub(crate) fn prepare_process_bridge_apply_interp(
        &mut self,
        pid: &DreamPid,
        target: dreamvm_messaging::ProcessApplyTarget,
        arguments: Vec<OwnedTerm>,
    ) -> Result<
        (
            dreamvm_interp::ProcessImpl,
            dreamvm_gc::ProcessLiteralAreaAdmissionCustody,
        ),
        ProcessApplyAdmissionFailure,
    > {
        use dreamvm_gc::ProcessRegionOwnedTermTermBuildPreparationFailure as PreparationFailure;
        use dreamvm_term::{
            OwnedTermImportBatchPreparationRejection as OwnedFailure,
            OwnedTermTermBuildPreparationRejection as BuildFailure,
            RegionSetFragmentInstallRejection as InstallFailure,
            TermBuildPlanPreparationRejection as PlanFailure,
        };
        let mut owned = Some(arguments);
        let prefix_count = match &target {
            dreamvm_messaging::ProcessApplyTarget::Mfa { .. } => 2,
            dreamvm_messaging::ProcessApplyTarget::Fun(_) => 1,
        };
        let entry_arity = prefix_count + 1;
        let mut target = Some(target);
        let mut recipe = None;
        let transaction = (|| {
            let arguments = owned
                .as_mut()
                .expect("original bridge argument source remains owned");
            let role_count = arguments
                .len()
                .checked_add(prefix_count)
                .ok_or(ProcessApplyAdmissionFailure::Resources)?;
            arguments
                .try_reserve(prefix_count)
                .map_err(|_| ProcessApplyAdmissionFailure::Resources)?;
            match target.take().expect("original bridge target remains owned") {
                dreamvm_messaging::ProcessApplyTarget::Mfa { module, function } => {
                    arguments.insert(0, OwnedTerm::portable_atom(function));
                    arguments.insert(0, OwnedTerm::portable_atom(module));
                }
                dreamvm_messaging::ProcessApplyTarget::Fun(fun) => arguments.insert(0, fun),
            }
            recipe = Some(
                PreparedTermBuildPlan::build(role_count, |builder, roots| {
                    let first =
                        builder.existing(roots.first().ok_or(
                            dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm,
                        )?)?;
                    let mut list = builder.nil()?;
                    for ordinal in (prefix_count..role_count).rev() {
                        let argument = builder.existing(roots.get(ordinal).ok_or(
                            dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm,
                        )?)?;
                        list = builder.cons(argument, list)?;
                    }
                    let entry_inputs = if prefix_count == 2 {
                        let function = builder.existing(roots.get(1).ok_or(
                            dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm,
                        )?)?;
                        builder.tuple(&[first, function, list])?
                    } else {
                        builder.tuple(&[first, list])?
                    };
                    builder.select_result(entry_inputs)
                })
                .map_err(|failure| match failure {
                    dreamvm_term::RegionSetTermBuildRejection::Allocation
                    | dreamvm_term::RegionSetTermBuildRejection::Capacity => {
                        ProcessApplyAdmissionFailure::Resources
                    }
                    _ => ProcessApplyAdmissionFailure::Incident(None),
                })?,
            );
            let atoms = Arc::clone(&self.atom_table);
            self.with_process_apply_scope(pid, |scope, term_lease, roots, plan| {
                let mut literal_area_admissions =
                    dreamvm_gc::ProcessLiteralAreaAdmissionCustody::default();
                let mut interp = dreamvm_interp::ProcessImpl::prepare_selected_spawn_in_term_scope(
                    pid.clone(),
                    scope,
                    entry_arity,
                )
                .ok_or(ProcessApplyAdmissionFailure::Resources)?;
                let mut zero_roots = None;
                let installer =
                    scope
                        .prepare_guarded_owned_term_term_build(
                            term_lease,
                            &mut owned,
                            &mut recipe,
                            |atom: erly_symbols::Atom| atoms.intern(atom.as_str()),
                            |admission| {
                                let inventory = crate::root_inventory::RootInventory::admit(
                                    roots, plan, admission,
                                )?;
                                let (roots, zero) = inventory.into_process_region_install_parts();
                                zero_roots = Some(zero);
                                Ok::<_, crate::root_inventory::RootInventoryAdmissionError>(roots)
                            },
                        )
                        .map_err(|failure| match failure {
                            PreparationFailure::Inventory(
                                crate::root_inventory::RootInventoryAdmissionError::Allocation,
                            )
                            | PreparationFailure::RootScratchAllocationFailure
                            | PreparationFailure::Build(BuildFailure::OwnedTerm(
                                OwnedFailure::Storage,
                            ))
                            | PreparationFailure::Build(BuildFailure::Plan(
                                PlanFailure::Allocation,
                            )) => ProcessApplyAdmissionFailure::Resources,
                            PreparationFailure::Build(BuildFailure::OwnedTerm(_)) => {
                                ProcessApplyAdmissionFailure::Arguments
                            }
                            _ => ProcessApplyAdmissionFailure::Incident(None),
                        })?;
                let commit = match installer.install_retaining_recipe() {
                    Ok((commit, source_owned, source_recipe)) => {
                        owned = Some(source_owned);
                        recipe = Some(source_recipe);
                        commit
                    }
                    Err(failure) => {
                        owned = Some(failure.owned);
                        recipe = Some(failure.plan);
                        return Err(if failure.failure.retirement_incident {
                            ProcessApplyAdmissionFailure::Incident(None)
                        } else {
                            match failure.failure.rejection {
                                InstallFailure::Capacity
                                | InstallFailure::YoungBinaryVHeapAccountingOverflow
                                | InstallFailure::AllocationFailure => {
                                    ProcessApplyAdmissionFailure::Resources
                                }
                                InstallFailure::DestinationVmMismatch
                                | InstallFailure::SourceVmMismatch
                                | InstallFailure::InvalidSource => {
                                    ProcessApplyAdmissionFailure::Arguments
                                }
                                _ => ProcessApplyAdmissionFailure::Incident(None),
                            }
                        });
                    }
                };
                let (mut built, _, _, incident) = commit.into_parts();
                if incident {
                    return Err(ProcessApplyAdmissionFailure::Incident(None));
                }
                literal_area_admissions = built.take_literal_area_admission_custody();
                let mut entry_inputs = scope.nil();
                built.publish_into(&mut entry_inputs);
                interp
                    .with_selected_spawn_argument_slots(entry_arity, |outputs| {
                        for (ordinal, output) in outputs.iter_mut().enumerate() {
                            if !scope
                                .project_tuple_element_into(entry_inputs, ordinal, output)
                                .map_err(|_| ProcessApplyAdmissionFailure::Incident(None))?
                            {
                                return Err(ProcessApplyAdmissionFailure::Incident(None));
                            }
                        }
                        Ok(())
                    })
                    .ok_or(ProcessApplyAdmissionFailure::Incident(None))??;
                drop(zero_roots);
                Ok((interp, literal_area_admissions))
            })
        })();
        let recipe_incident = retire_selected_device_apply_attempt(&mut owned, &mut recipe);
        let target_incident = retire_selected_send_values(target);
        if let Some(incident) = target_incident {
            return Err(ProcessApplyAdmissionFailure::Incident(Some(incident)));
        }
        if recipe_incident {
            return Err(ProcessApplyAdmissionFailure::Incident(None));
        }
        transaction
    }

    #[cfg(feature = "beam")]
    pub(crate) fn enter_callback_apply(
        &mut self,
        pid: &DreamPid,
        task: crate::Task,
        resume: dreamvm_process::SelectedProcessApplyContinuation,
    ) -> Result<
        (),
        (
            dreamvm_messaging::ProcessApplyError,
            dreamvm_process::SelectedProcessApplyContinuation,
        ),
    > {
        match self.enter_process_apply_child(
            pid,
            task,
            crate::task::ProcessApplyResume::Native(resume),
        ) {
            Ok(()) => Ok(()),
            Err((error, crate::task::ProcessApplyResume::Native(resume))) => Err((error, resume)),
            Err(_) => unreachable!("native entry retains native continuation"),
        }
    }

    #[cfg(feature = "beam")]
    pub(crate) fn enter_process_apply_child(
        &mut self,
        pid: &DreamPid,
        task: crate::Task,
        resume: crate::task::ProcessApplyResume,
    ) -> Result<
        (),
        (
            dreamvm_messaging::ProcessApplyError,
            crate::task::ProcessApplyResume,
        ),
    > {
        use dreamvm_messaging::ProcessApplyError;
        let mut task_storage = Vec::new();
        let mut parent_storage = Vec::new();
        if task_storage.try_reserve_exact(1).is_err()
            || parent_storage.try_reserve_exact(1).is_err()
            || task_storage.capacity() != 1
            || parent_storage.capacity() != 1
        {
            return Err((ProcessApplyError::Resources, resume));
        }
        let Ok(Some(mut lease)) = self.residents.lease_pid(pid) else {
            return Err((ProcessApplyError::Closed, resume));
        };
        let eligible = !lease.process().flags.is_fiber
            && lease.process().pending_trap.is_none()
            && lease
                .with_active_beam(|scope| {
                    let (caller, _, _, _) = scope.into_parts();
                    match &resume {
                        crate::task::ProcessApplyResume::Native(_) => {
                            caller.interp.has_parked_direct_process_bif_trap()
                        }
                        crate::task::ProcessApplyResume::DiagnosticQuery => {
                            caller.has_pending_native_crash_report()
                        }
                    }
                })
                .unwrap_or(false);
        if !eligible {
            lease.finish_parked();
            return Err((ProcessApplyError::Closed, resume));
        }
        lease.enter_callback_apply(task, task_storage, parent_storage, resume);
        assert!(lease.finish_queued(false));
        Ok(())
    }

    /// Invoke an owned native continuation only after original task restoration.
    #[cfg(feature = "beam")]
    pub(crate) fn finish_process_callback_apply(
        &mut self,
        pid: &DreamPid,
        result: dreamvm_messaging::ProcessApplyResult,
        resume: dreamvm_process::SelectedProcessApplyContinuation,
    ) {
        let recipe = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| resume(result)))
        {
            Ok(recipe) => recipe,
            Err(incident) => {
                let selected = self
                    .select_resident_exit_with_mode(
                        pid,
                        ExitReason::SystemLimit,
                        ResidentExitMode::Ordinary,
                        Some(incident),
                        None,
                    )
                    .expect("an original native callback retains its terminal owner");
                match selected {
                    ResidentTerminalStart::Ready(selected) => {
                        self.finish_selected_resident_terminal(selected)
                    }
                    ResidentTerminalStart::Prepared(prepared) => {
                        self.finish_prepared_selected_resident_terminal(prepared)
                    }
                    ResidentTerminalStart::Missing | ResidentTerminalStart::Deferred => {}
                }
                return;
            }
        };
        let future: dreamvm_error::TrapFuture =
            Box::pin(async move { dreamvm_error::TrapCompletion::Resume(recipe) });
        let installed = {
            let mut context = ResidentCallbackContext {
                state: &mut self.state,
                residents: ResidentAccess::Unleased(&mut self.residents),
                current_disposition: Cell::new(CurrentLeaseDisposition::Restore),
                pending_selected_timer_delivery: None,
            };
            context.install_pending_direct_process_bif_trap(pid, future)
        };
        if let Err(future) = installed {
            let mut future = Some(future);
            if let Ok(Some(mut lease)) = self.residents.lease_pid(pid) {
                let installed = lease
                    .with_active_beam(|scope| {
                        let (task, _, _, _) = scope.into_parts();
                        if !task.interp.has_parked_direct_process_bif_trap() {
                            return false;
                        }
                        assert!(task.pending_resident_materialization.is_none());
                        task.pending_resident_materialization.set(Some(
                            crate::task::PendingResidentMaterialization::CallbackResume(
                                future.take().expect("one completed callback recipe"),
                            ),
                        ));
                        true
                    })
                    .unwrap_or(false);
                if installed {
                    lease.process_mut().status = ProcessStatus::Runnable;
                    assert!(lease.finish_queued(false));
                } else {
                    lease.finish_parked();
                }
            }
            if let Some(incident) = retire_selected_send_values(future) {
                crate::host_attachment::retire_panic_contained(incident);
            }
        }
    }

    #[cfg(feature = "beam")]
    pub(crate) fn enter_rust_apply(
        &mut self,
        pid: &DreamPid,
        mut task: crate::Task,
        generation: u64,
        caught: bool,
        ack: dreamvm_node_substrate::ProcessApplyAck,
    ) -> Result<(), ()> {
        let mut task_storage = Vec::new();
        let mut parent_storage = Vec::new();
        if task_storage.try_reserve_exact(1).is_err()
            || parent_storage.try_reserve_exact(1).is_err()
            || task_storage.capacity() != 1
            || parent_storage.capacity() != 1
        {
            ack.complete(Err(dreamvm_node_substrate::ProcessApplyError::Resources));
            return Err(());
        }
        let Some((_, key)) = self.host_attachments.active_identity(pid) else {
            ack.complete(Err(dreamvm_node_substrate::ProcessApplyError::Closed));
            return Err(());
        };
        let Ok(Some(mut lease)) = self.residents.lease_pid(pid) else {
            ack.complete(Err(dreamvm_node_substrate::ProcessApplyError::Resources));
            return Err(());
        };
        let Some(home) = self.host_attachments.park_for_apply(pid, key) else {
            lease.finish_parked();
            ack.complete(Err(dreamvm_node_substrate::ProcessApplyError::Resources));
            return Err(());
        };
        task.interp.install_process_dictionary_for_home(
            lease.process_mut().take_native_process_dictionary(),
        );
        parent_storage.push(crate::task::ProcessApplyParent {
            home: crate::task::ProcessApplyHome::Rust {
                home,
                generation,
                ack,
            },
            caught,
            result: None,
        });
        let boxed_parent: Box<[crate::task::ProcessApplyParent; 1]> = parent_storage
            .into_boxed_slice()
            .try_into()
            .unwrap_or_else(|_| panic!("one preadmitted parent slot"));
        task.process_apply_parent = Some(boxed_parent);
        lease.enter_rust_apply(key, task, task_storage);
        assert!(lease.finish_queued(false));
        Ok(())
    }

    /// Restore the original host before selecting its ordinary terminal.
    #[cfg(feature = "beam")]
    pub(crate) fn restore_rust_apply_for_terminal(
        &mut self,
        pid: &DreamPid,
    ) -> Result<Option<RestoredRustApplyTerminal>, ()> {
        let applied = matches!(
            self.residents
                .with_beam_task(pid, |task| { task.original_rust_apply_parent().is_some() }),
            Ok(Some(true))
        );
        if !applied {
            return Ok(None);
        }
        if !self.host_attachments.reserve_apply_restore() {
            return Err(());
        }
        let Some(mut lease) = self
            .residents
            .lease_pid(pid)
            .expect("original terminal resident")
        else {
            return Ok(None);
        };
        let original_status = lease.process().status.clone();
        let (mut task, mut parent) = lease.leave_rust_apply();
        lease
            .process_mut()
            .restore_native_process_dictionary(task.interp.take_process_dictionary_for_home());
        let crate::task::ProcessApplyHome::Rust { home, ack, .. } = parent.home else {
            unreachable!("only an opaque Rust parent enters native terminal restoration")
        };
        let mut cleanup = task.take_terminal_cleanup();
        cleanup.native_apply_ack = Some(ack);
        self.host_attachments.restore_after_apply(home);
        lease.process_mut().status = original_status;
        lease.finish_parked();
        let (reason, force_immediate, returned, containment_retirement, mut incident) =
            match parent.result.take() {
                Some(crate::task::ProcessApplySettlement::Terminal {
                    reason,
                    force_immediate,
                    containment_retirement,
                    completion,
                    incident,
                }) => {
                    cleanup.active_completion = Some(completion);
                    (
                        Some(reason),
                        force_immediate,
                        None,
                        containment_retirement,
                        incident,
                    )
                }
                Some(crate::task::ProcessApplySettlement::Returned(result)) => {
                    (None, false, Some(result), None, None)
                }
                None => (None, false, None, None, None),
            };
        if let Some(retirement) = containment_retirement {
            let crate::task::ProcessApplyPostpublicationRetirement { containment, trap } =
                retirement;
            if let Some(later) = retire_selected_send_values(trap) {
                retain_first_panic(Err(later), &mut incident);
            }
            if let Some(later) = retire_selected_send_values(containment) {
                retain_first_panic(Err(later), &mut incident);
            }
        }
        if let Some(later) = task.retire_apply_continuations() {
            retain_first_panic(Err(later), &mut incident);
        }
        if let Some(later) = retire_selected_send_values(task) {
            retain_first_panic(Err(later), &mut incident);
        }
        if let Some(later) = retire_selected_send_values(returned) {
            retain_first_panic(Err(later), &mut incident);
        }
        Ok(Some(RestoredRustApplyTerminal {
            cleanup,
            reason,
            force_immediate,
            incident,
        }))
    }

    #[cfg(feature = "beam")]
    pub(crate) fn has_settled_fiber_apply_return(&self, pid: &DreamPid) -> bool {
        self.with_beam_task(pid, |task| {
            task.process_apply_parent.as_ref().is_some_and(|parent| {
                matches!(&parent[0].home, crate::task::ProcessApplyHome::Fiber { .. })
                    && matches!(
                        &parent[0].result,
                        Some(crate::task::ProcessApplySettlement::Returned(_))
                    )
            })
        })
        .unwrap_or(false)
    }

    #[cfg(feature = "beam")]
    pub(crate) fn restore_process_apply_parent(&mut self, pid: &DreamPid) -> bool {
        let Ok(Some(Some((rust_parent, uncaught, fiber_returned)))) =
            self.residents.with_beam_task(pid, |task| {
                let parent = &task.process_apply_parent.as_ref()?[0];
                let result = parent.result.as_ref()?;
                let rust_parent = parent.rust_home_key().is_some();
                let uncaught =
                    matches!(result, crate::task::ProcessApplySettlement::Terminal { .. })
                        && task.original_rust_apply_parent().is_some();
                let fiber_returned =
                    matches!(&parent.home, crate::task::ProcessApplyHome::Fiber { .. })
                        && matches!(result, crate::task::ProcessApplySettlement::Returned(_));
                Some((rust_parent, uncaught, fiber_returned))
            })
        else {
            return false;
        };
        if fiber_returned
            && self
                .with_resident(
                    pid,
                    dreamvm_process::Process::has_pending_message_queue_data_conversion,
                )
                .unwrap_or(false)
        {
            // The completed child and its parked boot Task remain the complete
            // root authority until the original ordered marker retires.
            // Store reserves a Service index seat for every live resident at
            // birth. A parked Fiber ancestor also prevents home migration, so
            // this existing PID can nominate without fresh index allocation.
            self.nominate_pending_resident_service(pid, 0, dreamvm_timer::now_ms())
                .expect("a settled Fiber apply retains its original Service seat");
            return true;
        }
        if uncaught {
            if !self.advance_native_crash_report(pid).0 {
                self.nominate_pending_resident_service(pid, 0, dreamvm_timer::now_ms())
                    .expect("the original diagnostic retains its Service seat");
                return true;
            }
            let Ok(Some(restored)) = self.restore_rust_apply_for_terminal(pid) else {
                if let Ok(Some(mut lease)) = self.residents.lease_pid(pid) {
                    lease.process_mut().status = ProcessStatus::Runnable;
                    assert!(lease.finish_queued(false));
                }
                return false;
            };
            let RestoredRustApplyTerminal {
                cleanup,
                reason,
                force_immediate,
                incident,
            } = restored;
            let selected = self
                .select_owned_replacement_host_exit_with_cleanup(
                    pid,
                    reason.expect("an uncaught settlement retains its exact exit reason"),
                    Some(cleanup),
                    incident,
                    force_immediate,
                )
                .expect("the original host retains its terminal authority");
            // The restored native terminal retains its original BEAM completion.
            // Scheduler cleanup must settle that completion after physical close,
            // including its already prepared logger event. Kernel-only close
            // would retire the completion without publishing its post-effect.
            match selected {
                ResidentTerminalStart::Ready(selected) => {
                    self.park_selected_owner_exit_retry(selected, 0, dreamvm_timer::now_ms());
                }
                ResidentTerminalStart::Prepared(prepared) => {
                    self.park_prepared_selected_owner_exit_retry(
                        prepared,
                        0,
                        dreamvm_timer::now_ms(),
                    );
                }
                ResidentTerminalStart::Missing | ResidentTerminalStart::Deferred => {}
            }
            return true;
        }
        if rust_parent && !self.host_attachments.reserve_apply_restore() {
            if let Ok(Some(mut lease)) = self.residents.lease_pid(pid) {
                lease.process_mut().status = ProcessStatus::Runnable;
                assert!(lease.finish_queued(false));
            }
            return false;
        }
        let Some(mut lease) = self
            .residents
            .lease_pid(pid)
            .expect("a parked child retains its resident")
        else {
            return false;
        };
        if rust_parent {
            let (mut task, mut parent) = lease.leave_rust_apply();
            lease
                .process_mut()
                .restore_native_process_dictionary(task.interp.take_process_dictionary_for_home());
            let crate::task::ProcessApplyHome::Rust { home, ack, .. } = parent.home else {
                unreachable!("the Rust home restore only consumes its original host")
            };
            self.host_attachments.restore_after_apply(home);
            lease.finish_parked();
            let crate::task::ProcessApplySettlement::Returned(result) = parent
                .result
                .take()
                .expect("one completed child owns one terminal")
            else {
                unreachable!("uncaught native settlements select an original terminal")
            };
            if let Err(incident) =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(task)))
            {
                crate::host_attachment::retire_panic_contained(incident);
            }
            // A receive prompt can have reached Service while this original
            // host was parked behind its applied BEAM task. Restore discovery
            // before returning the result, so its owner acknowledges that
            // prompt and observes any next receive intent without idle polls.
            self.residents
                .nominate_pending_service(pid, 0, dreamvm_timer::now_ms())
                .expect("a restored native home retains its reserved Service seat");
            ack.complete(result);
        } else if lease
            .with_active_beam(|scope| {
                let (task, _, _, _) = scope.into_parts();
                matches!(
                    task.process_apply_parent
                        .as_ref()
                        .map(|parent| &parent[0].home),
                    Some(crate::task::ProcessApplyHome::Callback { .. })
                )
            })
            .unwrap_or(false)
        {
            let (task, result, resume) = lease.leave_callback_apply();
            lease.finish_parked();
            let retirement_incident = retire_selected_send_values(task);
            if matches!(resume, crate::task::ProcessApplyResume::DiagnosticQuery) {
                // Diagnostics cannot replace the already selected terminal.
                if let Some(incident) = retirement_incident {
                    if let Some(later) = retire_selected_send_values(result) {
                        crate::host_attachment::retire_panic_contained(later);
                    }
                    crate::host_attachment::retire_panic_contained(incident);
                    self.finish_native_crash_query(
                        pid,
                        Err(dreamvm_messaging::ProcessApplyError::Resources),
                    );
                } else {
                    self.finish_native_crash_query(pid, result);
                }
                return true;
            }
            if let Some(incident) = retirement_incident {
                if let Some(later) = retire_selected_send_values(result) {
                    crate::host_attachment::retire_panic_contained(later);
                }
                if let Some(later) = retire_selected_send_values(resume) {
                    crate::host_attachment::retire_panic_contained(later);
                }
                let selected = self
                    .select_resident_exit_with_mode(
                        pid,
                        ExitReason::SystemLimit,
                        ResidentExitMode::Ordinary,
                        Some(incident),
                        None,
                    )
                    .expect("a restored callback retains its original terminal");
                match selected {
                    ResidentTerminalStart::Ready(selected) => {
                        self.finish_selected_resident_terminal(selected)
                    }
                    ResidentTerminalStart::Prepared(prepared) => {
                        self.finish_prepared_selected_resident_terminal(prepared)
                    }
                    ResidentTerminalStart::Missing | ResidentTerminalStart::Deferred => {}
                }
            } else {
                match resume {
                    crate::task::ProcessApplyResume::Native(resume) => {
                        self.finish_process_callback_apply(pid, result, resume)
                    }
                    crate::task::ProcessApplyResume::DiagnosticQuery => {
                        self.finish_native_crash_query(pid, result)
                    }
                }
            }
        } else {
            let (task, result) = lease.leave_fiber_apply();
            lease
                .process_mut()
                .set_fiber_park(dreamvm_process::FiberPark::Deliver(
                    dreamvm_process::FiberDeliver::ApplyResult(result),
                ));
            lease.finish_parked();
            if let Err(incident) =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(task)))
            {
                crate::host_attachment::retire_panic_contained(incident);
            }
            assert!(self.publish_pending_trap(pid));
        }
        true
    }

    #[cfg(feature = "beam")]
    pub(crate) fn cancel_rust_apply(&mut self, pid: &DreamPid, generation: u64) {
        let matches = self.residents.with_beam_task(pid, |task| {
            task.original_rust_apply_parent()
                .is_some_and(|parent| matches!(&parent.home, crate::task::ProcessApplyHome::Rust {generation: active, ..} if *active == generation))
        });
        if matches!(matches, Ok(Some(true)))
            || self.host_attachments.matches_process_apply(pid, generation)
        {
            self.retain_selected_signal_exit_for_scheduler(pid, ExitReason::Kill);
        }
    }
}
