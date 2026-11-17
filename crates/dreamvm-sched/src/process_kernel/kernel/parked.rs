//! Parked and taskless system tasks and their installation.

use crate::process_kernel::*;

#[cfg(feature = "beam")]
enum ParkedLiteralCopyOutcome {
    Copied {
        retirement_incident: bool,
        release_reductions: u32,
    },
    Refused,
}

#[cfg(feature = "beam")]
enum ParkedHibernateOutcome {
    Completed {
        reductions: u32,
        retirement_incident: bool,
    },
}

impl ProcessKernel {
    /// Promote the served canonical result off all target leases. A refused
    /// root capability restores the exact first request before target service
    /// can resume any later instruction or ordered request.
    #[cfg(feature = "beam")]
    pub(crate) fn prepare_selected_introspect_completion(
        &mut self,
        pid: &DreamPid,
        completion: SelectedIntrospectCompletion,
    ) -> Result<SelectedIntrospectCompletion, SelectedIntrospectTargetBuildFailure> {
        match completion.promote() {
            Ok(completion) => {
                if completion.has_process_info_message() {
                    self.with_beam_task_mut(pid, |task| {
                        task.interp.clear_resident_introspect_source()
                    });
                    self.with_resident_mut(pid, |process| {
                        process.clear_selected_taskless_introspect_source()
                    });
                }
                Ok(completion)
            }
            Err((request, rejection, retirement_incident)) => {
                // The same source stays installed across Storage refusal, so
                // retry cannot import it again or collect the observed heap.
                self.with_resident_mut(pid, |process| {
                    let pending = &mut process.rare_mut().pending_introspect;
                    assert!(
                        pending.len() < pending.capacity(),
                        "removing the first request reserves its exact retry position"
                    );
                    pending.insert(0, request);
                })
                .expect("a served target remains resident until its off-lease terminal");
                if let Err(incident) =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        report_running_resident_stateless_build_retirement(
                            retirement_incident,
                            "introspect-reply",
                        );
                    }))
                {
                    return Err(SelectedIntrospectTargetBuildFailure::Contained(incident));
                }
                match rejection {
                    dreamvm_term::OwnedTermPublicationRejection::Roots(
                        dreamvm_term::SharedRootPublicationRejection::Storage
                        | dreamvm_term::SharedRootPublicationRejection::FaultInjected,
                    ) => Err(SelectedIntrospectTargetBuildFailure::Retry),
                    dreamvm_term::OwnedTermPublicationRejection::Roots(
                        dreamvm_term::SharedRootPublicationRejection::AccountingOverflow
                        | dreamvm_term::SharedRootPublicationRejection::InvalidRoot,
                    )
                    | dreamvm_term::OwnedTermPublicationRejection::Share(_) => {
                        Err(SelectedIntrospectTargetBuildFailure::Fatal)
                    }
                }
            }
        }
    }

    /// Import one owned trap result into its exact parked BEAM resident.
    ///
    /// The resident stays withdrawn while the owned source, complete running
    /// root inventory, destination atom authority, and unpublished result
    /// participate in one fused process-region transaction. A direct process
    /// BIF publishes to its saved X0 destination; generic native and fiber
    /// traps retain their ordinary X0 destination.
    #[cfg(feature = "beam")]
    pub(crate) fn install_parked_trap_detached_return(
        &mut self,
        pid: &DreamPid,
        detached: dreamvm_term::DetachedTerm,
    ) -> Result<(), dreamvm_error::ResumeFailure> {
        use dreamvm_error::{ResumeFailure, ResumeFailureKind};
        use dreamvm_gc::ProcessRegionFragmentInstallPreparationFailure as PreparationFailure;

        let (state, residents, absence) = self
            .split_resident_gc_owner(pid)
            .map_err(|_| ResumeFailure::new(ResumeFailureKind::DestinationUnavailable, false))?;
        let Some(mut lease) = residents
            .lease_pid(pid)
            .map_err(|_| ResumeFailure::new(ResumeFailureKind::DestinationUnavailable, false))?
        else {
            return Err(ResumeFailure::new(
                ResumeFailureKind::DestinationUnavailable,
                false,
            ));
        };
        let term_lease = state.term_domain_lease();
        let state_roots = state.gc_root_authorities();
        let native_owner = TaskNativeOwnerAuthority { absence };
        let transaction = lease
            .with_active_beam(|scope| {
                let (task, mut heap_scope, store, mut resident) = scope.into_parts();
                if resident.process().status != ProcessStatus::TrapWaiting {
                    return Err(ResumeFailure::new(
                        ResumeFailureKind::DestinationUnavailable,
                        false,
                    ));
                }
                let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
                let root_plan = RootCountPlan::running(
                    resident.process(),
                    &task.interp,
                    x_extent,
                    y_extent,
                    task.parked_apply_task(),
                );
                let authorities = BeamResidentRootAuthorities {
                    state: state_roots,
                    store,
                };
                let mut task_roots = task.split_gc_roots();
                let scope = RootScope::split_running(
                    resident.process_mut(),
                    &mut task_roots,
                    native_owner,
                    x_extent,
                    y_extent,
                    authorities,
                );
                let inventory = RunningRootInventory::new(scope, root_plan);
                let mut retained_zero_roots = None;
                let prepared =
                    match heap_scope.prepare_fragment_root_install(term_lease, |admission| {
                        let inventory = inventory.admit(admission).map_err(|_| ())?;
                        let (roots, zero_roots) = inventory.into_process_region_install_parts();
                        retained_zero_roots = Some(zero_roots);
                        Ok::<_, ()>(roots)
                    }) {
                        Ok(prepared) => prepared,
                        Err(PreparationFailure::Inventory(_)) => {
                            return Err(ResumeFailure::new(
                                ResumeFailureKind::RootInventory,
                                false,
                            ));
                        }
                        Err(
                            PreparationFailure::TermDomain(_)
                            | PreparationFailure::RootScratchAllocationFailure
                            | PreparationFailure::EncodeFenced,
                        ) => return Err(ResumeFailure::new(ResumeFailureKind::Install, false)),
                    };
                let retained_zero_roots = retained_zero_roots
                    .ok_or_else(|| ResumeFailure::new(ResumeFailureKind::RootInventory, false))?;
                let (built, commit) = prepared
                    .install_prepared_detached_term_built(detached)
                    .map_err(|_| ResumeFailure::new(ResumeFailureKind::Install, false))?;
                drop(retained_zero_roots);
                task.interp.publish_parked_trap_return_build(built);
                if commit.retirement_incident {
                    tracing::error!(
                        target: "dreamvm_sched::trap_resume",
                        "detached trap result committed after contained owner retirement panic"
                    );
                }
                Ok(())
            })
            .map_err(|_| ResumeFailure::new(ResumeFailureKind::DestinationUnavailable, false))?;
        let restored = lease.restore_origin();
        match transaction {
            Ok(()) => {
                restored.expect("a completed detached trap transaction restores its exact origin");
                Ok(())
            }
            Err(error) => {
                restored.expect("a rejected detached trap transaction restores its exact origin");
                Err(error)
            }
        }
    }

    /// Import one owned trap result into its exact parked BEAM resident.
    #[cfg(feature = "beam")]
    pub(crate) fn install_parked_trap_owned_return(
        &mut self,
        pid: &DreamPid,
        owned: OwnedTerm,
    ) -> Result<(), dreamvm_error::ResumeFailure> {
        let plan = PreparedTermBuildPlan::build(1, |builder, roots| {
            let root = roots
                .get(0)
                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
            let value = builder.existing(root)?;
            builder.select_result(value)
        })
        .map_err(|_| {
            dreamvm_error::ResumeFailure::new(dreamvm_error::ResumeFailureKind::Build, false)
        })?;
        self.install_parked_trap_owned_return_build(pid, owned, plan)
    }

    /// Import one owned trap role and its prepared destination envelope.
    #[cfg(feature = "beam")]
    pub(crate) fn install_parked_trap_owned_return_build(
        &mut self,
        pid: &DreamPid,
        owned: OwnedTerm,
        plan: PreparedTermBuildPlan,
    ) -> Result<(), dreamvm_error::ResumeFailure> {
        let mut values = Vec::new();
        values.try_reserve_exact(1).map_err(|_| {
            dreamvm_error::ResumeFailure::new(dreamvm_error::ResumeFailureKind::Build, false)
        })?;
        values.push(owned);
        self.install_parked_trap_owned_returns_build(pid, values, plan)
    }

    /// Import ordered owned trap roles and their prepared destination envelope.
    #[cfg(feature = "beam")]
    pub(crate) fn install_parked_trap_owned_returns_build(
        &mut self,
        pid: &DreamPid,
        owned: Vec<OwnedTerm>,
        plan: PreparedTermBuildPlan,
    ) -> Result<(), dreamvm_error::ResumeFailure> {
        use dreamvm_error::{ResumeFailure, ResumeFailureKind};
        use dreamvm_gc::ProcessRegionOwnedTermTermBuildPreparationFailure as PreparationFailure;

        let atom_table = Arc::clone(&self.atom_table);
        let (state, residents, absence) = self
            .split_resident_gc_owner(pid)
            .map_err(|_| ResumeFailure::new(ResumeFailureKind::DestinationUnavailable, false))?;
        let Some(mut lease) = residents
            .lease_pid(pid)
            .map_err(|_| ResumeFailure::new(ResumeFailureKind::DestinationUnavailable, false))?
        else {
            return Err(ResumeFailure::new(
                ResumeFailureKind::DestinationUnavailable,
                false,
            ));
        };
        let term_lease = state.term_domain_lease();
        let state_roots = state.gc_root_authorities();
        let native_owner = TaskNativeOwnerAuthority { absence };
        let transaction = lease
            .with_active_beam(|scope| {
                let (task, mut heap_scope, store, mut resident) = scope.into_parts();
                if resident.process().status != ProcessStatus::TrapWaiting {
                    return Err(ResumeFailure::new(
                        ResumeFailureKind::DestinationUnavailable,
                        false,
                    ));
                }
                let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
                let root_plan = RootCountPlan::running(
                    resident.process(),
                    &task.interp,
                    x_extent,
                    y_extent,
                    task.parked_apply_task(),
                );
                let authorities = BeamResidentRootAuthorities {
                    state: state_roots,
                    store,
                };
                let mut task_roots = task.split_gc_roots();
                let scope = RootScope::split_running(
                    resident.process_mut(),
                    &mut task_roots,
                    native_owner,
                    x_extent,
                    y_extent,
                    authorities,
                );
                let inventory = RunningRootInventory::new(scope, root_plan);
                let mut retained_zero_roots = None;
                let prepared = match heap_scope.prepare_same_vm_owned_term_term_build(
                    term_lease,
                    owned,
                    plan,
                    |atom: erly_symbols::Atom| atom_table.intern(atom.as_str()),
                    |admission| {
                        let inventory = inventory.admit(admission).map_err(|_| ())?;
                        let (roots, zero_roots) = inventory.into_process_region_install_parts();
                        retained_zero_roots = Some(zero_roots);
                        Ok::<_, ()>(roots)
                    },
                ) {
                    Ok(prepared) => prepared,
                    Err(PreparationFailure::Inventory(_)) => {
                        return Err(ResumeFailure::new(ResumeFailureKind::RootInventory, false));
                    }
                    Err(PreparationFailure::Build(_)) => {
                        return Err(ResumeFailure::new(ResumeFailureKind::Build, false));
                    }
                    Err(
                        PreparationFailure::TermDomain(_)
                        | PreparationFailure::RootScratchAllocationFailure
                        | PreparationFailure::EncodeFenced,
                    ) => {
                        return Err(ResumeFailure::new(ResumeFailureKind::Install, false));
                    }
                };
                let retained_zero_roots = retained_zero_roots
                    .ok_or_else(|| ResumeFailure::new(ResumeFailureKind::RootInventory, false))?;
                let commit = prepared
                    .install()
                    .map_err(|_| ResumeFailure::new(ResumeFailureKind::Install, false))?;
                let (built, _objects, _words, retirement_incident) = commit.into_parts();
                drop(retained_zero_roots);
                task.interp.publish_parked_trap_return_build(built);
                if retirement_incident {
                    tracing::error!(
                        target: "dreamvm_sched::trap_resume",
                        "owned trap result committed after contained owner retirement panic"
                    );
                }
                Ok(())
            })
            .map_err(|_| ResumeFailure::new(ResumeFailureKind::DestinationUnavailable, false))?;
        let restored = lease.restore_origin();
        match transaction {
            Ok(()) => {
                restored.expect("a completed trap transaction restores its exact origin");
                Ok(())
            }
            Err(error) => {
                restored.expect("a rejected trap transaction restores its exact origin");
                Err(error)
            }
        }
    }

    /// Build and publish one rootless return into the exact parked resident.
    ///
    /// The complete running inventory, including the old X0 value, joins the
    /// destination build. The opaque result publishes only after the inventory
    /// borrow ends, while the process remains `TrapWaiting`; the outer
    /// [`dreamvm_error::ResumeContext`] terminal performs the sole runnable
    /// transition.
    #[cfg(feature = "beam")]
    pub(crate) fn install_parked_trap_return(
        &mut self,
        pid: &DreamPid,
        plan: PreparedTermBuildPlan,
    ) -> Result<(), dreamvm_error::ResumeFailure> {
        self.install_parked_trap_return_with_pg_flush(pid, None, plan)
    }

    /// Prepare ordered filename warnings and one list-directory return before
    /// publishing either side of the selected trap terminal.
    #[cfg(feature = "beam")]
    pub(crate) fn install_parked_prim_file_list_dir_return(
        &mut self,
        pid: &DreamPid,
        request: dreamvm_error::PrimFileListDirResumeRequest,
    ) -> Result<(), dreamvm_error::PrimFileListDirResumeRejection> {
        use dreamvm_error::{
            PrimFileListDirResumeRejection as Rejection, ResumeFailure, ResumeFailureKind,
        };
        use dreamvm_gc::OffVmRecoverableOwnedTermBuildFailure;

        #[cfg(feature = "test-observability")]
        TEST_SELECTED_PRIM_FILE_LIST_DIR_ATTEMPTS.with(|attempts| {
            attempts.set(attempts.get().saturating_add(1));
        });

        let group_leader = self
            .with_resident(pid, |process| {
                process
                    .group_leader
                    .clone()
                    .unwrap_or_else(|| process.pid.clone())
            })
            .ok_or_else(|| {
                Rejection::failed(ResumeFailure::new(
                    ResumeFailureKind::DestinationUnavailable,
                    false,
                ))
            })?;
        let return_plan = match request.prepare_return_plan() {
            Ok(plan) => plan,
            Err(RegionSetTermBuildRejection::Allocation) => {
                return Err(Rejection::retry(request));
            }
            Err(_) => {
                return Err(Rejection::failed(ResumeFailure::new(
                    ResumeFailureKind::Build,
                    false,
                )));
            }
        };
        let mut deliveries = Vec::new();
        if deliveries
            .try_reserve_exact(request.warnings().len())
            .is_err()
        {
            return Err(Rejection::retry(request));
        }
        let logger = AtomIndex::pack(erly_symbols::Atom::known("logger"), 0, 0);
        for warning in request.warnings() {
            let (caller, _) = warning.parts();
            if caller != pid {
                return Err(Rejection::failed(ResumeFailure::new(
                    ResumeFailureKind::Install,
                    false,
                )));
            }
            let Some(RegName::Pid(target)) = self.state().whereis_name(&logger) else {
                continue;
            };
            let route = match self.state().prepare_resident_delivery_route(&target) {
                Ok(Some(route)) => route,
                Ok(None) => continue,
                Err(()) => return Err(Rejection::retry(request)),
            };
            let plan = match selected_prim_file_filename_warning_plan(
                warning,
                group_leader.clone(),
                dreamvm_bif_erlang::os_system_time_us(),
            ) {
                Ok(plan) => plan,
                Err(RegionSetTermBuildRejection::Allocation) => {
                    return Err(Rejection::retry(request));
                }
                Err(_) => {
                    return Err(Rejection::failed(ResumeFailure::new(
                        ResumeFailureKind::Build,
                        false,
                    )));
                }
            };
            let message = match dreamvm_gc::ProcessHeap::build_off_vm_owned_plan_recoverable(
                self.state().term_domain_lease(),
                Vec::new(),
                plan,
                |atom: erly_symbols::Atom| self.atom_table.intern(atom.as_str()),
            ) {
                Ok((message, retirement_incident)) => {
                    if retirement_incident {
                        tracing::error!(
                            target: "dreamvm_sched::trap_resume",
                            "list_dir warning build contained an owner-retirement panic"
                        );
                    }
                    message
                }
                Err(OffVmRecoverableOwnedTermBuildFailure::Retry { .. }) => {
                    return Err(Rejection::retry(request));
                }
                Err(OffVmRecoverableOwnedTermBuildFailure::Fatal {
                    retirement_incident,
                }) => {
                    return Err(Rejection::failed(ResumeFailure::new(
                        ResumeFailureKind::Install,
                        retirement_incident,
                    )));
                }
            };
            let mut roles = Vec::new();
            if roles.try_reserve_exact(1).is_err() {
                return Err(Rejection::retry(request));
            }
            let staged = ResidentOwnedSendPayload::from_owned_message(message)
                .into_local_message_with_storage(
                    false,
                    dreamvm_resources::SelectedMessageFrom::Process(pid.clone()),
                    roles,
                );
            let delivery = match route.prepare_user_message_recover(staged) {
                Ok(delivery) => delivery,
                Err((_route, _message)) => return Err(Rejection::retry(request)),
            };
            deliveries.push(delivery);
        }

        #[cfg(feature = "test-observability")]
        if take_test_selected_prim_file_list_dir_prepublication_refusal() {
            return Err(Rejection::retry(request));
        }

        if let Err(failure) = self.install_parked_trap_return(pid, return_plan) {
            return match failure.kind() {
                ResumeFailureKind::RootInventory
                | ResumeFailureKind::Install
                | ResumeFailureKind::Resource => Err(Rejection::retry(request)),
                ResumeFailureKind::DestinationUnavailable
                | ResumeFailureKind::AtomResolution
                | ResumeFailureKind::Build
                | ResumeFailureKind::Panicked => Err(Rejection::failed(failure)),
            };
        }
        for delivery in deliveries {
            let publication = self.with_resident_owner(|owner| {
                dreamvm_process::commit_prepared_resident_signal_delivery(owner, delivery)
            });
            #[cfg(feature = "test-observability")]
            TEST_SELECTED_PRIM_FILE_LIST_DIR_WARNING_COMMITS.with(|commits| {
                commits.set(commits.get().saturating_add(1));
            });
            if let Err(incident) = publication {
                crate::host_attachment::retire_panic_contained(incident);
            }
        }
        Ok(())
    }

    /// Prepare one loader file-error message and its bare `error` result before
    /// either publication becomes visible to the resumed caller.
    #[cfg(feature = "beam")]
    pub(crate) fn install_parked_loader_file_return(
        &mut self,
        pid: &DreamPid,
        port_table: &dreamvm_port::PortTable,
        request: dreamvm_error::LoaderFileResumeRequest,
    ) -> Result<(), dreamvm_error::LoaderFileResumeRejection> {
        use dreamvm_error::{
            LoaderFileResumeRejection as Rejection, ResumeFailure, ResumeFailureKind,
        };
        use dreamvm_gc::OffVmRecoverableOwnedTermBuildFailure;

        let (caller, _, _) = request.error().parts();
        if caller != pid {
            return Err(Rejection::failed(ResumeFailure::new(
                ResumeFailureKind::Install,
                false,
            )));
        }
        let group_leader = self
            .with_resident(pid, |process| {
                process
                    .group_leader
                    .clone()
                    .unwrap_or_else(|| process.pid.clone())
            })
            .ok_or_else(|| {
                Rejection::failed(ResumeFailure::new(
                    ResumeFailureKind::DestinationUnavailable,
                    false,
                ))
            })?;
        let registered_name = self.state().registered_name(pid);
        let return_plan = match request.prepare_return_plan() {
            Ok(plan) => plan,
            Err(RegionSetTermBuildRejection::Allocation) => {
                return Err(Rejection::retry(request));
            }
            Err(_) => {
                return Err(Rejection::failed(ResumeFailure::new(
                    ResumeFailureKind::Build,
                    false,
                )));
            }
        };
        let logger = AtomIndex::pack(erly_symbols::Atom::known("logger"), 0, 0);
        let logger_registration = self.state().whereis_name(&logger);
        let display_fallback = logger_registration.is_none();
        let delivery = if let Some(RegName::Pid(target)) = logger_registration.as_ref() {
            let route = match self.state().prepare_resident_delivery_route(target) {
                Ok(Some(route)) => Some(route),
                Ok(None) => None,
                Err(()) => return Err(Rejection::retry(request)),
            };
            if let Some(route) = route {
                let plan = match selected_loader_file_error_plan(
                    request.error(),
                    group_leader,
                    registered_name.as_ref(),
                    dreamvm_bif_erlang::os_system_time_us(),
                ) {
                    Ok(plan) => plan,
                    Err(RegionSetTermBuildRejection::Allocation) => {
                        return Err(Rejection::retry(request));
                    }
                    Err(_) => {
                        return Err(Rejection::failed(ResumeFailure::new(
                            ResumeFailureKind::Build,
                            false,
                        )));
                    }
                };
                let message = match dreamvm_gc::ProcessHeap::build_off_vm_owned_plan_recoverable(
                    self.state().term_domain_lease(),
                    Vec::new(),
                    plan,
                    |atom: erly_symbols::Atom| self.atom_table.intern(atom.as_str()),
                ) {
                    Ok((message, retirement_incident)) => {
                        if retirement_incident {
                            tracing::error!(
                                target: "dreamvm_sched::trap_resume",
                                "loader error build contained an owner-retirement panic"
                            );
                        }
                        message
                    }
                    Err(OffVmRecoverableOwnedTermBuildFailure::Retry { .. }) => {
                        return Err(Rejection::retry(request));
                    }
                    Err(OffVmRecoverableOwnedTermBuildFailure::Fatal {
                        retirement_incident,
                    }) => {
                        return Err(Rejection::failed(ResumeFailure::new(
                            ResumeFailureKind::Install,
                            retirement_incident,
                        )));
                    }
                };
                let mut roles = Vec::new();
                if roles.try_reserve_exact(1).is_err() {
                    return Err(Rejection::retry(request));
                }
                let staged = ResidentOwnedSendPayload::from_owned_message(message)
                    .into_local_message_with_storage(
                        false,
                        dreamvm_resources::SelectedMessageFrom::Process(pid.clone()),
                        roles,
                    );
                Some(match route.prepare_user_message_recover(staged) {
                    Ok(delivery) => delivery,
                    Err((_route, _message)) => return Err(Rejection::retry(request)),
                })
            } else {
                None
            }
        } else {
            None
        };
        let port_exit = if let Some(RegName::Port(port)) = logger_registration.as_ref() {
            let owner = match port_table.owner_snapshot(port) {
                Ok(owner) => owner,
                Err(dreamvm_port::PortIdentityError::Storage) => {
                    return Err(Rejection::retry(request));
                }
                Err(_) => {
                    return Err(Rejection::failed(ResumeFailure::new(
                        ResumeFailureKind::Install,
                        false,
                    )));
                }
            };
            if let Some(owner) = owner {
                // OTP's malformed `logger ! Event` sends a `badsig` port exit
                // to the connected process without closing the port. The
                // event is not accepted as port command data.
                let badsig = OwnedTerm::portable_atom(erly_symbols::Atom::known("badsig"));
                match self.state().prepare_resident_port_exit(
                    &owner,
                    pid,
                    port,
                    dreamvm_process::PreparedResidentPortExitReason::Abnormal(&badsig),
                ) {
                    dreamvm_process::PreparedResidentPortExit::Ready(delivery) => Some(delivery),
                    dreamvm_process::PreparedResidentPortExit::Missing => None,
                    dreamvm_process::PreparedResidentPortExit::Retry => {
                        return Err(Rejection::retry(request));
                    }
                }
            } else {
                None
            }
        } else {
            None
        };
        if let Err(failure) = self.install_parked_trap_return(pid, return_plan) {
            return match failure.kind() {
                ResumeFailureKind::RootInventory
                | ResumeFailureKind::Install
                | ResumeFailureKind::Resource => Err(Rejection::retry(request)),
                ResumeFailureKind::DestinationUnavailable
                | ResumeFailureKind::AtomResolution
                | ResumeFailureKind::Build
                | ResumeFailureKind::Panicked => Err(Rejection::failed(failure)),
            };
        }
        if let Some(delivery) = delivery {
            let publication = self.with_resident_owner(|owner| {
                dreamvm_process::commit_prepared_resident_signal_delivery(owner, delivery)
            });
            if let Err(incident) = publication {
                crate::host_attachment::retire_panic_contained(incident);
            }
        } else if let Some(port_exit) = port_exit {
            let publication = self.with_resident_owner(|owner| {
                dreamvm_process::commit_prepared_resident_port_exit(owner, port_exit)
            });
            match publication {
                Ok(_commit) => {
                    // This is an off-slot terminal. The resume handoff wakes
                    // the caller, so the signal folds before its next slice.
                }
                Err(incident) => crate::host_attachment::retire_panic_contained(incident),
            }
        } else if display_fallback {
            let report =
                selected_loader_file_error_report(request.error(), registered_name.as_ref());
            selected_loader_file_display_fallback(&report);
        }
        Ok(())
    }

    /// Flush queued `pg` membership events and publish `pg:demonitor/2`'s
    /// prepared `ok` in one parked-resident terminal.
    #[cfg(feature = "beam")]
    pub(crate) fn install_parked_pg_demonitor_return(
        &mut self,
        pid: &DreamPid,
        reference: DreamRef,
        plan: PreparedTermBuildPlan,
    ) -> Result<(), dreamvm_error::ResumeFailure> {
        self.install_parked_trap_return_with_pg_flush(pid, Some(reference), plan)
    }

    #[cfg(feature = "beam")]
    fn install_parked_trap_return_with_pg_flush(
        &mut self,
        pid: &DreamPid,
        pg_reference: Option<DreamRef>,
        plan: PreparedTermBuildPlan,
    ) -> Result<(), dreamvm_error::ResumeFailure> {
        use dreamvm_error::{ResumeFailure, ResumeFailureKind};
        use dreamvm_gc::ProcessRegionTermBuildPreparationFailure as PreparationFailure;

        let atom_table = Arc::clone(&self.atom_table);
        let (state, residents, absence) = self
            .split_resident_gc_owner(pid)
            .map_err(|_| ResumeFailure::new(ResumeFailureKind::DestinationUnavailable, false))?;
        let Some(mut lease) = residents
            .lease_pid(pid)
            .map_err(|_| ResumeFailure::new(ResumeFailureKind::DestinationUnavailable, false))?
        else {
            return Err(ResumeFailure::new(
                ResumeFailureKind::DestinationUnavailable,
                false,
            ));
        };
        let term_lease = state.term_domain_lease();
        let state_roots = state.gc_root_authorities();
        let native_owner = TaskNativeOwnerAuthority { absence };
        let transaction = lease.with_active_beam(|scope| {
            let (task, mut heap_scope, store, mut resident) = scope.into_parts();
            if resident.process().status != ProcessStatus::TrapWaiting
                || resident.process().pending_trap.is_some()
                || task.interp.has_resident_exception()
            {
                return Err(ResumeFailure::new(
                    ResumeFailureKind::DestinationUnavailable,
                    false,
                ));
            }
            let prepared_pg_flush = pg_reference
                .as_ref()
                .map(|reference| {
                    resident
                        .process()
                        .inbox
                        .prepare_resident_message_flush(|word| {
                            heap_scope
                                .with_term_ref(word, |message| {
                                    selected_pg_notification_matches(&message, reference)
                                })
                                .map_err(|_| ())?
                                .map_err(|_| ())
                        })
                })
                .transpose()
                .map_err(|failure| {
                    let kind = match failure {
                        dreamvm_process::inbox::ResidentMessageFlushPreparationFailure::Capacity =>
                            ResumeFailureKind::Resource,
                        dreamvm_process::inbox::ResidentMessageFlushPreparationFailure::Classify(_)
                        | dreamvm_process::inbox::ResidentMessageFlushPreparationFailure::GenerationExhausted =>
                            ResumeFailureKind::Build,
                    };
                    ResumeFailure::new(kind, false)
                })?;
            let pending = match heap_scope.try_term_tail_build(
                term_lease,
                plan,
                Vec::new(),
                |atom: erly_symbols::Atom| atom_table.intern(atom.as_str()),
            ) {
                Ok(dreamvm_gc::ProcessRegionTermTailBuildAttempt::Appended(built)) => {
                    if let Some(prepared_pg_flush) = prepared_pg_flush {
                        resident
                            .process_mut()
                            .inbox
                            .commit_resident_message_flush(prepared_pg_flush);
                    }
                    task.interp.publish_parked_trap_return_build(built);
                    return Ok(());
                }
                Ok(dreamvm_gc::ProcessRegionTermTailBuildAttempt::NeedsInventory(pending)) => {
                    pending
                }
                Err(dreamvm_gc::ProcessRegionTermTailBuildFailure::Unprepared {
                    failure, ..
                }) => {
                    let kind = match failure {
                        PreparationFailure::Inventory(_) => ResumeFailureKind::RootInventory,
                        PreparationFailure::Plan(
                            dreamvm_term::TermBuildPlanPreparationRejection::AtomResolution(_),
                        ) => ResumeFailureKind::AtomResolution,
                        PreparationFailure::Plan(
                            dreamvm_term::TermBuildPlanPreparationRejection::Allocation,
                        )
                        | PreparationFailure::Pins(
                            dreamvm_term::RegionSetPinnedTermBatchRejection::Allocation,
                        )
                        | PreparationFailure::RootScratchAllocationFailure
                        | PreparationFailure::EncodeFenced => {
                            ResumeFailureKind::Resource
                        }
                        PreparationFailure::Plan(_) | PreparationFailure::Pins(_) => {
                            ResumeFailureKind::Build
                        }
                        PreparationFailure::TermDomain(_) => ResumeFailureKind::Install,
                    };
                    return Err(ResumeFailure::new(kind, false));
                }
                Err(dreamvm_gc::ProcessRegionTermTailBuildFailure::Refused {
                    rejection, ..
                }) => {
                    let kind = match rejection {
                        dreamvm_term::RegionSetTermBuildRejection::Allocation
                        | dreamvm_term::RegionSetTermBuildRejection::Capacity => {
                            ResumeFailureKind::Resource
                        }
                        _ => ResumeFailureKind::Install,
                    };
                    return Err(ResumeFailure::new(kind, false));
                }
            };
            let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
            let root_plan = RootCountPlan::running(
                resident.process(),
                &task.interp,
                x_extent,
                y_extent,
                task.parked_apply_task(),
            );
            let authorities = BeamResidentRootAuthorities {
                state: state_roots,
                store,
            };
            let mut task_roots = task.split_gc_roots();
            let scope = RootScope::split_running(
                resident.process_mut(),
                &mut task_roots,
                native_owner,
                x_extent,
                y_extent,
                authorities,
            );
            let inventory = RunningRootInventory::new(scope, root_plan);
            let mut retained_zero_roots = None;
            let prepared = match heap_scope.prepare_term_tail_build_with_inventory(
                term_lease,
                pending,
                |admission| {
                    let inventory = inventory.admit(admission)?;
                    let (roots, zero_roots) = inventory.into_process_region_install_parts();
                    retained_zero_roots = Some(zero_roots);
                    Ok::<_, crate::root_inventory::RootInventoryAdmissionError>(roots)
                },
            ) {
                Ok(prepared) => prepared,
                Err((
                    _pending,
                    dreamvm_gc::ProcessRegionTermTailInventoryFailure::Preparation(failure),
                )) => {
                    let kind = match failure {
                        PreparationFailure::Inventory(_) => ResumeFailureKind::RootInventory,
                        PreparationFailure::Plan(
                            dreamvm_term::TermBuildPlanPreparationRejection::Allocation,
                        )
                        | PreparationFailure::Pins(
                            dreamvm_term::RegionSetPinnedTermBatchRejection::Allocation,
                        )
                        | PreparationFailure::RootScratchAllocationFailure
                        | PreparationFailure::EncodeFenced => {
                            ResumeFailureKind::Resource
                        }
                        PreparationFailure::Plan(_) | PreparationFailure::Pins(_) => {
                            ResumeFailureKind::Build
                        }
                        PreparationFailure::TermDomain(_) => ResumeFailureKind::Install,
                    };
                    return Err(ResumeFailure::new(kind, false));
                }
                Err((
                    _pending,
                    dreamvm_gc::ProcessRegionTermTailInventoryFailure::Build(rejection),
                )) => {
                    let kind = match rejection {
                        dreamvm_term::RegionSetTermBuildRejection::Allocation
                        | dreamvm_term::RegionSetTermBuildRejection::Capacity => {
                            ResumeFailureKind::Resource
                        }
                        _ => ResumeFailureKind::Install,
                    };
                    return Err(ResumeFailure::new(kind, false));
                }
            };
            let retained_zero_roots = retained_zero_roots
                .ok_or_else(|| ResumeFailure::new(ResumeFailureKind::RootInventory, false))?;
            let commit = prepared
                .build()
                .map_err(|failure| {
                    let kind = match failure {
                        dreamvm_term::RegionSetTermBuildRejection::Allocation
                        | dreamvm_term::RegionSetTermBuildRejection::Capacity =>
                            ResumeFailureKind::Resource,
                        _ => ResumeFailureKind::Install,
                    };
                    ResumeFailure::new(kind, false)
                })?;
            let (built, _objects, _words, retirement_incident) = commit.into_parts();
            drop(retained_zero_roots);
            if let Some(prepared_pg_flush) = prepared_pg_flush {
                resident
                    .process_mut()
                    .inbox
                    .commit_resident_message_flush(prepared_pg_flush);
            }
            task.interp.publish_parked_trap_return_build(built);
            if retirement_incident {
                tracing::error!(
                    target: "dreamvm_sched::trap_resume",
                    "rootless trap result committed after contained owner retirement panic"
                );
            }
            Ok(())
        });
        let restored = lease.restore_origin();
        match transaction {
            Ok(result) => {
                restored.expect("a rootless trap transaction restores its exact origin");
                result
            }
            Err(_) => {
                restored.expect("a rejected rootless trap destination restores its exact origin");
                Err(ResumeFailure::new(
                    ResumeFailureKind::DestinationUnavailable,
                    false,
                ))
            }
        }
    }

    /// Build one fresh exception reason into the exact parked resident.
    ///
    /// The reason build commits with the complete running inventory. Its
    /// opaque output fills one private fixed-capacity exception cohort only
    /// after root admission has ended, so no partially installed exception is
    /// observable on rejection.
    #[cfg(feature = "beam")]
    pub(crate) fn install_parked_trap_fresh_exception(
        &mut self,
        pid: &DreamPid,
        class: dreamvm_error::Class,
        plan: PreparedTermBuildPlan,
    ) -> Result<(), dreamvm_error::ResumeFailure> {
        self.install_parked_trap_term_build(pid, class, Some(plan), None)
    }

    /// Settle one completed display-string worker against its sole resident
    /// argument and prepared-result holder, without detaching its source graph.
    #[cfg(feature = "beam")]
    pub(crate) fn install_parked_display_string_completion(
        &mut self,
        pid: &DreamPid,
        completion: dreamvm_error::DisplayStringCompletion,
    ) -> Result<(), dreamvm_error::ResumeFailure> {
        use dreamvm_error::{
            DisplayStringCompletion as Completion, ResumeFailure, ResumeFailureKind,
        };
        let plan = match &completion {
            Completion::Written => None,
            Completion::PosixFailure(_) | Completion::WorkerUnavailable => {
                let (reason, cause) = match &completion {
                    Completion::PosixFailure(cause) => ("badarg", Some(cause.clone())),
                    Completion::WorkerUnavailable => ("system_limit", None),
                    Completion::Written => unreachable!("written display has no exception plan"),
                };
                Some(
                    PreparedTermBuildPlan::build(2, |builder, roots| {
                        let device = selected_existing_build_root(builder, roots, 0)?;
                        let string = selected_existing_build_root(builder, roots, 1)?;
                        let nil = builder.nil()?;
                        let tail = builder.cons(string, nil)?;
                        let args = builder.cons(device, tail)?;
                        let reason = builder.atom(erly_symbols::Atom::known(reason))?;
                        let module = builder.atom(erly_symbols::Atom::known("erlang"))?;
                        let function = builder.atom(erly_symbols::Atom::known("display_string"))?;
                        let error_module =
                            builder.atom(erly_symbols::Atom::known("erl_erts_errors"))?;
                        let info = if let Some(cause) = cause {
                            let cause = builder.atom(cause)?;
                            builder.ordered_atom_map(&[
                                (erly_symbols::Atom::known("cause"), cause),
                                (erly_symbols::Atom::known("module"), error_module),
                            ])?
                        } else {
                            let key = builder.atom(erly_symbols::Atom::known("module"))?;
                            builder.singleton_map(key, error_module)?
                        };
                        let roles = builder.tuple(&[reason, module, function, args, info])?;
                        builder.select_result(roles)
                    })
                    .map_err(|_| ResumeFailure::new(ResumeFailureKind::Build, false))?,
                )
            }
        };
        self.install_parked_trap_term_build(
            pid,
            dreamvm_error::Class::Error,
            plan,
            Some(completion),
        )
    }

    #[cfg(feature = "beam")]
    fn install_parked_trap_term_build(
        &mut self,
        pid: &DreamPid,
        class: dreamvm_error::Class,
        plan: Option<PreparedTermBuildPlan>,
        display: Option<dreamvm_error::DisplayStringCompletion>,
    ) -> Result<(), dreamvm_error::ResumeFailure> {
        use dreamvm_error::{
            RESIDENT_EXCEPTION_TERM_CAPACITY, ResidentExceptionInstallMetadata, ResumeFailure,
            ResumeFailureKind,
        };
        use dreamvm_gc::ProcessRegionTermBuildPreparationFailure as PreparationFailure;

        let metadata = match &display {
            Some(dreamvm_error::DisplayStringCompletion::PosixFailure(_)) => {
                ResidentExceptionInstallMetadata::bif_badarg_with_error_info()
            }
            Some(dreamvm_error::DisplayStringCompletion::WorkerUnavailable) => {
                ResidentExceptionInstallMetadata::bif_error_with_synthetic_frame(15)
            }
            _ => ResidentExceptionInstallMetadata::fresh_reason(class),
        };
        let (state, residents, absence) = self
            .split_resident_gc_owner(pid)
            .map_err(|_| ResumeFailure::new(ResumeFailureKind::DestinationUnavailable, false))?;
        let Some(mut lease) = residents
            .lease_pid(pid)
            .map_err(|_| ResumeFailure::new(ResumeFailureKind::DestinationUnavailable, false))?
        else {
            return Err(ResumeFailure::new(
                ResumeFailureKind::DestinationUnavailable,
                false,
            ));
        };
        let term_lease = state.term_domain_lease();
        let state_roots = state.gc_root_authorities();
        let native_owner = TaskNativeOwnerAuthority { absence };
        let transaction = lease.with_active_beam(|scope| {
            let (task, mut heap_scope, store, mut resident) = scope.into_parts();
            if resident.process().status != ProcessStatus::TrapWaiting
                || resident.process().pending_trap.is_some()
                || task.interp.has_resident_exception()
            {
                return Err(ResumeFailure::new(
                    ResumeFailureKind::DestinationUnavailable,
                    false,
                ));
            }
            let display_arguments = if display.is_some() {
                Some(
                    task.interp
                        .resident_parked_display_string_arguments()
                        .map_err(|_| {
                            ResumeFailure::new(ResumeFailureKind::DestinationUnavailable, false)
                        })?,
                )
            } else {
                None
            };
            if matches!(
                display,
                Some(dreamvm_error::DisplayStringCompletion::Written)
            ) {
                // Both the scalar true and the exact register destination were
                // reserved before the pending-trap owner could start output.
                task.interp.publish_parked_display_string_return();
                return Ok(());
            }
            let plan = plan.ok_or_else(|| ResumeFailure::new(ResumeFailureKind::Build, false))?;
            let atom_table = state.atom_table();
            let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
            let root_plan = RootCountPlan::running(
                resident.process(),
                &task.interp,
                x_extent,
                y_extent,
                task.parked_apply_task(),
            );
            let root_map = if let Some(arguments) = display_arguments {
                let ordinals = task
                    .interp
                    .resident_yielding_root_category_ordinals(&arguments)
                    .map_err(|_| ResumeFailure::new(ResumeFailureKind::RootInventory, false))?;
                root_plan
                    .yielding_bif_term_build_root_map(ordinals)
                    .map_err(|_| ResumeFailure::new(ResumeFailureKind::RootInventory, false))?
            } else {
                root_plan
                    .terminal_term_build_root_map()
                    .map_err(|_| ResumeFailure::new(ResumeFailureKind::RootInventory, false))?
            };
            let authorities = BeamResidentRootAuthorities {
                state: state_roots,
                store,
            };
            let mut task_roots = task.split_gc_roots();
            let scope = RootScope::split_running(
                resident.process_mut(),
                &mut task_roots,
                native_owner,
                x_extent,
                y_extent,
                authorities,
            );
            let inventory = RunningRootInventory::new(scope, root_plan);
            let mut retained_zero_roots = None;
            let prepared = match heap_scope.prepare_term_build(
                term_lease,
                plan,
                root_map,
                |atom: erly_symbols::Atom| atom_table.intern(atom.as_str()),
                |admission| {
                    let inventory = inventory.admit(admission)?;
                    let (roots, zero_roots) = inventory.into_process_region_install_parts();
                    retained_zero_roots = Some(zero_roots);
                    Ok::<_, crate::root_inventory::RootInventoryAdmissionError>(roots)
                },
            ) {
                Ok(prepared) => prepared,
                Err(PreparationFailure::Inventory(_)) => {
                    return Err(ResumeFailure::new(ResumeFailureKind::RootInventory, false));
                }
                Err(PreparationFailure::Plan(
                    dreamvm_term::TermBuildPlanPreparationRejection::AtomResolution(_),
                )) => {
                    return Err(ResumeFailure::new(ResumeFailureKind::AtomResolution, false));
                }
                Err(PreparationFailure::Plan(_) | PreparationFailure::Pins(_)) => {
                    return Err(ResumeFailure::new(ResumeFailureKind::Build, false));
                }
                Err(
                    PreparationFailure::TermDomain(_)
                    | PreparationFailure::RootScratchAllocationFailure
                    | PreparationFailure::EncodeFenced,
                ) => {
                    return Err(ResumeFailure::new(ResumeFailureKind::Install, false));
                }
            };
            let retained_zero_roots = retained_zero_roots
                .ok_or_else(|| ResumeFailure::new(ResumeFailureKind::RootInventory, false))?;
            let commit = prepared
                .build()
                .map_err(|_| ResumeFailure::new(ResumeFailureKind::Install, false))?;
            let (built, _objects, _words, retirement_incident) = commit.into_parts();
            let owner_nil = heap_scope.nil();
            let mut installed = [owner_nil; RESIDENT_EXCEPTION_TERM_CAPACITY];
            let literal_area_admissions = if display.is_some() {
                let mut roles = [owner_nil; 5];
                let literal_area_admissions = heap_scope
                    .unpack_built_tuple_into(built, &mut roles)
                    .map_err(|_| ResumeFailure::new(ResumeFailureKind::Build, false))?;
                installed[..5].copy_from_slice(&roles);
                literal_area_admissions
            } else {
                built.publish_into(&mut installed[0]);
                dreamvm_gc::ProcessLiteralAreaAdmissionCustody::default()
            };
            drop(retained_zero_roots);
            task.interp
                .publish_parked_trap_exception(metadata.finish_installed(installed, owner_nil));
            drop(literal_area_admissions);
            if display.is_some() {
                task.interp.retire_resident_yielding_bif();
            }
            if retirement_incident {
                tracing::error!(
                    target: "dreamvm_sched::trap_resume",
                    "fresh trap exception committed after contained owner retirement panic"
                );
            }
            Ok(())
        });
        let restored = lease.restore_origin();
        match transaction {
            Ok(result) => {
                restored.expect("a fresh trap exception restores its exact origin");
                result
            }
            Err(_) => {
                restored.expect("a rejected fresh trap exception restores its exact origin");
                Err(ResumeFailure::new(
                    ResumeFailureKind::DestinationUnavailable,
                    false,
                ))
            }
        }
    }

    /// Import ordered owned roles and build one fresh exception reason.
    ///
    /// The roles, enclosing plan, complete running inventory, and unpublished
    /// exception output join one destination transaction. No role or partial
    /// exception becomes resident if preparation or installation rejects.
    #[cfg(feature = "beam")]
    pub(crate) fn install_parked_trap_owned_fresh_exception(
        &mut self,
        pid: &DreamPid,
        class: dreamvm_error::Class,
        owned: Vec<OwnedTerm>,
        plan: PreparedTermBuildPlan,
    ) -> Result<(), dreamvm_error::ResumeFailure> {
        use dreamvm_error::{
            RESIDENT_EXCEPTION_TERM_CAPACITY, ResidentExceptionInstallMetadata, ResumeFailure,
            ResumeFailureKind,
        };
        use dreamvm_gc::ProcessRegionOwnedTermTermBuildPreparationFailure as PreparationFailure;

        let metadata = ResidentExceptionInstallMetadata::fresh_reason(class);
        let atom_table = Arc::clone(&self.atom_table);
        let (state, residents, absence) = self
            .split_resident_gc_owner(pid)
            .map_err(|_| ResumeFailure::new(ResumeFailureKind::DestinationUnavailable, false))?;
        let Some(mut lease) = residents
            .lease_pid(pid)
            .map_err(|_| ResumeFailure::new(ResumeFailureKind::DestinationUnavailable, false))?
        else {
            return Err(ResumeFailure::new(
                ResumeFailureKind::DestinationUnavailable,
                false,
            ));
        };
        let term_lease = state.term_domain_lease();
        let state_roots = state.gc_root_authorities();
        let native_owner = TaskNativeOwnerAuthority { absence };
        let transaction = lease.with_active_beam(|scope| {
            let (task, mut heap_scope, store, mut resident) = scope.into_parts();
            if resident.process().status != ProcessStatus::TrapWaiting
                || resident.process().pending_trap.is_some()
                || task.interp.has_resident_exception()
            {
                return Err(ResumeFailure::new(
                    ResumeFailureKind::DestinationUnavailable,
                    false,
                ));
            }
            let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
            let root_plan = RootCountPlan::running(
                resident.process(),
                &task.interp,
                x_extent,
                y_extent,
                task.parked_apply_task(),
            );
            let authorities = BeamResidentRootAuthorities {
                state: state_roots,
                store,
            };
            let mut task_roots = task.split_gc_roots();
            let scope = RootScope::split_running(
                resident.process_mut(),
                &mut task_roots,
                native_owner,
                x_extent,
                y_extent,
                authorities,
            );
            let inventory = RunningRootInventory::new(scope, root_plan);
            let mut retained_zero_roots = None;
            let prepared = match heap_scope.prepare_same_vm_owned_term_term_build(
                term_lease,
                owned,
                plan,
                |atom: erly_symbols::Atom| atom_table.intern(atom.as_str()),
                |admission| {
                    let inventory = inventory.admit(admission).map_err(|_| ())?;
                    let (roots, zero_roots) = inventory.into_process_region_install_parts();
                    retained_zero_roots = Some(zero_roots);
                    Ok::<_, ()>(roots)
                },
            ) {
                Ok(prepared) => prepared,
                Err(PreparationFailure::Inventory(_)) => {
                    return Err(ResumeFailure::new(ResumeFailureKind::RootInventory, false));
                }
                Err(PreparationFailure::Build(_)) => {
                    return Err(ResumeFailure::new(ResumeFailureKind::Build, false));
                }
                Err(
                    PreparationFailure::TermDomain(_)
                    | PreparationFailure::RootScratchAllocationFailure
                    | PreparationFailure::EncodeFenced,
                ) => {
                    return Err(ResumeFailure::new(ResumeFailureKind::Install, false));
                }
            };
            let retained_zero_roots = retained_zero_roots
                .ok_or_else(|| ResumeFailure::new(ResumeFailureKind::RootInventory, false))?;
            let commit = prepared
                .install()
                .map_err(|_| ResumeFailure::new(ResumeFailureKind::Install, false))?;
            let (mut built, _objects, _words, retirement_incident) = commit.into_parts();
            let literal_area_admissions = built.take_literal_area_admission_custody();
            let owner_nil = heap_scope.nil();
            let mut installed = [owner_nil; RESIDENT_EXCEPTION_TERM_CAPACITY];
            built.publish_into(&mut installed[0]);
            drop(retained_zero_roots);
            task.interp
                .publish_parked_trap_exception(metadata.finish_installed(installed, owner_nil));
            drop(literal_area_admissions);
            if retirement_incident {
                tracing::error!(
                    target: "dreamvm_sched::trap_resume",
                    "owned-role trap exception committed after contained owner retirement panic"
                );
            }
            Ok(())
        });
        let restored = lease.restore_origin();
        match transaction {
            Ok(result) => {
                restored.expect("an owned-role trap exception restores its exact origin");
                result
            }
            Err(_) => {
                restored.expect("a rejected owned-role trap exception restores its exact origin");
                Err(ResumeFailure::new(
                    ResumeFailureKind::DestinationUnavailable,
                    false,
                ))
            }
        }
    }

    /// Atomically install one owned exception into a parked trap resident.
    ///
    /// All exception roles enter the destination as one same-backing cohort.
    /// The complete suspended root inventory and the unpublished fixed output
    /// array join the preparation before the process heap changes. Publication
    /// of the resident exception is therefore infallible after cohort commit.
    #[cfg(feature = "beam")]
    pub(crate) fn install_parked_trap_exception(
        &mut self,
        pid: &DreamPid,
        exception: dreamvm_error::OwnedException,
    ) -> Result<(), dreamvm_error::ResumeFailure> {
        use dreamvm_error::{RESIDENT_EXCEPTION_TERM_CAPACITY, ResumeFailure, ResumeFailureKind};
        use dreamvm_gc::ProcessRegionOwnedTermCohortInstallPreparationFailure as PreparationFailure;

        let (metadata, terms) = exception.into_resident_install_parts();
        let atom_table = Arc::clone(&self.atom_table);
        let (state, residents, absence) = self
            .split_resident_gc_owner(pid)
            .map_err(|_| ResumeFailure::new(ResumeFailureKind::DestinationUnavailable, false))?;
        let Some(mut lease) = residents
            .lease_pid(pid)
            .map_err(|_| ResumeFailure::new(ResumeFailureKind::DestinationUnavailable, false))?
        else {
            return Err(ResumeFailure::new(
                ResumeFailureKind::DestinationUnavailable,
                false,
            ));
        };
        let term_lease = state.term_domain_lease();
        let state_roots = state.gc_root_authorities();
        let native_owner = TaskNativeOwnerAuthority { absence };
        let transaction = lease.with_active_beam(|scope| {
            let (task, mut heap_scope, store, mut resident) = scope.into_parts();
            if resident.process().status != ProcessStatus::TrapWaiting
                || resident.process().pending_trap.is_some()
                || task.interp.has_resident_exception()
            {
                return Err(ResumeFailure::new(
                    ResumeFailureKind::DestinationUnavailable,
                    false,
                ));
            }
            let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
            let root_plan = RootCountPlan::running(
                resident.process(),
                &task.interp,
                x_extent,
                y_extent,
                task.parked_apply_task(),
            );
            let authorities = BeamResidentRootAuthorities {
                state: state_roots,
                store,
            };
            let mut task_roots = task.split_gc_roots();
            let scope = RootScope::split_running(
                resident.process_mut(),
                &mut task_roots,
                native_owner,
                x_extent,
                y_extent,
                authorities,
            );
            let inventory = RunningRootInventory::new(scope, root_plan);
            let owner_nil = heap_scope.nil();
            let mut outputs = [owner_nil; RESIDENT_EXCEPTION_TERM_CAPACITY];
            let term_count = metadata.term_count();
            let mut retained_zero_roots = None;
            let prepared = match heap_scope.prepare_same_vm_owned_term_cohort_install(
                term_lease,
                terms,
                |atom: erly_symbols::Atom| atom_table.intern(atom.as_str()),
                &mut outputs[..term_count],
                |admission| {
                    let inventory = inventory.admit(admission)?;
                    let (roots, zero_roots) = inventory.into_process_region_install_parts();
                    retained_zero_roots = Some(zero_roots);
                    Ok::<_, crate::root_inventory::RootInventoryAdmissionError>(roots)
                },
            ) {
                Ok(prepared) => prepared,
                Err(PreparationFailure::OwnedTerm(
                    dreamvm_term::OwnedTermCohortPreparationRejection::AtomResolution(_),
                )) => {
                    return Err(ResumeFailure::new(ResumeFailureKind::AtomResolution, false));
                }
                Err(PreparationFailure::OwnedTerm(_) | PreparationFailure::OutputArity { .. }) => {
                    return Err(ResumeFailure::new(ResumeFailureKind::Build, false));
                }
                Err(PreparationFailure::Inventory(_)) => {
                    return Err(ResumeFailure::new(ResumeFailureKind::RootInventory, false));
                }
                Err(
                    PreparationFailure::TermDomain(_)
                    | PreparationFailure::RootScratchAllocationFailure
                    | PreparationFailure::EncodeFenced,
                ) => {
                    return Err(ResumeFailure::new(ResumeFailureKind::Install, false));
                }
            };
            let retained_zero_roots = retained_zero_roots
                .ok_or_else(|| ResumeFailure::new(ResumeFailureKind::RootInventory, false))?;
            let commit = prepared.install().map_err(|failure| {
                ResumeFailure::new(ResumeFailureKind::Install, failure.retirement_incident)
            })?;
            drop(retained_zero_roots);
            task.interp
                .publish_parked_trap_exception(metadata.finish_installed(outputs, owner_nil));
            if commit.retirement_incident {
                tracing::error!(
                    target: "dreamvm_sched::trap_resume",
                    "owned trap exception committed after contained owner retirement panic"
                );
            }
            Ok(())
        });
        let restored = lease.restore_origin();
        match transaction {
            Ok(result) => {
                restored.expect("an owned trap exception restores its exact origin");
                result
            }
            Err(_) => {
                restored.expect("a rejected owned trap exception restores its exact origin");
                Err(ResumeFailure::new(
                    ResumeFailureKind::DestinationUnavailable,
                    false,
                ))
            }
        }
    }

    /// Restore a completed Rustler callback under the exact parked resident lease.
    #[cfg(feature = "beam")]
    pub(crate) fn install_parked_rustler_call_completion(
        &mut self,
        pid: &DreamPid,
        request: dreamvm_error::RustlerCallResumeRequest,
    ) -> Result<(), dreamvm_error::ResumeFailure> {
        use dreamvm_error::{ResumeFailure, ResumeFailureKind};
        let mut lease = self
            .residents
            .lease_pid(pid)
            .map_err(|_| ResumeFailure::new(ResumeFailureKind::DestinationUnavailable, false))?
            .ok_or_else(|| ResumeFailure::new(ResumeFailureKind::DestinationUnavailable, false))?;
        let result = lease.with_active_beam_state(|scope| {
            let (task, _encode_fenced, resident) = scope.into_parts();
            if resident.process().status != ProcessStatus::TrapWaiting
                || resident.process().pending_trap.is_some()
                || task.interp.has_resident_exception()
            {
                return Err(ResumeFailure::new(ResumeFailureKind::Install, false));
            }
            task.interp
                .restore_parked_rustler_call(request)
                .map_err(|_| ResumeFailure::new(ResumeFailureKind::Install, false))
        });
        lease
            .restore_origin()
            .expect("Rustler completion restores its exact parked origin");
        result.map_err(|_| ResumeFailure::new(ResumeFailureKind::DestinationUnavailable, false))?
    }

    /// Restore a completed regex builder under the exact parked resident lease.
    #[cfg(feature = "beam")]
    pub(crate) fn install_parked_regex_continuation(
        &mut self,
        pid: &DreamPid,
        continuation: Box<dyn dreamvm_error::YieldingBifContinuation + Send>,
    ) -> Result<(), dreamvm_error::ResumeFailure> {
        use dreamvm_error::{ResumeFailure, ResumeFailureKind};
        let mut lease = self
            .residents
            .lease_pid(pid)
            .map_err(|_| ResumeFailure::new(ResumeFailureKind::DestinationUnavailable, false))?
            .ok_or_else(|| ResumeFailure::new(ResumeFailureKind::DestinationUnavailable, false))?;
        let result = lease.with_active_beam_state(|scope| {
            let (task, _encode_fenced, resident) = scope.into_parts();
            if resident.process().status != ProcessStatus::TrapWaiting
                || resident.process().pending_trap.is_some()
                || task.interp.has_resident_exception()
            {
                return Err(ResumeFailure::new(ResumeFailureKind::Install, false));
            }
            task.interp
                .restore_parked_regex_continuation(continuation)
                .map_err(|_| ResumeFailure::new(ResumeFailureKind::Install, false))
        });
        lease
            .restore_origin()
            .expect("regex completion restores its exact parked origin");
        result.map_err(|_| ResumeFailure::new(ResumeFailureKind::DestinationUnavailable, false))?
    }

    /// Publish the sole scheduling terminal selected by one resume latch.
    ///
    /// Return and raise terminals validate the destination publication already
    /// performed by the recipe. Failed and unattempted recipes receive an
    /// owner-minted `system_limit` exception, with nil as the allocation-free
    /// fallback when atom admission is unavailable. Runnable publication and
    /// run-queue insertion occur only after one complete terminal exists.
    #[cfg(feature = "beam")]
    pub(crate) fn finish_parked_trap_resume(
        &mut self,
        pid: &DreamPid,
        terminal: dreamvm_error::ResumeContextTerminal,
    ) -> bool {
        use dreamvm_error::{ResidentExceptionInstallMetadata, ResumeContextTerminal};

        let system_limit = self.atom_table.intern("system_limit").ok();
        let Ok(Some(mut lease)) = self.residents.lease_pid(pid) else {
            return false;
        };
        let settled = lease.with_active_beam(|scope| {
            let (task, heap_scope, _store, mut resident) = scope.into_parts();
            if resident.process().status != ProcessStatus::TrapWaiting
                || resident.process().pending_trap.is_some()
            {
                return false;
            }
            let busy_port_wait = resident.process().busy_port_wait;
            if busy_port_wait.is_some()
                && !matches!(
                    terminal,
                    ResumeContextTerminal::Continued
                        | ResumeContextTerminal::Failed
                        | ResumeContextTerminal::Unattempted
                )
            {
                return false;
            }
            let direct_process_bif = match task
                .interp
                .validate_parked_direct_process_bif_resume(terminal)
            {
                Ok(present) => present,
                Err(_) => return false,
            };
            match terminal {
                ResumeContextTerminal::Returned => {
                    if task.interp.has_resident_exception() {
                        return false;
                    }
                }
                ResumeContextTerminal::Raised => {
                    if !task.interp.has_resident_exception() {
                        return false;
                    }
                }
                ResumeContextTerminal::Continued => {
                    if task.interp.has_resident_exception()
                        || if let Some(wait) = busy_port_wait {
                            match wait {
                                dreamvm_error::BusyPortWait::Send(request) => {
                                    task.interp.resume_busy_port_send(request).is_err()
                                }
                                dreamvm_error::BusyPortWait::Command(request) => {
                                    match task.pending_resident_materialization.as_mut() {
                                        Some(
                                            crate::task::PendingResidentMaterialization::PortHome(
                                                pending,
                                            ),
                                        ) => !pending.finish_busy_command(request, false),
                                        _ => true,
                                    }
                                }
                            }
                        } else if direct_process_bif {
                            !task.interp.finish_parked_rustler_call_resume()
                        } else {
                            !task.interp.finish_parked_trace_admission()
                                && !task.interp.finish_parked_regex_resume()
                        }
                    {
                        return false;
                    }
                }
                ResumeContextTerminal::Failed | ResumeContextTerminal::Unattempted => {
                    if let Some(wait) = busy_port_wait {
                        match wait {
                            dreamvm_error::BusyPortWait::Send(request) => {
                                let _ = task.interp.resume_busy_port_send(request);
                            }
                            dreamvm_error::BusyPortWait::Command(request) => {
                                if let Some(
                                    crate::task::PendingResidentMaterialization::PortHome(pending),
                                ) = task.pending_resident_materialization.as_mut()
                                {
                                    let _ = pending.finish_busy_command(request, true);
                                }
                            }
                        }
                    }
                    task.interp.retire_failed_parked_yielding_bif();
                    task.interp.retire_failed_parked_rustler_call();
                    if task.interp.has_resident_exception() {
                        return false;
                    }
                    let owner_nil = heap_scope.nil();
                    let (metadata, value) = match system_limit
                        .as_ref()
                        .and_then(|atom| heap_scope.atom(atom).ok())
                    {
                        Some(value) => (
                            ResidentExceptionInstallMetadata::resume_system_limit(),
                            value,
                        ),
                        None => (
                            ResidentExceptionInstallMetadata::resume_emergency_nil(),
                            owner_nil,
                        ),
                    };
                    task.interp.install_resident_exception(
                        metadata.finish_owner_minted_value(value, owner_nil),
                    );
                }
            }
            if direct_process_bif {
                let _ = task.interp.finish_parked_direct_process_bif_resume();
            }
            resident.process_mut().busy_port_wait = None;
            resident.process_mut().synchronous_port_call = false;
            resident.process_mut().status = ProcessStatus::Runnable;
            true
        });
        match settled {
            Ok(true) => lease.finish_queued(false),
            Ok(false) | Err(_) => {
                lease
                    .restore_origin()
                    .expect("an unsettled trap terminal restores its exact origin");
                false
            }
        }
    }

    /// Accept and settle one selected system task under a taskless heap owner.
    #[cfg(feature = "beam")]
    #[allow(
        clippy::too_many_arguments,
        reason = "the original signal and service inputs remain explicit"
    )]
    pub(crate) fn serve_taskless_system_task(
        &mut self,
        pid: &DreamPid,
        requester: DreamPid,
        request_id: dreamvm_process::ResidentSignalRoot,
        kind: SystemTaskKind,
        allow_completion: bool,
        signal_outer_count_units: u64,
        ports: Option<&mut dreamvm_port::PortTable>,
    ) -> SelectedSystemTaskService {
        // Fold later GC signals without changing the collection already
        // retained by this exact task. Continue folding so fatal signals behind
        // the request can still retire the same owner and its pending replies.
        let gc_purpose_live = self.has_pending_gc_purpose(pid);
        let defer_collection =
            gc_purpose_live && matches!(kind, SystemTaskKind::GarbageCollect { .. });
        let accepted = self
            .with_resident_mut(pid, |process| {
                process.accept_selected_taskless_system_task(
                    requester,
                    request_id,
                    kind,
                    defer_collection,
                );
                // This queued carrier is the OTP RPC route. Its callback
                // reports one reduction before the task's later GC/code work.
                process.add_signal_count_units(4 + signal_outer_count_units);
            })
            .is_some();
        if !accepted {
            return SelectedSystemTaskService::Completed;
        }
        if gc_purpose_live {
            return SelectedSystemTaskService::Completed;
        }
        if !allow_completion {
            return SelectedSystemTaskService::Retry;
        }
        self.complete_taskless_selected_system_tasks_with_ports(pid, ports)
    }

    /// Reply to internal code checks on opaque owners with no BEAM frames.
    ///
    /// These requests carry prebuilt root-free replies. They need no access to
    /// the Rust host or fiber heap, and must not request taskless root authority.
    #[cfg(feature = "beam")]
    pub(crate) fn complete_native_internal_code_checks(
        &mut self,
        pid: &DreamPid,
    ) -> SelectedSystemTaskService {
        assert!(matches!(
            self.resident_execution_kind(pid),
            Some(ResidentExecutionKind::RustHost | ResidentExecutionKind::Fiber)
        ));
        let requests = self.with_resident_mut(pid, |process| {
            let mut prepared = process.prepare_internal_system_code_check_modules().ok()?;
            if prepared.is_empty()
                || process.has_pending_system_gc()
                || prepared.iter().any(|(_, predecessors)| *predecessors != 0)
            {
                return None;
            }
            Some(process.drain_pending_internal_system_code_checks(&mut prepared))
        });
        let Some(Some(requests)) = requests else {
            return SelectedSystemTaskService::Retry;
        };
        let mut first = None;
        for request in requests {
            let publication = self.with_resident_owner(|context| {
                ResidentCallbackContext::publish_process_liveness_reply(
                    context,
                    request.reply,
                    false,
                )
            });
            retain_first_panic(publication.map(|_| ()), &mut first);
        }
        match first {
            Some(incident) => SelectedSystemTaskService::Contained(incident),
            None => SelectedSystemTaskService::Completed,
        }
    }

    /// Advance the resident-owned taskless GC purpose through its original trace edges.
    #[cfg(feature = "beam")]
    pub(crate) fn advance_taskless_system_gc(
        &mut self,
        pid: &DreamPid,
        mut ports: Option<&mut dreamvm_port::PortTable>,
        literal_release: bool,
    ) -> Result<(), SelectedSystemTaskService> {
        use crate::run_loop::{
            PendingGc, PendingSelectedGcPhase as Phase, PendingSystemTaskGc,
            PendingSystemTaskGcPurpose as Purpose,
        };
        if !self.has_pending_gc_purpose(pid) {
            let vm_present = self.vm_registries.is_some();
            let Ok((state, residents, _absence)) = self.split_resident_gc_owner(pid) else {
                return Err(SelectedSystemTaskService::Retry);
            };
            let Some(mut lease) = residents.lease_pid(pid).ok().flatten() else {
                return Ok(());
            };
            let generation = lease.address().directory_generation();
            let initialize =
                crate::resident_store::taskless_gc_callback(|process, heap, _store| {
                    if !literal_release {
                        let requests = process.prepare_selected_pending_system_gc().ok()?;
                        if requests.is_empty() {
                            return Some(None);
                        }
                    }
                    let mode = process.flags.gc_request?;
                    let observation = heap.observation();
                    let kind = if !literal_release
                        && mode == dreamvm_process::GcRequest::Minor
                        && observation.minor_gcs < observation.max_minor_gcs
                    {
                        dreamvm_term::RegionSetCollectionKind::Minor
                    } else {
                        dreamvm_term::RegionSetCollectionKind::Full
                    };
                    let request = dreamvm_gc::ProcessRegionCollectionRequest {
                        kind,
                        min_heap_size: process.flags.min_heap_size,
                        capacity: dreamvm_gc::ProcessRegionCollectionCapacity::default(),
                        max_heap: dreamvm_gc::ProcessRegionMaxHeapPolicy {
                            limit: process.flags.max_heap_size,
                            kill: process.flags.max_heap_size_kill,
                            include_shared_binaries: process
                                .flags
                                .max_heap_size_include_shared_binaries,
                            off_heap_mailbox: process.message_queue_data_off_heap(),
                            check_minor_before_full: false,
                        },
                    };
                    let info =
                        crate::run_loop::selected_gc_trace_info(heap.gc_info_observation(), 0, 0);
                    let traced = vm_present
                        && process.flags.effective_trace_flags() & dreamvm_trace::flags::TRACE_GC
                            != 0;
                    Some(Some(PendingSystemTaskGc {
                        purpose: if literal_release {
                            Purpose::NativeLiteralRelease
                        } else {
                            Purpose::Requests
                        },
                        requested_mode: mode,
                        start_info: (!traced).then_some(info),
                        generation,
                        x_extent: 0,
                        y_extent: 0,
                        trace: None,
                        phase: Some(if traced {
                            Phase::CaptureStart(request)
                        } else {
                            Phase::Start(request)
                        }),
                    }))
                });
            let initial = if literal_release {
                lease.with_taskless_literal_release_scope(initialize)
            } else {
                lease.with_taskless_gc_scope(initialize)
            };
            let Ok(Some(initial)) = initial else {
                let _ = lease.restore_origin();
                return Err(SelectedSystemTaskService::Retry);
            };
            if let Some(pending) = initial {
                let mut seat = match lease.body_mut().pending_gc.take() {
                    Some(seat) => seat,
                    None => {
                        let mut values = Vec::new();
                        if values.try_reserve_exact(1).is_err() {
                            let _ = lease.restore_origin();
                            return Err(SelectedSystemTaskService::Retry);
                        }
                        values.push(None);
                        values
                            .into_boxed_slice()
                            .try_into()
                            .unwrap_or_else(|_| unreachable!("one admitted GC seat"))
                    }
                };
                assert!(seat[0].is_none(), "the original GC seat is empty");
                seat[0] = Some(PendingGc::SystemTask(pending));
                lease.body_mut().pending_gc = Some(seat);
            }
            lease
                .restore_origin()
                .expect("taskless GC initialization restores the original owner");
            let _ = state;
            if !self.has_pending_gc_purpose(pid) {
                return Ok(());
            }
        }

        loop {
            let trace_pending = self
                .with_gc_seat(pid, |seat| {
                    let Some(PendingGc::SystemTask(pending)) =
                        seat.as_ref().and_then(|seat| seat[0].as_ref())
                    else {
                        return false;
                    };
                    matches!(pending.phase, Some(Phase::CaptureStart(_)))
                        || pending.trace.as_ref().is_some_and(|trace| {
                            trace
                                .prepared
                                .as_ref()
                                .is_none_or(|prepared| prepared.cursor != prepared.events.len())
                        })
                })
                .unwrap_or(false);
            if trace_pending {
                let Some(port_table) = ports.as_deref_mut() else {
                    return Err(SelectedSystemTaskService::Retry);
                };
                match self.advance_pending_gc_start_trace(pid, port_table) {
                    Some(Ok((_, Ok(())))) => continue,
                    Some(Ok((_, Err(incident)))) => {
                        return Err(SelectedSystemTaskService::Contained(incident));
                    }
                    _ => return Err(SelectedSystemTaskService::Retry),
                }
            }
            let terminal = self
                .with_gc_seat(pid, |seat| {
                    let Some(PendingGc::SystemTask(pending)) =
                        seat.as_ref().and_then(|seat| seat[0].as_ref())
                    else {
                        return None;
                    };
                    match pending.phase {
                        Some(Phase::Completed {
                            retirement_incident,
                            ..
                        }) => Some((false, retirement_incident)),
                        Some(Phase::Refused) => Some((true, false)),
                        _ => None,
                    }
                })
                .flatten();
            if let Some((kill, retirement_incident)) = terminal {
                if kill {
                    self.exit_process(pid, ExitReason::Killed);
                    return Err(SelectedSystemTaskService::Completed);
                }
                if literal_release {
                    if retirement_incident {
                        tracing::error!(target: "dreamvm_sched::rust_host", "taskless collection committed after contained owner retirement panic");
                    }
                    let seat = self.with_gc_seat_mut(pid, |seat| seat.take()).flatten();
                    if let Some(incident) = seat.and_then(retire_selected_send_values) {
                        return Err(SelectedSystemTaskService::Contained(incident));
                    }
                }
                return Ok(());
            }
            let accounting = Arc::clone(&self.gc_accounting);
            let metrics = self
                .vm_registries
                .as_ref()
                .map(|vm| Arc::clone(&vm.runtime_metrics));
            let Ok((state, residents, absence, gc_scratch)) =
                self.split_resident_gc_owner_with_scratch(pid)
            else {
                return Err(SelectedSystemTaskService::Retry);
            };
            let Some(mut lease) = residents.lease_pid(pid).ok().flatten() else {
                return Err(SelectedSystemTaskService::Retry);
            };
            let mut seat = lease
                .body_mut()
                .pending_gc
                .take()
                .expect("taskless GC retains its resident seat");
            let term_lease = state.term_domain_lease();
            let advance = crate::resident_store::taskless_gc_callback(
                |process, mut heap, store| {
                    let Some(PendingGc::SystemTask(pending)) = seat[0].as_mut() else {
                        return false;
                    };
                    let phase = pending.phase.take().expect("taskless GC retains its phase");
                    let admission = match phase {
                    Phase::Start(request) => dreamvm_gc::ProcessRegionCollectionAdmission::Prepare(request),
                    Phase::Admission(admission) => admission,
                    Phase::Max(deferred) if deferred.stage == dreamvm_gc::ProcessRegionCollectionAdmissionStage::MinorBeforeFull => {
                        let mut info = pending.start_info.expect("admitted GC retains start info");
                        info.values[0] = 0;
                        info.values[1] = info.values[1].saturating_add(deferred.admission.extra_old_words);
                        if let Some(trace) = &mut pending.trace { trace.finish_collection(info); }
                        pending.phase = Some(Phase::MinorEnd(deferred));
                        return true;
                    }
                    Phase::MinorEnd(deferred) => {
                        let mut info = pending.start_info.expect("admitted GC retains start info");
                        info.values[1] = info.values[1].saturating_add(deferred.admission.extra_old_words);
                        if let Some(trace) = &mut pending.trace { trace.start_major_collection(info); }
                        pending.phase = Some(Phase::MajorStart(deferred));
                        return true;
                    }
                    Phase::Max(deferred) | Phase::MajorStart(deferred) => dreamvm_gc::ProcessRegionCollectionAdmission::Resume(deferred),
                    other => { pending.phase = Some(other); return false; }
                };
                    let off_heap = process.message_queue_data_off_heap();
                    let plan = RootCountPlan::taskless(process);
                    let scope = RootScope::split_taskless(
                        process,
                        TasklessResidentRootAuthorities {
                            state: state.gc_root_authorities(),
                            store,
                        },
                        TasklessNativeOwnerAuthority {
                            absence: absence.reborrow(),
                        },
                    );
                    let inventory = RunningRootInventory::new(scope, plan);
                    let mut zero = None;
                    let outcome = heap.collect_region_roots_with_scratch(
                        term_lease,
                        None,
                        admission,
                        gc_scratch,
                        |admission| {
                            let inventory = inventory.admit(admission)?;
                            let excluded =
                                off_heap.then(|| inventory.selected_mailbox_root_range());
                            let (roots, zero_roots, post) =
                                inventory.into_process_region_collection_parts();
                            zero = Some(zero_roots);
                            Ok::<_, crate::root_inventory::RootInventoryAdmissionError>((
                                roots, post, excluded,
                            ))
                        },
                    );
                    drop(zero);
                    match outcome {
                        Err((admission, _)) => {
                            pending.phase = Some(Phase::Admission(admission));
                            false
                        }
                        Ok(dreamvm_gc::ProcessRegionCollectionOutcome::Deferred(deferred)) => {
                            if deferred.admission.total_words > deferred.admission.limit {
                                let mut info =
                                    pending.start_info.expect("admitted GC retains start info");
                                info.values[1] = info.values[1]
                                    .saturating_add(deferred.admission.extra_old_words);
                                info.values[2] = info.values[2]
                                    .saturating_add(deferred.admission.extra_young_words);
                                if let Some(trace) = &mut pending.trace {
                                    trace.max_heap_size(info);
                                }
                                if process.flags.max_heap_size_error_logger {
                                    tracing::error!(
                                        total_heap_words = deferred.admission.total_words,
                                        limit_words = deferred.admission.limit,
                                        kill = deferred.admission.kill,
                                        "max_heap_size limit reached"
                                    );
                                }
                                if deferred.admission.kill {
                                    process.transition_to_exiting(
                                        dreamvm_process::ExitStatusReason { is_normal: false },
                                    );
                                    process.pending_trap = None;
                                    pending.phase = Some(Phase::Refused);
                                    return true;
                                }
                            }
                            pending.phase = Some(Phase::Max(deferred));
                            true
                        }
                        Ok(dreamvm_gc::ProcessRegionCollectionOutcome::Completed(commit)) => {
                            process.take_gc_request();
                            process.inbox.collection_completed(off_heap);
                            if literal_release {
                                process.set_persistent_literal_release_native_phase(
                                    dreamvm_process::PersistentLiteralReleaseNativePhase::Copy {
                                        max_heap_reported: false,
                                    },
                                );
                            }
                            let reductions = (commit.reduction_cost as u64).saturating_mul(
                                dreamvm_interp::LatencyPolicy::COST_MULTIPLIER_NUMERATOR as u64,
                            )
                                / dreamvm_interp::LatencyPolicy::COST_MULTIPLIER_DENOMINATOR as u64;
                            process.reductions = process.reductions.saturating_add(reductions);
                            if let Some(metrics) = &metrics {
                                metrics.add_reductions(reductions);
                            }
                            accounting.record(commit.reclaimed_words);
                            if let Some(trace) = &mut pending.trace {
                                let after = commit.gc_trace_observation(heap.gc_info_observation());
                                trace.finish_collection(crate::run_loop::selected_gc_trace_info(
                                    after,
                                    0,
                                    commit.reclaimed_words,
                                ));
                            }
                            pending.phase = Some(Phase::Completed {
                                reductions: u32::try_from(reductions).unwrap_or(u32::MAX),
                                retirement_incident: commit.retirement_incident,
                            });
                            true
                        }
                    }
                },
            );
            let advanced = if literal_release {
                lease.with_taskless_literal_release_scope(advance)
            } else {
                lease.with_taskless_gc_scope(advance)
            };
            lease.body_mut().pending_gc = Some(seat);
            lease
                .restore_origin()
                .expect("taskless GC restores its original resident");
            if !matches!(advanced, Ok(true)) {
                return Err(SelectedSystemTaskService::Retry);
            }
        }
    }

    pub(crate) fn advance_rust_host_gc(
        &mut self,
        pid: &DreamPid,
        mut ports: Option<&mut dreamvm_port::PortTable>,
        literal_release: bool,
    ) -> Result<(), SelectedSystemTaskService> {
        use crate::run_loop::{
            PendingGc, PendingSelectedGcPhase as Phase, PendingSystemTaskGc,
            PendingSystemTaskGcPurpose as Purpose,
        };
        let Some((directory, key)) = self.host_attachments.active_identity(pid) else {
            return Err(SelectedSystemTaskService::Retry);
        };
        if self.has_pending_gc_purpose(pid) {
            let same_purpose = self
                .with_gc_seat(pid, |seat| {
                    matches!(seat.as_ref().and_then(|seat| seat[0].as_ref()),
                    Some(PendingGc::SystemTask(pending)) if
                        matches!((&pending.purpose, literal_release),
                            (Purpose::NativeLiteralRelease, true) | (Purpose::NativeHost, false)))
                })
                .unwrap_or(false);
            if !same_purpose {
                return Err(SelectedSystemTaskService::Retry);
            }
        }
        if !self.has_pending_gc_purpose(pid) {
            let vm_present = self.vm_registries.is_some();
            let Ok((state, residents, _native_owner)) = self.split_rust_host_gc_owner(
                pid,
                directory,
                crate::host_attachment::RustHostEffectPurpose::Live,
            ) else {
                return Err(SelectedSystemTaskService::Retry);
            };
            let Some(mut lease) = residents.lease_pid(pid).ok().flatten() else {
                return Ok(());
            };
            let generation = lease.address().directory_generation();
            let initialize = crate::resident_store::rust_host_gc_callback(
                |process: &mut dreamvm_process::Process,
                 heap: dreamvm_gc::ProcessTermScope<'_>,
                 _store| {
                    if process.has_deferred_message_builders()
                        || matches!(
                            process.status,
                            ProcessStatus::Exiting(_) | ProcessStatus::Exited
                        )
                        // Admission already gives this front release priority,
                        // even before its original dependency becomes ready.
                        || (!literal_release && process.has_pending_persistent_literal_release())
                    {
                        return Some(None);
                    }
                    let mode = process.flags.gc_request?;
                    let observation = heap.observation();
                    let kind = if !literal_release
                        && mode == dreamvm_process::GcRequest::Minor
                        && observation.minor_gcs < observation.max_minor_gcs
                    {
                        dreamvm_term::RegionSetCollectionKind::Minor
                    } else {
                        dreamvm_term::RegionSetCollectionKind::Full
                    };
                    let request = dreamvm_gc::ProcessRegionCollectionRequest {
                        kind,
                        min_heap_size: process.flags.min_heap_size,
                        capacity: dreamvm_gc::ProcessRegionCollectionCapacity::new(
                            super::rust_host::RUST_HOST_GC_RESERVED_WORDS,
                            super::rust_host::RUST_HOST_GC_RESERVED_WORDS,
                            0,
                        ),
                        max_heap: dreamvm_gc::ProcessRegionMaxHeapPolicy {
                            limit: process.flags.max_heap_size,
                            kill: process.flags.max_heap_size_kill,
                            include_shared_binaries: process
                                .flags
                                .max_heap_size_include_shared_binaries,
                            off_heap_mailbox: process.message_queue_data_off_heap(),
                            check_minor_before_full: false,
                        },
                    };
                    let info =
                        crate::run_loop::selected_gc_trace_info(heap.gc_info_observation(), 0, 0);
                    let traced = vm_present
                        && process.flags.effective_trace_flags() & dreamvm_trace::flags::TRACE_GC
                            != 0;
                    Some(Some(PendingSystemTaskGc {
                        purpose: if literal_release {
                            Purpose::NativeLiteralRelease
                        } else {
                            Purpose::NativeHost
                        },
                        requested_mode: mode,
                        start_info: (!traced).then_some(info),
                        generation,
                        x_extent: 0,
                        y_extent: 0,
                        trace: None,
                        phase: Some(if traced {
                            Phase::CaptureStart(request)
                        } else {
                            Phase::Start(request)
                        }),
                    }))
                },
            );
            let initial = if literal_release {
                lease.with_rust_host_literal_release_scope(key, initialize)
            } else {
                lease.with_rust_host_gc_scope(key, initialize)
            };
            let Ok(Some(initial)) = initial else {
                let _ = lease.restore_origin();
                return Err(SelectedSystemTaskService::Retry);
            };
            if let Some(pending) = initial {
                let mut seat = match lease.body_mut().pending_gc.take() {
                    Some(seat) => seat,
                    None => {
                        let mut values = Vec::new();
                        if values.try_reserve_exact(1).is_err() {
                            let _ = lease.restore_origin();
                            return Err(SelectedSystemTaskService::Retry);
                        }
                        values.push(None);
                        values
                            .into_boxed_slice()
                            .try_into()
                            .unwrap_or_else(|_| unreachable!("one admitted GC seat"))
                    }
                };
                assert!(seat[0].is_none(), "the original GC seat is empty");
                seat[0] = Some(PendingGc::SystemTask(pending));
                lease.body_mut().pending_gc = Some(seat);
            }
            lease
                .restore_origin()
                .expect("Rust host GC initialization restores the original owner");
            let _ = state;
            if !self.has_pending_gc_purpose(pid) {
                return Ok(());
            }
        }

        loop {
            let trace_pending = self
                .with_gc_seat(pid, |seat| {
                    let Some(PendingGc::SystemTask(pending)) =
                        seat.as_ref().and_then(|seat| seat[0].as_ref())
                    else {
                        return false;
                    };
                    matches!(pending.phase, Some(Phase::CaptureStart(_)))
                        || pending.trace.as_ref().is_some_and(|trace| {
                            trace
                                .prepared
                                .as_ref()
                                .is_none_or(|prepared| prepared.cursor != prepared.events.len())
                        })
                })
                .unwrap_or(false);
            if trace_pending {
                let Some(port_table) = ports.as_deref_mut() else {
                    return Err(SelectedSystemTaskService::Retry);
                };
                match self.advance_pending_gc_start_trace(pid, port_table) {
                    Some(Ok((_, Ok(())))) => continue,
                    Some(Ok((_, Err(incident)))) => {
                        return Err(SelectedSystemTaskService::Contained(incident));
                    }
                    _ => return Err(SelectedSystemTaskService::Retry),
                }
            }
            let terminal = self
                .with_gc_seat(pid, |seat| {
                    let Some(PendingGc::SystemTask(pending)) =
                        seat.as_ref().and_then(|seat| seat[0].as_ref())
                    else {
                        return None;
                    };
                    match pending.phase {
                        Some(Phase::Completed {
                            retirement_incident,
                            ..
                        }) => Some((false, retirement_incident)),
                        Some(Phase::Refused) => Some((true, false)),
                        _ => None,
                    }
                })
                .flatten();
            if let Some((kill, retirement_incident)) = terminal {
                if kill {
                    self.exit_process(pid, ExitReason::Killed);
                    return Err(SelectedSystemTaskService::Completed);
                }
                if retirement_incident {
                    tracing::error!(target: "dreamvm_sched::rust_host", "host collection committed after contained owner retirement panic");
                }
                {
                    let seat = self.with_gc_seat_mut(pid, |seat| seat.take()).flatten();
                    if let Some(incident) = seat.and_then(retire_selected_send_values) {
                        return Err(SelectedSystemTaskService::Contained(incident));
                    }
                }
                return Ok(());
            }
            let accounting = Arc::clone(&self.gc_accounting);
            let metrics = self
                .vm_registries
                .as_ref()
                .map(|vm| Arc::clone(&vm.runtime_metrics));
            let Ok((state, residents, native_owner, gc_scratch)) = self
                .split_rust_host_gc_owner_with_collection_scratch(
                    pid,
                    directory,
                    crate::host_attachment::RustHostEffectPurpose::Live,
                )
            else {
                return Err(SelectedSystemTaskService::Retry);
            };
            let Some(mut lease) = residents.lease_pid(pid).ok().flatten() else {
                return Err(SelectedSystemTaskService::Retry);
            };
            let mut seat = lease
                .body_mut()
                .pending_gc
                .take()
                .expect("Rust host GC retains its resident seat");
            let term_lease = state.term_domain_lease();
            let advance = crate::resident_store::rust_host_gc_callback(
                |process: &mut dreamvm_process::Process,
                 mut heap: dreamvm_gc::ProcessTermScope<'_>,
                 store| {
                    let Some(PendingGc::SystemTask(pending)) = seat[0].as_mut() else {
                        return false;
                    };
                    let phase = pending
                        .phase
                        .take()
                        .expect("Rust host GC retains its phase");
                    let admission = match phase {
                    Phase::Start(request) => dreamvm_gc::ProcessRegionCollectionAdmission::Prepare(request),
                    Phase::Admission(admission) => admission,
                    Phase::Max(deferred) if deferred.stage == dreamvm_gc::ProcessRegionCollectionAdmissionStage::MinorBeforeFull => {
                        let mut info = pending.start_info.expect("admitted GC retains start info");
                        info.values[0] = 0;
                        info.values[1] = info.values[1].saturating_add(deferred.admission.extra_old_words);
                        if let Some(trace) = &mut pending.trace { trace.finish_collection(info); }
                        pending.phase = Some(Phase::MinorEnd(deferred));
                        return true;
                    }
                    Phase::MinorEnd(deferred) => {
                        let mut info = pending.start_info.expect("admitted GC retains start info");
                        info.values[1] = info.values[1].saturating_add(deferred.admission.extra_old_words);
                        if let Some(trace) = &mut pending.trace { trace.start_major_collection(info); }
                        pending.phase = Some(Phase::MajorStart(deferred));
                        return true;
                    }
                    Phase::Max(deferred) | Phase::MajorStart(deferred) => dreamvm_gc::ProcessRegionCollectionAdmission::Resume(deferred),
                    other => { pending.phase = Some(other); return false; }
                };
                    let off_heap = process.message_queue_data_off_heap();
                    let plan = RootCountPlan::rust_host(process);
                    let scope = RootScope::split_rust_host(
                        process,
                        RustHostResidentRootAuthorities {
                            state: state.gc_root_authorities(),
                            store,
                        },
                        native_owner.reborrow(),
                    );
                    let inventory = RustHostRootInventory::new(scope, plan);
                    let mut zero = None;
                    let outcome = heap.collect_region_roots_with_scratch(
                        term_lease,
                        None,
                        admission,
                        gc_scratch,
                        |admission| {
                            let inventory = inventory.admit(admission)?;
                            let excluded =
                                off_heap.then(|| inventory.selected_mailbox_root_range());
                            let (roots, zero_roots, post) =
                                inventory.into_process_region_collection_parts();
                            zero = Some(zero_roots);
                            Ok::<_, crate::root_inventory::RootInventoryAdmissionError>((
                                roots, post, excluded,
                            ))
                        },
                    );
                    drop(zero);
                    match outcome {
                        Err((admission, _)) => {
                            pending.phase = Some(Phase::Admission(admission));
                            false
                        }
                        Ok(dreamvm_gc::ProcessRegionCollectionOutcome::Deferred(deferred)) => {
                            if deferred.admission.total_words > deferred.admission.limit {
                                let mut info =
                                    pending.start_info.expect("admitted GC retains start info");
                                info.values[1] = info.values[1]
                                    .saturating_add(deferred.admission.extra_old_words);
                                info.values[2] = info.values[2]
                                    .saturating_add(deferred.admission.extra_young_words);
                                if let Some(trace) = &mut pending.trace {
                                    trace.max_heap_size(info);
                                }
                                if process.flags.max_heap_size_error_logger {
                                    tracing::error!(
                                        total_heap_words = deferred.admission.total_words,
                                        limit_words = deferred.admission.limit,
                                        kill = deferred.admission.kill,
                                        "max_heap_size limit reached"
                                    );
                                }
                                if deferred.admission.kill {
                                    process.transition_to_exiting(
                                        dreamvm_process::ExitStatusReason { is_normal: false },
                                    );
                                    process.pending_trap = None;
                                    pending.phase = Some(Phase::Refused);
                                    return true;
                                }
                            }
                            pending.phase = Some(Phase::Max(deferred));
                            true
                        }
                        Ok(dreamvm_gc::ProcessRegionCollectionOutcome::Completed(commit)) => {
                            process.take_gc_request();
                            process.inbox.collection_completed(off_heap);
                            if literal_release {
                                process.set_persistent_literal_release_native_phase(
                                    dreamvm_process::PersistentLiteralReleaseNativePhase::Copy {
                                        max_heap_reported: false,
                                    },
                                );
                            }
                            let reductions = (commit.reduction_cost as u64).saturating_mul(
                                dreamvm_interp::LatencyPolicy::COST_MULTIPLIER_NUMERATOR as u64,
                            )
                                / dreamvm_interp::LatencyPolicy::COST_MULTIPLIER_DENOMINATOR as u64;
                            process.reductions = process.reductions.saturating_add(reductions);
                            if let Some(metrics) = &metrics {
                                metrics.add_reductions(reductions);
                            }
                            accounting.record(commit.reclaimed_words);
                            if let Some(trace) = &mut pending.trace {
                                let after = commit.gc_trace_observation(heap.gc_info_observation());
                                trace.finish_collection(crate::run_loop::selected_gc_trace_info(
                                    after,
                                    0,
                                    commit.reclaimed_words,
                                ));
                            }
                            pending.phase = Some(Phase::Completed {
                                reductions: u32::try_from(reductions).unwrap_or(u32::MAX),
                                retirement_incident: commit.retirement_incident,
                            });
                            true
                        }
                    }
                },
            );
            let advanced = if literal_release {
                lease.with_rust_host_literal_release_scope(key, advance)
            } else {
                lease.with_rust_host_gc_scope(key, advance)
            };
            lease.body_mut().pending_gc = Some(seat);
            lease
                .restore_origin()
                .expect("Rust host GC restores its original resident");
            if !matches!(advanced, Ok(true)) {
                return Err(SelectedSystemTaskService::Retry);
            }
        }
    }

    /// Complete every accepted taskless system task under exact taskless roots.
    #[cfg(feature = "beam")]
    #[cfg(test)]
    pub(crate) fn complete_taskless_selected_system_tasks(
        &mut self,
        pid: &DreamPid,
    ) -> SelectedSystemTaskService {
        self.complete_taskless_selected_system_tasks_with_ports(pid, None)
    }

    pub(crate) fn complete_taskless_selected_system_tasks_with_ports(
        &mut self,
        pid: &DreamPid,
        ports: Option<&mut dreamvm_port::PortTable>,
    ) -> SelectedSystemTaskService {
        if let Err(service) = self.advance_taskless_system_gc(pid, ports, false) {
            return service;
        }
        let retirement_incident = self
            .with_gc_seat(pid, |seat| {
                match seat.as_ref().and_then(|seat| seat[0].as_ref()) {
                    Some(crate::run_loop::PendingGc::SystemTask(pending)) => matches!(
                        pending.phase,
                        Some(crate::run_loop::PendingSelectedGcPhase::Completed {
                            retirement_incident: true,
                            ..
                        })
                    ),
                    _ => false,
                }
            })
            .unwrap_or(false);
        let Ok((state, residents, absence)) = self.split_resident_gc_owner(pid) else {
            return SelectedSystemTaskService::Retry;
        };
        let Some(mut lease) = residents
            .lease_pid(pid)
            .expect("taskless system-task completion observes coherent authority")
        else {
            return SelectedSystemTaskService::Completed;
        };
        let term_lease = state.term_domain_lease();
        let mut detach_retirement = None;
        let prepared_replies =
            lease.with_taskless_gc_scope(|process, mut heap_scope, store_roots| {
                let pending_gc = process.prepare_selected_pending_system_gc().ok()?;
                let pending_code = process.prepare_selected_pending_system_code_checks().ok()?;
                let internal_modules = process.prepare_internal_system_code_check_modules().ok()?;
                let mut routes = Vec::new();
                routes
                    .try_reserve_exact(pending_gc.len().saturating_add(pending_code.len()))
                    .ok()?;
                for request in pending_gc.iter().chain(pending_code.iter()) {
                    routes.push(
                        state
                            .prepare_resident_delivery_route(&request.requester)
                            .ok()?,
                    );
                }
                let mut roots = Vec::new();
                roots
                    .try_reserve_exact(pending_gc.len().saturating_add(pending_code.len()))
                    .ok()?;
                roots.extend(
                    pending_gc
                        .iter()
                        .chain(pending_code.iter())
                        .map(|request| request.request_id),
                );
                if roots.is_empty() {
                    return Some((pending_gc, pending_code, internal_modules, Vec::new()));
                }
                let plan = RootCountPlan::taskless(process);
                let authorities = TasklessResidentRootAuthorities {
                    state: state.gc_root_authorities(),
                    store: store_roots,
                };
                let scope = RootScope::split_taskless(
                    process,
                    authorities,
                    TasklessNativeOwnerAuthority {
                        absence: absence.reborrow(),
                    },
                );
                let inventory = RunningRootInventory::new(scope, plan);
                let ids = heap_scope
                    .detach_owned_term_cohort(term_lease, &roots, &mut detach_retirement)
                    .result
                    .ok()?;
                #[allow(
                    clippy::drop_non_drop,
                    reason = "the complete lexical root proof ends before its resident owners resume access"
                )]
                drop(inventory);
                let mut ids = ids.into_terms();
                let mut deliveries = Vec::new();
                deliveries.try_reserve_exact(roots.len()).ok()?;
                for (request, route) in pending_gc.iter().chain(pending_code.iter()).zip(routes) {
                    let id = ids.next()?;
                    let result = matches!(request.kind, SystemTaskKind::GarbageCollect { .. });
                    deliveries.push(
                        route
                            .map(|route| route.prepare_system_task_reply(id, &request.kind, result))
                            .transpose()
                            .ok()?,
                    );
                }
                if ids.next().is_some() {
                    return None;
                }
                Some((pending_gc, pending_code, internal_modules, deliveries))
            });
        lease
            .restore_origin()
            .expect("taskless system-task preparation restores resident membership");
        if let Some(cancellation) = detach_retirement.take()
            && let Err(payload) = cancellation.retire()
        {
            return SelectedSystemTaskService::Contained(payload);
        }
        let Ok(Some((pending_gc, pending_code, mut internal_modules, deliveries))) =
            prepared_replies
        else {
            return SelectedSystemTaskService::Retry;
        };
        let Some(mut lease) = residents
            .lease_pid(pid)
            .expect("taskless system-task completion reacquires coherent authority")
        else {
            return SelectedSystemTaskService::Retry;
        };
        let gc_count = pending_gc.len();
        let prepared = lease.with_taskless_gc_scope(|process, _heap_scope, _store_roots| {
            process.commit_selected_pending_system_gc(&pending_gc);
            process.commit_selected_pending_system_code_checks(&pending_code);
            let internal = process.drain_pending_internal_system_code_checks(&mut internal_modules);
            debug_assert_eq!(internal.len(), internal_modules.len());
            internal
        });
        lease
            .restore_origin()
            .expect("taskless system-task completion restores resident membership");
        let Ok(internal) = prepared else {
            return SelectedSystemTaskService::Retry;
        };
        let mut context = ResidentCallbackContext {
            state,
            residents: ResidentAccess::Unleased(residents),
            current_disposition: &Cell::new(CurrentLeaseDisposition::Restore),
            pending_selected_timer_delivery: None,
        };
        let mut first = None;
        let public_code_count = deliveries.len().saturating_sub(gc_count);
        let mut deliveries = deliveries.into_iter();
        for delivery in deliveries.by_ref().take(gc_count).flatten() {
            let publication =
                dreamvm_process::commit_prepared_resident_signal_delivery(&mut context, delivery)
                    .map(|_| ());
            retain_first_panic(publication, &mut first);
        }
        let mut internal = internal.into_iter().peekable();
        for (public_index, delivery) in deliveries.enumerate() {
            while internal
                .peek()
                .is_some_and(|request| request.public_predecessors() == public_index)
            {
                let request = internal.next().expect("peeked taskless internal CPC");
                let publication = ResidentCallbackContext::publish_process_liveness_reply(
                    &mut context,
                    request.reply,
                    false,
                )
                .map(|_| ());
                retain_first_panic(publication, &mut first);
            }
            if let Some(delivery) = delivery {
                let publication = dreamvm_process::commit_prepared_resident_signal_delivery(
                    &mut context,
                    delivery,
                )
                .map(|_| ());
                retain_first_panic(publication, &mut first);
            }
        }
        for request in internal {
            debug_assert_eq!(request.public_predecessors(), public_code_count);
            let publication = ResidentCallbackContext::publish_process_liveness_reply(
                &mut context,
                request.reply,
                false,
            )
            .map(|_| ());
            retain_first_panic(publication, &mut first);
        }
        let mut seat = self.with_gc_seat_mut(pid, |seat| seat.take()).flatten();
        if let Some(trace) = seat
            .as_mut()
            .and_then(|seat| seat[0].as_mut())
            .and_then(crate::run_loop::PendingGc::trace_mut)
            .and_then(Option::take)
        {
            retain_first_panic(trace.retire(), &mut first);
        }
        retain_first_panic(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(seat))),
            &mut first,
        );
        if retirement_incident {
            tracing::error!(
                target: "dreamvm_sched::system_task",
                "taskless system-task completion committed after contained retirement panic"
            );
        }
        if let Some(first) = first {
            SelectedSystemTaskService::Contained(first)
        } else {
            SelectedSystemTaskService::Completed
        }
    }

    /// Complete the oldest selected taskless process-info request.
    ///
    /// Source-bearing requests first enter the process-owned cold holder under
    /// the same resident lease. The final snapshot uses the exact taskless
    /// inventory, builds one destination graph, and detaches it before the
    /// request or reply lifecycle changes.
    #[cfg(feature = "beam")]
    pub(crate) fn complete_taskless_selected_introspect(
        &mut self,
        pid: &DreamPid,
        port_table: Option<&dreamvm_port::PortTable>,
    ) -> Result<bool, SelectedIntrospectTargetBuildFailure> {
        use dreamvm_gc::ProcessRegionOwnedTermTermBuildPreparationFailure as ImportPreparationFailure;

        let trace_vm = self.vm_registries.clone();
        let Ok((state, residents, absence)) = self.split_resident_gc_owner(pid) else {
            return Err(SelectedIntrospectTargetBuildFailure::Retry);
        };
        let Some(mut lease) = residents
            .lease_pid(pid)
            .map_err(|_| SelectedIntrospectTargetBuildFailure::Retry)?
        else {
            return Ok(false);
        };
        let term_lease = state.term_domain_lease();
        let atom_table = state.atom_table();
        let registered_name = state.registered_name(pid);
        let local_node = state.local_node();
        let mut detach_retirement = None;
        let source_preparation =
            lease.with_taskless_gc_scope(|process, mut heap_scope, store_roots| {
                let Some(request) = process
                    .rare_opt()
                    .and_then(|rare| rare.pending_introspect.first())
                else {
                    return Ok::<_, SelectedIntrospectTargetBuildFailure>(false);
                };
                if process.has_selected_taskless_introspect_source() {
                    return Ok(true);
                }
                let Some(source) = request.items.selected_owned_source() else {
                    return Ok(true);
                };
                let import_plan = PreparedTermBuildPlan::build(1, |builder, roots| {
                    let source = builder.existing(
                        roots
                            .first()
                            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                    )?;
                    builder.select_result(source)
                })
                .map_err(|_| SelectedIntrospectTargetBuildFailure::Retry)?;
                process
                    .begin_selected_taskless_introspect_source(heap_scope.nil())
                    .map_err(|_| SelectedIntrospectTargetBuildFailure::Fatal)?;
                let plan = RootCountPlan::taskless(process);
                let authorities = TasklessResidentRootAuthorities {
                    state: state.gc_root_authorities(),
                    store: store_roots,
                };
                let scope = RootScope::split_taskless(
                    process,
                    authorities,
                    TasklessNativeOwnerAuthority {
                        absence: absence.reborrow(),
                    },
                );
                let inventory = RunningRootInventory::new(scope, plan);
                let mut retained_zero_roots = None;
                let (prepared, preparation_failure) = match heap_scope
                    .prepare_same_vm_owned_term_term_build(
                        term_lease,
                        vec![source],
                        import_plan,
                        |atom: erly_symbols::Atom| atom_table.intern(atom.as_str()),
                        |admission| {
                            let inventory = inventory.admit(admission).map_err(|_| ())?;
                            let (roots, zero_roots) = inventory.into_process_region_install_parts();
                            retained_zero_roots = Some(zero_roots);
                            Ok::<_, ()>(roots)
                        },
                    ) {
                    Ok(prepared) => (Some(prepared), None),
                    Err(failure) => (None, Some(failure)),
                };
                if let Some(failure) = preparation_failure {
                    // End the complete root loan before restoring process-owned state.
                    drop(prepared);
                    drop(retained_zero_roots);
                    match failure {
                        ImportPreparationFailure::Inventory(_)
                        | ImportPreparationFailure::Build(_)
                        | ImportPreparationFailure::TermDomain(_)
                        | ImportPreparationFailure::RootScratchAllocationFailure
                        | ImportPreparationFailure::EncodeFenced => {
                            process.clear_selected_taskless_introspect_source();
                            return Err(SelectedIntrospectTargetBuildFailure::Retry);
                        }
                    }
                }
                let prepared = prepared.expect("successful preparation retains its installer");

                let retained_zero_roots = retained_zero_roots
                    .expect("a taskless introspection source import admitted its inventory");
                let commit = match prepared.install() {
                    Ok(commit) => commit,
                    Err(_) => {
                        drop(retained_zero_roots);
                        process.clear_selected_taskless_introspect_source();
                        return Err(SelectedIntrospectTargetBuildFailure::Retry);
                    }
                };
                let (built, _objects, _words, _retirement_incident) = commit.into_parts();
                drop(retained_zero_roots);
                process
                    .selected_taskless_introspect_source_partition()
                    .map_err(|_| SelectedIntrospectTargetBuildFailure::Fatal)?
                    .publish(built);
                Ok(true)
            });
        match source_preparation {
            Ok(Ok(true)) => {}
            Ok(Ok(false)) => {
                lease
                    .restore_origin()
                    .map_err(|_| SelectedIntrospectTargetBuildFailure::Fatal)?;
                return Ok(false);
            }
            Ok(Err(failure)) => {
                lease
                    .restore_origin()
                    .map_err(|_| SelectedIntrospectTargetBuildFailure::Fatal)?;
                return Err(failure);
            }
            Err(_) => {
                lease
                    .restore_origin()
                    .map_err(|_| SelectedIntrospectTargetBuildFailure::Fatal)?;
                return Err(SelectedIntrospectTargetBuildFailure::Retry);
            }
        }
        let transaction = lease.with_taskless_gc_scope(
                |process,
                 mut heap_scope,
                 store_roots|
                 -> Result<
                    Option<SelectedIntrospectCompletion>,
                    SelectedIntrospectTargetBuildFailure,
                > {
                    let Some((items, observed_status)) = process
                        .rare_opt()
                        .and_then(|rare| rare.pending_introspect.first())
                        .map(|request| {
                            (
                                request.items.clone(),
                                request.observed_status.clone().expect(
                                    "an admitted introspection request retains its target status",
                                ),
                            )
                        })
                    else {
                        return Ok(None);
                    };
                    if let dreamvm_resources::IntrospectItems::TraceInfo { session } = items {
                        let snapshot = trace_vm.as_deref().map_or(
                            Err(dreamvm_resources::ResidentTraceInfoFailure::Unavailable),
                            |vm| dreamvm_bif_erlang::trace::selected_process_trace_info_snapshot(vm, &process.pid, session),
                        );
                        let request = process.rare_mut().pending_introspect.remove(0);
                        let (reply, source) = request.select_trace_info(snapshot);
                        return Ok(Some(SelectedIntrospectCompletion::new(reply, source)));
                    }
                    let mut parsed =
                        parse_taskless_selected_introspect_request(process, &mut heap_scope, &items)
                            .map_err(|_| SelectedIntrospectTargetBuildFailure::Fatal)?;
                    let heap_observation = if crate::process_kernel::introspect::selected_process_info_requires_heap_inventory(&parsed) {
                        let off_heap = process.message_queue_data_off_heap();
                        let plan = RootCountPlan::taskless(process);
                        let roots = RootScope::split_taskless(process,
                            TasklessResidentRootAuthorities { state: state.gc_root_authorities(), store: store_roots },
                            TasklessNativeOwnerAuthority { absence: absence.reborrow() });
                        let mut zero = None;
                        let observation = heap_scope.observe_heap_with_root_inventory(term_lease, |admission| {
                            let inventory = RootInventory::admit(roots, plan, admission)?;
                            let excluded = Some((inventory.selected_mailbox_root_range(), off_heap));
                            let (roots, zero_roots, post) = inventory.into_process_region_collection_parts();
                            zero = Some(zero_roots);
                            Ok::<_, crate::root_inventory::RootInventoryAdmissionError>((roots, post, excluded))
                        });
                        drop(zero);
                        observation.map_err(|_| SelectedIntrospectTargetBuildFailure::Retry)?
                    } else { selected_process_info_heap_observation(&heap_scope, &parsed) };
                    let mut snapshot = process.selected_process_info_snapshot_fields_at(
                        heap_observation, &observed_status, selected_process_info_fields(&parsed),
                    );
                    complete_selected_introspect_snapshot(&mut snapshot, &heap_scope, &parsed, port_table, state)
                        .map_err(|_| SelectedIntrospectTargetBuildFailure::Retry)?;
                    let mut pins = std::mem::take(&mut parsed.pins);
                    let execution = dreamvm_interp::SelectedIntrospectExecutionSnapshot {
                        debugger_plan: None,
                        current: None,
                        current_location: None,
                        frames: Vec::new(),
                        backtrace: Vec::new(),
                        stack_size: 0,
                        catch_level: 0,
                        dictionary: Vec::new(),
                        label_pin: None,
                        lookup_value_pins: vec![None; parsed.keys.len()],
                    };
                    let include_messages = !snapshot.sensitive
                        && parsed.keys.iter().any(|key| {
                            matches!(key, dreamvm_interp::SelectedIntrospectParsedKey::Atom(name) if name.as_str() == "messages")
                        });
                    let include_seq_trace = parsed.keys.iter().any(|key| {
                        matches!(key, dreamvm_interp::SelectedIntrospectParsedKey::Atom(name) if name.as_str() == "sequential_trace_token")
                    });
                    let (process_pins, message_pins, seq_trace) = process
                        .selected_process_info_pins(
                            &mut heap_scope,
                            pins.len(),
                            include_messages,
                            include_seq_trace,
                        )
                        .map_err(|_| SelectedIntrospectTargetBuildFailure::Retry)?;
                    pins.extend(process_pins);
                    let (build_plan, _work_reductions) = if matches!(items, dreamvm_resources::IntrospectItems::ProcessDisplay) {
                        prepare_selected_process_display_plan("badarg").map(|plan| (plan, 0))
                    } else {
                        prepare_selected_introspect_plan(
                        parsed,
                        execution,
                        snapshot,
                        registered_name,
                        local_node,
                        message_pins,
                        seq_trace,
                        pins.len(),
                    )
                    }
                    .map_err(|_| SelectedIntrospectTargetBuildFailure::Retry)?;
                    let (detached, retirement_incident) = build_selected_introspect_result(
                        &mut heap_scope, term_lease, atom_table, build_plan, pins,
                        &mut detach_retirement,
                    )?;
                    let request = process.rare_mut().pending_introspect.remove(0);
                    let keep_source = request.reply.is_process_info_message();
                    let completion = SelectedIntrospectCompletion::from_result(request, detached);
                    if !keep_source {
                        process.clear_selected_taskless_introspect_source();
                    }
                    Ok(Some(completion.with_retirement_incident(retirement_incident)))
                },
            );
        let restored = lease.restore_origin();
        if let Some(cancellation) = detach_retirement.take()
            && let Err(incident) = cancellation.retire()
        {
            return Err(SelectedIntrospectTargetBuildFailure::Contained(incident));
        }
        let transaction = match transaction {
            Ok(transaction) => transaction,
            Err(_) => {
                return if restored.is_err() {
                    Err(SelectedIntrospectTargetBuildFailure::Fatal)
                } else {
                    Err(SelectedIntrospectTargetBuildFailure::Retry)
                };
            }
        };
        let completion = match transaction {
            Ok(Some(completion)) => Some(completion),
            Ok(None) => None,
            Err(failure) => {
                return if restored.is_err() {
                    Err(SelectedIntrospectTargetBuildFailure::Fatal)
                } else {
                    Err(failure)
                };
            }
        };
        let completion = completion
            .map(|completion| self.prepare_selected_introspect_completion(pid, completion))
            .transpose()?;
        self.retire_marked_native_callers(pid)
            .map_err(SelectedIntrospectTargetBuildFailure::Contained)?;
        let settled = completion
            .map(|completion| {
                self.with_resident_owner(|owner| {
                    commit_selected_introspect_completion(owner, completion)
                })
            })
            .transpose();
        match (restored, settled) {
            (_, Err(incident)) => Err(SelectedIntrospectTargetBuildFailure::Contained(incident)),
            (Err(_), Ok(_)) => Err(SelectedIntrospectTargetBuildFailure::Fatal),
            (Ok(()), Ok(Some(()))) => Ok(true),
            (Ok(()), Ok(None)) => Ok(false),
        }
    }

    /// Complete one selected process-info request against a parked BEAM task.
    #[cfg(feature = "beam")]
    pub(crate) fn complete_parked_selected_introspect(
        &mut self,
        process_bifs: &dreamvm_bif_erlang::ProcessBifTable,
        pid: &DreamPid,
        port_table: Option<&dreamvm_port::PortTable>,
    ) -> Result<bool, SelectedIntrospectTargetBuildFailure> {
        if self.gc_source_is_frozen(pid) {
            return Err(SelectedIntrospectTargetBuildFailure::Retry);
        }
        use dreamvm_gc::ProcessRegionOwnedTermTermBuildPreparationFailure as ImportPreparationFailure;

        let trace_vm = self.vm_registries.clone();
        let Ok((state, residents, absence)) = self.split_resident_gc_owner(pid) else {
            return Err(SelectedIntrospectTargetBuildFailure::Retry);
        };
        let Some(mut lease) = residents
            .lease_pid(pid)
            .map_err(|_| SelectedIntrospectTargetBuildFailure::Retry)?
        else {
            return Ok(false);
        };
        let term_lease = state.term_domain_lease();
        let atom_table = state.atom_table();
        let registered_name = state.registered_name(pid);
        let local_node = state.local_node();
        let mut detach_retirement = None;
        let transaction = lease
            .with_active_beam(
                |scope| -> Result<_, SelectedIntrospectTargetBuildFailure> {
                    let (task, mut heap_scope, mut store_roots, mut resident) = scope.into_parts();
                    let Some((items, observed_status)) = resident
                        .process()
                        .rare_opt()
                        .and_then(|rare| rare.pending_introspect.first())
                        .map(|request| {
                            (
                                request.items.clone(),
                                request.observed_status.clone().expect(
                                    "an admitted introspection request retains its target status",
                                ),
                            )
                        })
                    else {
                        return Ok(None);
                    };
                    if let dreamvm_resources::IntrospectItems::TraceInfo { session } = items {
                        let snapshot = trace_vm.as_deref().map_or(
                            Err(dreamvm_resources::ResidentTraceInfoFailure::Unavailable),
                            |vm| dreamvm_bif_erlang::trace::selected_process_trace_info_snapshot(vm, &resident.process().pid, session),
                        );
                        let request = resident.process_mut().rare_mut().pending_introspect.remove(0);
                        let (reply, source) = request.select_trace_info(snapshot);
                        return Ok(Some(SelectedIntrospectCompletion::new(reply, source)));
                    }
                    if !task.interp.has_resident_introspect_source()
                        && let Some(source) = items.selected_owned_source()
                    {
                        let import_plan = PreparedTermBuildPlan::build(1, |builder, roots| {
                            let source = builder.existing(
                                roots
                                    .first()
                                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                            )?;
                            builder.select_result(source)
                        })
                        .map_err(|_| SelectedIntrospectTargetBuildFailure::Retry)?;
                        task.interp
                            .begin_resident_introspect_source(heap_scope.nil())
                            .map_err(|_| SelectedIntrospectTargetBuildFailure::Fatal)?;
                        let (x_extent, y_extent) =
                            task.interp.suspended_execution_root_extents();
                        let plan = RootCountPlan::running(
                            resident.process(),
                            &task.interp,
                            x_extent,
                            y_extent, task.parked_apply_task(), );
                        let authorities = BeamResidentRootAuthorities {
                            state: state.gc_root_authorities(),
                            store: store_roots.reborrow(),
                        };
                        let mut task_roots = task.split_gc_roots();
                        let roots = RootScope::split_running(
                            resident.process_mut(),
                            &mut task_roots,
                            TaskNativeOwnerAuthority {
                                absence: absence.reborrow(),
                            },
                            x_extent,
                            y_extent,
                            authorities,
                        );
                        let inventory = RunningRootInventory::new(roots, plan);
                        let mut retained_zero_roots = None;
                        let (prepared, preparation_failure) = match heap_scope.prepare_same_vm_owned_term_term_build(
                            term_lease,
                            vec![source],
                            import_plan,
                            |atom: erly_symbols::Atom| atom_table.intern(atom.as_str()),
                            |admission| {
                                let inventory = inventory.admit(admission).map_err(|_| ())?;
                                let (roots, zero_roots) =
                                    inventory.into_process_region_install_parts();
                                retained_zero_roots = Some(zero_roots);
                                Ok::<_, ()>(roots)
                            },
                        ) {
                            Ok(prepared) => (Some(prepared), None),
                            Err(failure) => (None, Some(failure)),
                        };
                        if let Some(failure) = preparation_failure {
                            // End the complete root loan before restoring process-owned state.
                            drop(prepared);
                            drop(retained_zero_roots);
                            match failure {
                                ImportPreparationFailure::Inventory(_)
                                | ImportPreparationFailure::Build(_)
                                | ImportPreparationFailure::TermDomain(_)
                                | ImportPreparationFailure::RootScratchAllocationFailure | ImportPreparationFailure::EncodeFenced => {
                                    task.interp.clear_resident_introspect_source();
                                    return Err(SelectedIntrospectTargetBuildFailure::Retry);
                                }
                            }
                        }
                        let prepared = prepared
                            .expect("successful preparation retains its installer");

                        let retained_zero_roots = retained_zero_roots
                            .expect("a parked introspection import admitted its inventory");
                        let commit = match prepared.install() {
                            Ok(commit) => commit,
                            Err(_) => {
                                drop(retained_zero_roots);
                                task.interp.clear_resident_introspect_source();
                                return Err(SelectedIntrospectTargetBuildFailure::Retry);
                            }
                        };
                        let (built, _objects, _words, _retirement_incident) = commit.into_parts();
                        drop(retained_zero_roots);
                        task.interp
                            .resident_introspect_source_partition()
                            .map_err(|_| SelectedIntrospectTargetBuildFailure::Fatal)?
                            .publish(built);
                    }

                    let mut parsed = task
                        .interp
                        .parse_selected_introspect_request(&mut heap_scope, &items)
                        .map_err(|_| SelectedIntrospectTargetBuildFailure::Fatal)?;
                    let heap_observation = if crate::process_kernel::introspect::selected_process_info_requires_heap_inventory(&parsed) {
                        let off_heap = resident.process().message_queue_data_off_heap();
                        let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
                        let plan = RootCountPlan::running(resident.process(), &task.interp,
                            x_extent, y_extent, task.parked_apply_task());
                        let mut task_roots = task.split_gc_roots();
                        let roots = RootScope::split_running(resident.process_mut(), &mut task_roots,
                            TaskNativeOwnerAuthority { absence: absence.reborrow() }, x_extent, y_extent,
                            BeamResidentRootAuthorities { state: state.gc_root_authorities(), store: store_roots.reborrow() });
                        let mut zero = None;
                        let observation = heap_scope.observe_heap_with_root_inventory(term_lease, |admission| {
                            let inventory = RootInventory::admit(roots, plan, admission)?;
                            let excluded = Some((inventory.selected_mailbox_root_range(), off_heap));
                            let (roots, zero_roots, post) = inventory.into_process_region_collection_parts();
                            zero = Some(zero_roots);
                            Ok::<_, crate::root_inventory::RootInventoryAdmissionError>((roots, post, excluded))
                        });
                        drop(zero);
                        observation.map_err(|_| SelectedIntrospectTargetBuildFailure::Retry)?
                    } else { selected_process_info_heap_observation(&heap_scope, &parsed) };
                    let mut snapshot = resident.process().selected_process_info_snapshot_fields_at(
                        heap_observation, &observed_status, selected_process_info_fields(&parsed),
                    );
                    complete_selected_introspect_snapshot(&mut snapshot, &heap_scope, &parsed, port_table, state)
                        .map_err(|_| SelectedIntrospectTargetBuildFailure::Retry)?;
                    let mut pins = std::mem::take(&mut parsed.pins);
                    // A published direct-entry task can be inspected before its
                    // first dispatch. Use the same exact Task owner seeding as
                    // slot entry; an existing callable/resume owner wins.
                    task.interp
                        .seed_activated_dispatch_module(&task.module);
                    if crate::process_kernel::introspect::selected_introspect_requires_canonical_frames(&parsed)
                    {
                        task.materialize_native_frames(&mut heap_scope);
                    }
                    let mut execution = match task
                        .interp
                        .selected_introspect_execution_snapshot(
                            process_bifs,
                            &mut heap_scope,
                            &parsed,
                            &mut pins,
                            snapshot.sensitive,
                            state.spawn_defaults().get().backtrace_depth,
                            snapshot.status == dreamvm_process::SelectedProcessInfoStatus::Suspended,
                        )
                    {
                        Ok(snapshot) => snapshot,
                        Err(dreamvm_interp::ResidentStatelessBifFailure::DebuggerContextUnavailable) => {
                            let request = resident.process_mut().rare_mut().pending_introspect.remove(0);
                            let (reply, source) = request.select_debugger_context_unavailable();
                            task.interp.clear_resident_introspect_source();
                            return Ok(Some(SelectedIntrospectCompletion::new(reply, source)));
                        }
                        Err(_) => return Err(SelectedIntrospectTargetBuildFailure::Fatal),
                    };
                    let include_messages = !snapshot.sensitive
                        && parsed.keys.iter().any(|key| {
                            matches!(key, dreamvm_interp::SelectedIntrospectParsedKey::Atom(name) if name.as_str() == "messages")
                        });
                    let include_seq_trace = parsed.keys.iter().any(|key| {
                        matches!(key, dreamvm_interp::SelectedIntrospectParsedKey::Atom(name) if name.as_str() == "sequential_trace_token")
                    });
                    let (process_pins, message_pins, seq_trace) = resident
                        .process_mut()
                        .selected_process_info_pins(
                            &mut heap_scope,
                            pins.len(),
                            include_messages,
                            include_seq_trace,
                        )
                        .map_err(|_| SelectedIntrospectTargetBuildFailure::Retry)?;
                    pins.extend(process_pins);
                    let display_output = matches!(items, dreamvm_resources::IntrospectItems::ProcessDisplay)
                        .then(|| std::mem::take(&mut execution.backtrace));
                    let (build_plan, _work_reductions) = if display_output.is_some() {
                        prepare_selected_process_display_plan("true").map(|plan| (plan, 0))
                    } else {
                        prepare_selected_introspect_plan(
                        parsed,
                        execution,
                        snapshot,
                        registered_name,
                        local_node,
                        message_pins,
                        seq_trace,
                        pins.len(),
                    )
                    }
                    .map_err(|_| SelectedIntrospectTargetBuildFailure::Retry)?;
                    let (detached, retirement_incident) = build_selected_introspect_result(
                        &mut heap_scope, term_lease, atom_table, build_plan, pins,
                        &mut detach_retirement,
                    )?;
                    let request = resident
                        .process_mut()
                        .rare_mut()
                        .pending_introspect
                        .remove(0);
                    let keep_source = request.reply.is_process_info_message();
                    let completion = SelectedIntrospectCompletion::from_result(request, detached);
                    if !keep_source {
                        task.interp.clear_resident_introspect_source();
                    }
                    Ok(Some(completion.with_display_output(display_output).with_retirement_incident(retirement_incident)))
                },
            )
            .map_err(|_| SelectedIntrospectTargetBuildFailure::Retry)?;
        let restored = lease.restore_origin();
        if let Some(cancellation) = detach_retirement.take()
            && let Err(incident) = cancellation.retire()
        {
            return Err(SelectedIntrospectTargetBuildFailure::Contained(incident));
        }
        let completion = match transaction {
            Ok(Some(completion)) => Some(completion),
            Ok(None) => None,
            Err(failure) => {
                return if restored.is_err() {
                    Err(SelectedIntrospectTargetBuildFailure::Fatal)
                } else {
                    Err(failure)
                };
            }
        };
        if restored.is_err() {
            let mut first = None;
            if let Some(completion) = completion
                && let Some(incident) = retire_selected_send_values(completion)
            {
                retain_first_panic(Err(incident), &mut first);
            }
            return Err(match first {
                Some(incident) => SelectedIntrospectTargetBuildFailure::Contained(incident),
                None => SelectedIntrospectTargetBuildFailure::Fatal,
            });
        }
        let completion = completion
            .map(|completion| self.prepare_selected_introspect_completion(pid, completion))
            .transpose()?;
        let settled = completion
            .map(|completion| {
                self.with_resident_owner(|owner| {
                    commit_selected_introspect_completion(owner, completion)
                })
            })
            .transpose();
        match (restored, settled) {
            (_, Err(incident)) => Err(SelectedIntrospectTargetBuildFailure::Contained(incident)),
            (Err(_), Ok(_)) => Err(SelectedIntrospectTargetBuildFailure::Fatal),
            (Ok(()), Ok(Some(()))) => Ok(true),
            (Ok(()), Ok(None)) => Ok(false),
        }
    }

    /// Publish retained replies for a collection already committed by the
    /// running task. Refusal retains the original cohort without recollecting.
    #[cfg(feature = "beam")]
    pub(crate) fn complete_parked_selected_system_gc(
        &mut self,
        pid: &DreamPid,
    ) -> Result<SelectedSystemTaskService, TasklessGcBlock> {
        let (state, residents, absence) = self.split_resident_gc_owner(pid)?;
        let Some(mut lease) = residents
            .lease_pid(pid)
            .expect("parked BEAM GC observes coherent resident authority")
        else {
            return Ok(SelectedSystemTaskService::Retry);
        };
        lease
            .prevalidate_gc_root_scope()
            .map_err(|_| TasklessGcBlock::NotBeam)?;
        let term_lease = state.term_domain_lease();
        let native_owner = TaskNativeOwnerAuthority { absence };
        let mut detach_retirement = None;
        let prepared_replies = lease
            .with_active_beam(|scope| {
                let (task, mut heap_scope, store, mut resident) = scope.into_parts();
                if resident.process().flags.gc_request.is_some() {
                    return None;
                }
                let pending = resident
                    .process()
                    .prepare_selected_pending_system_gc()
                    .ok()?;
                if pending.is_empty() {
                    return Some(Vec::new());
                }
                let mut routes = Vec::new();
                routes.try_reserve_exact(pending.len()).ok()?;
                for request in &pending {
                    routes.push(
                        state
                            .prepare_resident_delivery_route(&request.requester)
                            .ok()?,
                    );
                }
                let mut roots = Vec::new();
                roots.try_reserve_exact(pending.len()).ok()?;
                roots.extend(pending.iter().map(|request| request.request_id));
                let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
                let root_plan =
                    RootCountPlan::running(resident.process(), &task.interp, x_extent, y_extent, task.parked_apply_task());
                let root_authorities = BeamResidentRootAuthorities {
                    state: state.gc_root_authorities(),
                    store,
                };
                let mut task_roots = task.split_gc_roots();
                let scope = RootScope::split_running(
                    resident.process_mut(),
                    &mut task_roots,
                    TaskNativeOwnerAuthority { absence: native_owner.absence.reborrow() },
                    x_extent,
                    y_extent,
                    root_authorities,
                );
                let inventory = RunningRootInventory::new(scope, root_plan);
                let ids = heap_scope
                    .detach_owned_term_cohort(term_lease, &roots, &mut detach_retirement)
                    .result
                    .ok()?;
                #[allow(
                    clippy::drop_non_drop,
                    reason = "the complete lexical root proof ends before its resident owners resume access"
                )]
                drop(inventory);
                let mut ids = ids.into_terms();
                let mut deliveries = Vec::new();
                deliveries.try_reserve_exact(pending.len()).ok()?;
                for (request, route) in pending.iter().zip(routes) {
                    let id = ids.next()?;
                    if let Some(route) = route {
                        deliveries.push(
                            route
                                .prepare_system_task_reply(id, &request.kind, true)
                                .ok()?,
                        );
                    }
                }
                if ids.next().is_some() {
                    return None;
                }
                resident.process_mut().commit_selected_pending_system_gc(&pending);
                Some(deliveries)
            })
            .map_err(|_| TasklessGcBlock::NotBeam)?;
        lease
            .restore_origin()
            .expect("parked completed GC restores exact resident membership");
        if let Some(cancellation) = detach_retirement
            && let Err(payload) = cancellation.retire()
        {
            return Ok(SelectedSystemTaskService::Contained(payload));
        }
        let Some(deliveries) = prepared_replies else {
            return Ok(SelectedSystemTaskService::Retry);
        };
        let mut context = ResidentCallbackContext {
            state,
            residents: ResidentAccess::Unleased(residents),
            current_disposition: &Cell::new(CurrentLeaseDisposition::Restore),
            pending_selected_timer_delivery: None,
        };
        let mut first = None;
        for delivery in deliveries {
            let result =
                dreamvm_process::commit_prepared_resident_signal_delivery(&mut context, delivery)
                    .map(|_| ());
            retain_first_panic(result, &mut first);
        }
        Ok(match first {
            Some(incident) => SelectedSystemTaskService::Contained(incident),
            None => SelectedSystemTaskService::Completed,
        })
    }

    /// Drive the original parked system collection, including trace refusal.
    #[cfg(feature = "beam")]
    pub(crate) fn collect_parked_beam_process(
        &mut self,
        pid: &DreamPid,
        mode: dreamvm_process::GcRequest,
        port_table: &mut dreamvm_port::PortTable,
    ) -> Result<Option<ParkedBeamGcOutcome>, TasklessGcBlock> {
        self.collect_parked_beam_process_purpose(pid, mode, port_table, false)
    }

    pub(crate) fn collect_parked_persistent_literals(
        &mut self,
        pid: &DreamPid,
        port_table: &mut dreamvm_port::PortTable,
    ) -> Result<Option<ParkedBeamGcOutcome>, TasklessGcBlock> {
        self.collect_parked_beam_process_purpose(
            pid,
            dreamvm_process::GcRequest::Major,
            port_table,
            true,
        )
    }

    fn collect_parked_beam_process_purpose(
        &mut self,
        pid: &DreamPid,
        mode: dreamvm_process::GcRequest,
        port_table: &mut dreamvm_port::PortTable,
        literal_release: bool,
    ) -> Result<Option<ParkedBeamGcOutcome>, TasklessGcBlock> {
        use crate::run_loop::{
            PendingGc, PendingSelectedGcPhase as Phase, PendingSystemTaskGc,
            PendingSystemTaskGcPurpose as Purpose,
        };
        if self
            .with_gc_seat(pid, |seat| {
                matches!(
                    seat.as_ref().and_then(|seat| seat[0].as_ref()),
                    Some(PendingGc::PostDispatch(_))
                )
            })
            .unwrap_or(false)
        {
            // The original running collector owns this purpose. A later remote
            // request stays in its deferred Process cohort until it settles.
            return Ok(None);
        }
        let vm = self.vm_registries.clone();
        if !self.has_pending_gc_purpose(pid) {
            // Keep an empty seat attached across service retries. Run-loop
            // admission may already have supplied it.
            let seat_ready = self
                .with_gc_seat_mut(pid, |original| {
                    if original.as_ref().is_some_and(|seat| seat[0].is_some()) {
                        return false;
                    }
                    if original.is_some() {
                        return true;
                    }
                    let mut values = Vec::new();
                    if values.try_reserve_exact(1).is_err() || values.capacity() != 1 {
                        return false;
                    }
                    values.push(None);
                    let seat: crate::run_loop::GcRetrySeat = values
                        .into_boxed_slice()
                        .try_into()
                        .unwrap_or_else(|_| panic!("one admitted GC seat"));
                    *original = Some(seat);
                    true
                })
                .unwrap_or(false);
            if !seat_ready {
                return Ok(None);
            }
            let (state, residents, absence) = self.split_resident_gc_owner(pid)?;
            let Some(mut lease) = residents.lease_pid(pid).expect("coherent parked GC owner")
            else {
                return Ok(None);
            };
            lease
                .prevalidate_gc_root_scope()
                .map_err(|_| TasklessGcBlock::NotBeam)?;
            let mut unread_incident = false;
            let initialized = lease
                .with_active_beam(|scope| {
                    let (task, mut heap, mut store, mut resident) = scope.into_parts();
                    let process = resident.process_mut();
                    if !literal_release
                        && (process.flags.gc_request.is_none() || !process.has_pending_system_gc())
                    {
                        return None;
                    }
                    if literal_release {
                        if process.has_deferred_message_builders() {
                            return None;
                        }
                        let has_following_entry =
                            process.persistent_literal_release_has_following_entry();
                        process.begin_persistent_literal_release_semantic_slice(has_following_entry);
                        let scan = process.persistent_literal_release_scan_state()?;
                        let source = process.ready_persistent_literal_release()?.clone();
                        let mut messages = Vec::new();
                        let mut refused = false;
                        process.inbox.visit_message_root_cohorts(
                            |lane, ordinal, payload, label, fragment_words| {
                                if refused { return; }
                                if messages.try_reserve(1).is_err() { refused = true; return; }
                                messages.push((lane, ordinal, payload, label, fragment_words));
                            },
                        );
                        if refused { return None; }
                        let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
                        let plan = RootCountPlan::running(process, &task.interp,
                            x_extent, y_extent, task.parked_apply_task());
                        task.interp.seed_activated_dispatch_module(&task.module);
                        let authority = task.interp.current_dispatch_literal_semantic_authority()?;
                        let mut task_roots = task.split_gc_roots();
                        let roots = RootScope::split_running(resident.process_mut(), &mut task_roots,
                            TaskNativeOwnerAuthority { absence: absence.reborrow() }, x_extent, y_extent,
                            BeamResidentRootAuthorities { state: state.gc_root_authorities(), store: store.reborrow() });
                        let inventory = RunningRootInventory::new(roots, plan);
                        let zero = std::cell::RefCell::new(None::<crate::root_inventory::RetainedZeroRoots<'_>>);
                        let outcome = authority.consume(|capability| {
                            heap.copy_retired_literal_area_messages_lexical(
                                state.term_domain_lease(), &capability, &source, scan.partial, scan.budget,
                                || {
                                    zero.borrow_mut().as_mut()
                                        .expect("CLA retains the original Inbox reservation authority")
                                        .try_reserve_literal_release_fragment_slot()
                                        .map_err(|_| dreamvm_term::RegionSetTermBuildRejection::Allocation)
                                },
                                |admission| {
                                    let inventory = inventory.admit_literal_messages(admission)?;
                                    let messages = inventory.qualify_retired_literal_message_roots(
                                        &mut messages,
                                        scan.frontier,
                                        scan.cursors,
                                    )?;
                                    let (roots, zero_roots, post) = inventory.into_process_region_collection_parts();
                                    *zero.borrow_mut() = Some(zero_roots);
                                    Ok::<_, crate::root_inventory::RootInventoryAdmissionError>((roots, post, messages))
                                })
                        });
                        drop(zero);
                        let (commit, _resident_references) = match outcome {
                            Ok(result) => result,
                            Err(dreamvm_gc::ProcessRegionCollectionFailure::LiteralMessageCopy(failure)) => {
                                resident.process_mut().record_persistent_literal_release_message_progress(
                                    &failure.message_progress,
                                );
                                if failure.failure.retirement_incident { unread_incident = true; }
                                return None;
                            }
                            Err(dreamvm_gc::ProcessRegionCollectionFailure::LiteralMessageReferences {
                                retirement_incident,
                                message_progress,
                                ..
                            }) => {
                                resident.process_mut().record_persistent_literal_release_message_progress(
                                    &message_progress,
                                );
                                if retirement_incident { unread_incident = true; }
                                return None;
                            }
                            Err(_) => return None,
                        };
                        resident.process_mut().record_persistent_literal_release_message_progress(
                            &commit.message_progress,
                        );
                        if commit.budget_yield {
                            resident
                                .process_mut()
                                .finish_persistent_literal_release_semantic_slice();
                            if commit.retirement_incident { unread_incident = true; }
                            return None;
                        }
                        if commit.retirement_incident {
                            unread_incident = true;
                            return None;
                        }
                        let cached_gc_need =
                            resident.process().persistent_literal_release_gc_need();
                        let needs_gc = if let Some(needs_gc) = cached_gc_need {
                            needs_gc
                        } else {
                            let process = resident.process();
                            let (x_extent, y_extent) =
                                task.interp.suspended_execution_root_extents();
                            let plan = RootCountPlan::running(
                                process,
                                &task.interp,
                                x_extent,
                                y_extent,
                                task.parked_apply_task(),
                            );
                            let mut task_roots = task.split_gc_roots();
                            let roots = RootScope::split_running(
                                resident.process_mut(),
                                &mut task_roots,
                                TaskNativeOwnerAuthority {
                                    absence: absence.reborrow(),
                                },
                                x_extent,
                                y_extent,
                                BeamResidentRootAuthorities {
                                    state: state.gc_root_authorities(),
                                    store: store.reborrow(),
                                },
                            );
                            let inventory = RunningRootInventory::new(roots, plan);
                            let need = heap.inspect_retired_literal_area_gc_need(
                                state.term_domain_lease(),
                                &source,
                                |admission| inventory.admit(admission),
                            );
                            let need = match need {
                                Ok(need) => need,
                                Err(_) => return None,
                            };
                            let process = resident.process_mut();
                            if need.maximum_semantic_words > 4_000 * 512 {
                                process.record_persistent_literal_release_gc_need(true, 0);
                                true
                            } else {
                                let check_reductions =
                                    dreamvm_gc::literal_area_gc_need_check_reductions(
                                        need.semantic_words_scanned,
                                        dreamvm_interp::LatencyPolicy::SLOT_BUDGET as u32,
                                    );
                                if !process
                                    .persistent_literal_release_gc_need_fits(check_reductions)
                                {
                                    process.defer_persistent_literal_release_gc_need();
                                    return None;
                                }
                                if need.clear_fvalue {
                                    assert!(
                                        task.interp.clear_exception_after_literal_gc_need_check(),
                                        "a matching fvalue root retains its resident exception holder"
                                    );
                                }
                                process.record_persistent_literal_release_gc_need(
                                    need.needs_gc,
                                    check_reductions,
                                );
                                need.needs_gc
                            }
                        };
                        if !needs_gc {
                            let process = resident.process();
                            let (x_extent, y_extent) =
                                task.interp.suspended_execution_root_extents();
                            let plan = RootCountPlan::running(
                                process,
                                &task.interp,
                                x_extent,
                                y_extent,
                                task.parked_apply_task(),
                            );
                            let mut task_roots = task.split_gc_roots();
                            let roots = RootScope::split_running(
                                resident.process_mut(),
                                &mut task_roots,
                                TaskNativeOwnerAuthority {
                                    absence: absence.reborrow(),
                                },
                                x_extent,
                                y_extent,
                                BeamResidentRootAuthorities {
                                    state: state.gc_root_authorities(),
                                    store: store.reborrow(),
                                },
                            );
                            let inventory = RunningRootInventory::new(roots, plan);
                            let mut zero = None;
                            let retired = heap.retire_unreferenced_literal_area_bindings(
                                state.term_domain_lease(),
                                &source,
                                |admission| {
                                    let inventory = inventory.admit(admission)?;
                                    let (roots, zero_roots, post) =
                                        inventory.into_process_region_collection_parts();
                                    zero = Some(zero_roots);
                                    Ok::<_, crate::root_inventory::RootInventoryAdmissionError>(
                                        (roots, post),
                                    )
                                },
                            );
                            drop(zero);
                            match retired {
                                Ok(false) => {
                                    let request = resident
                                        .process_mut()
                                        .take_ready_persistent_literal_release()
                                        .expect("the same original source remains ready");
                                    return Some(Some(request));
                                }
                                Ok(true) => {}
                                Err(_) => return None,
                            }
                        }
                    }
                    let process = resident.process();
                    let heap_words = heap.collection_heap_words();
                    let before = heap.observation().with_heap_words(heap_words);

                    let kind = match mode {
                        dreamvm_process::GcRequest::Minor
                            if before.minor_gcs < before.max_minor_gcs =>
                        {
                            dreamvm_term::RegionSetCollectionKind::Minor
                        }
                        _ => dreamvm_term::RegionSetCollectionKind::Full,
                    };
                    let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
                    let start_info =
                        crate::run_loop::selected_gc_trace_info(before, task.interp.stack_words, 0);
                    let stack_guard = task
                        .interp
                        .stack_words
                        .saturating_add(dreamvm_gc::STACK_HEAP_RESERVED_WORDS);
                    let request = dreamvm_gc::ProcessRegionCollectionRequest {
                        kind,
                        min_heap_size: process.flags.min_heap_size,
                        capacity: dreamvm_gc::ProcessRegionCollectionCapacity::new(
                            stack_guard,
                            stack_guard,
                            0,
                        ),
                        max_heap: dreamvm_gc::ProcessRegionMaxHeapPolicy {
                            limit: process.flags.max_heap_size,
                            kill: process.flags.max_heap_size_kill,
                            include_shared_binaries: process
                                .flags
                                .max_heap_size_include_shared_binaries,
                            off_heap_mailbox: process.message_queue_data_off_heap(),
                            check_minor_before_full: kind
                                == dreamvm_term::RegionSetCollectionKind::Full
                                && mode == dreamvm_process::GcRequest::Minor
                                && before.minor_gcs < before.max_minor_gcs,
                        },
                    };
                    let purpose = if literal_release {
                        Purpose::LiteralRelease {
                            request: Some(
                                resident
                                    .process_mut()
                                    .take_ready_persistent_literal_release()
                                    .expect("the original ready request moves after admission"),
                            ),
                            copied: false,
                            allocation: None,
                            hibernate_reductions: None,
                        }
                    } else {
                        Purpose::Requests
                    };
                    let process = resident.process();
                    let traced = vm.is_some()
                        && process.flags.effective_trace_flags() & dreamvm_trace::flags::TRACE_GC != 0;
                    let pending = PendingSystemTaskGc {
                        purpose,
                        requested_mode: mode,
                        start_info: (!traced).then_some(start_info),
                        generation: resident.directory_generation(),
                        x_extent,
                        y_extent,
                        trace: None,
                        phase: Some(
                            if traced {
                                Phase::CaptureStart(request)
                            } else {
                                Phase::Start(request)
                            },
                        ),
                    };
                    let mut seat = resident.pending_gc
                        .take()
                        .expect("parked GC keeps its admitted seat through initialization");
                    assert!(seat[0].is_none(), "the admitted GC seat stays empty until commit");
                    seat[0] = Some(PendingGc::SystemTask(pending));
                    *resident.pending_gc = Some(seat);
                    Some(None)
                })
                .map_err(|_| TasklessGcBlock::NotBeam)?;
            lease
                .restore_origin()
                .expect("GC purpose restores original membership");
            let _ = state;
            if unread_incident {
                return Ok(Some((
                    0,
                    false,
                    Some(Box::new(
                        "unread literal copy retired a contained destructor panic",
                    )),
                )));
            }
            if initialized.is_none() {
                return Ok(None);
            }
            if let Some(Some(source)) = initialized {
                source.completion.complete();
                return Ok(Some((0, false, None)));
            }
        }
        // Each successful iteration consumes an original phase; publication
        // refusal keeps that exact phase and its accepted route cursor.
        loop {
            if let Some(result) = self.advance_pending_gc_start_trace(pid, port_table) {
                match result {
                    Err(()) => return Ok(None),
                    Ok((_, Err(incident))) => return Ok(Some((0, false, Some(incident)))),
                    Ok((_, Ok(()))) => {}
                }
            }
            let terminal = self
                .with_gc_seat(pid, |seat| {
                    let pending = seat.as_ref()?[0].as_ref()?;
                    let PendingGc::SystemTask(pending) = pending else {
                        return None;
                    };
                    match pending.phase.as_ref()? {
                        Phase::Completed {
                            reductions,
                            retirement_incident,
                        } => Some((*reductions, false, *retirement_incident)),
                        Phase::Refused => Some((0, true, false)),
                        _ => None,
                    }
                })
                .flatten();
            if let Some((mut reductions, kill, retired)) = terminal {
                if !kill && literal_release {
                    let copied = self.copy_parked_retired_persistent_literals(pid)?;
                    match copied {
                        None => return Ok(None),
                        Some(ParkedLiteralCopyOutcome::Refused) => continue,
                        Some(ParkedLiteralCopyOutcome::Copied {
                            retirement_incident: true,
                            release_reductions,
                        }) => {
                            return Ok(Some((
                                reductions.saturating_add(release_reductions),
                                false,
                                Some(Box::new(
                                    "persistent literal copy retired a contained destructor panic",
                                )),
                            )));
                        }
                        Some(ParkedLiteralCopyOutcome::Copied {
                            retirement_incident: false,
                            release_reductions,
                        }) => {
                            reductions = reductions.saturating_add(release_reductions);
                        }
                    }
                    match self.finish_parked_literal_hibernate(pid)? {
                        None => return Ok(None),
                        Some(ParkedHibernateOutcome::Completed {
                            reductions: hibernate_reductions,
                            retirement_incident: true,
                        }) => {
                            return Ok(Some((
                                reductions.saturating_add(hibernate_reductions),
                                false,
                                Some(Box::new(
                                    "hibernate collection retired a contained destructor panic",
                                )),
                            )));
                        }
                        Some(ParkedHibernateOutcome::Completed {
                            reductions: hibernate_reductions,
                            retirement_incident: false,
                        }) => {
                            reductions = reductions.saturating_add(hibernate_reductions);
                        }
                    }
                }
                let mut first = match self.complete_parked_selected_system_gc(pid)? {
                    SelectedSystemTaskService::Retry => return Ok(None),
                    SelectedSystemTaskService::Contained(incident) => Some(incident),
                    SelectedSystemTaskService::Completed => None,
                };
                // The move-only seat leaves the lexical BEAM loan before any
                // frozen tracer State or callback source can retire.
                let mut seat = self.with_gc_seat_mut(pid, |seat| seat.take()).flatten();
                if let Some(trace) = seat
                    .as_mut()
                    .and_then(|seat| seat[0].as_mut())
                    .and_then(PendingGc::trace_mut)
                    .and_then(Option::take)
                {
                    retain_first_panic(trace.retire(), &mut first);
                }
                if let Some(pending) = seat.as_mut().and_then(|seat| seat[0].as_mut()) {
                    if let PendingGc::SystemTask(pending) = pending {
                        pending.purpose.complete_literal_release();
                    }
                    retain_first_panic(pending.retire_literal_source(), &mut first);
                }
                retain_first_panic(
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(seat))),
                    &mut first,
                );
                if retired {
                    retain_first_panic(
                        std::panic::catch_unwind(|| {
                            panic!(
                                "selected parked collection retired a contained destructor panic"
                            )
                        }),
                        &mut first,
                    );
                }
                return Ok(Some((reductions, kill, first)));
            }
            let accounting = Arc::clone(&self.gc_accounting);
            let (state, residents, absence, gc_scratch) =
                self.split_resident_gc_owner_with_scratch(pid)?;
            let Some(mut lease) = residents.lease_pid(pid).expect("coherent parked GC phase")
            else {
                return Ok(None);
            };
            lease
                .prevalidate_gc_root_scope()
                .map_err(|_| TasklessGcBlock::NotBeam)?;
            let term_lease = state.term_domain_lease();
            let progress = lease
                .with_active_beam(|scope| {
                    let (task, mut heap, store, mut resident) = scope.into_parts();
                    let mut seat = resident.pending_gc
                        .take()
                        .expect("original GC purpose");
                    let Some(PendingGc::SystemTask(pending)) = seat[0].as_mut() else {
                        panic!("parked GC keeps its original system purpose");
                    };
                    assert_eq!(pending.generation, resident.directory_generation());
                    let phase = pending.phase.take().expect("one original phase");
                    let admission = match phase {
                        Phase::Start(request) => {
                            dreamvm_gc::ProcessRegionCollectionAdmission::Prepare(request)
                        }
                        Phase::Admission(admission) => admission,
                        Phase::Max(deferred) if deferred.admission.kill && deferred.admission.total_words > deferred.admission.limit => {
                            drop(deferred);
                            resident.process_mut().take_gc_request();
                            resident.process_mut().transition_to_exiting(
                                dreamvm_process::ExitStatusReason { is_normal: false },
                            );
                            pending.phase = Some(Phase::Refused);
                            *resident.pending_gc = Some(seat);
                            return Some(None);
                        }
                        Phase::Max(deferred) if deferred.stage == dreamvm_gc::ProcessRegionCollectionAdmissionStage::MinorBeforeFull => {
                            let mut info = pending.start_info.expect("admitted GC retains start info");
                            info.values[0] = 0;
                            info.values[1] = info.values[1].saturating_add(deferred.admission.extra_old_words);
                            if let Some(trace) = &mut pending.trace { trace.finish_collection(info); }
                            pending.phase = Some(Phase::MinorEnd(deferred));
                            *resident.pending_gc = Some(seat);
                            return Some(None);
                        }
                        Phase::MinorEnd(deferred) => {
                            if let Some(trace) = &mut pending.trace {
                                let mut info = pending.start_info.expect("admitted GC retains start info");
                                info.values[1] = info.values[1].saturating_add(deferred.admission.extra_old_words);
                                trace.start_major_collection(info);
                            }
                            pending.phase = Some(Phase::MajorStart(deferred));
                            *resident.pending_gc = Some(seat);
                            return Some(None);
                        }
                        Phase::MajorStart(deferred) | Phase::Max(deferred) => dreamvm_gc::ProcessRegionCollectionAdmission::Resume(deferred),
                        _ => unreachable!("completed GC settles outside its lease"),
                    };
                    let root_plan = RootCountPlan::running(
                        resident.process(),
                        &task.interp,
                        pending.x_extent,
                        pending.y_extent,
                        task.parked_apply_task(),
                    );
                    task.interp.seed_activated_dispatch_module(&task.module);
                    let Some(authority) = task.interp.current_dispatch_literal_semantic_authority()
                    else {
                        pending.phase = Some(Phase::Admission(admission));
                        *resident.pending_gc = Some(seat);
                        return None;
                    };
                    let off_heap = resident.process().message_queue_data_off_heap();
                    let mut task_roots = task.split_gc_roots();
                    let roots = RootScope::split_running(
                        resident.process_mut(),
                        &mut task_roots,
                        TaskNativeOwnerAuthority { absence },
                        pending.x_extent,
                        pending.y_extent,
                        BeamResidentRootAuthorities {
                            state: state.gc_root_authorities(),
                            store,
                        },
                    );
                    let inventory = RunningRootInventory::new(roots, root_plan);
                    let mut zero = None;
                    #[allow(
                        clippy::result_large_err,
                        reason = "refusal returns the same affine GC phase without allocation"
                    )]
                    let outcome = authority.consume(|capability| {
                        heap.collect_region_roots_with_scratch(
                            term_lease,
                            Some(&capability),
                            admission,
                            gc_scratch,
                            |admission| {
                                let inventory = inventory.admit(admission)?;
                                let excluded =
                                    off_heap.then(|| inventory.selected_mailbox_root_range());
                                let (roots, zero_roots, post) =
                                    inventory.into_process_region_collection_parts();
                                zero = Some(zero_roots);
                                Ok::<_, crate::root_inventory::RootInventoryAdmissionError>((
                                    roots, post, excluded,
                                ))
                            },
                        )
                    });
                    drop(zero);
                    let stats = match outcome {
                        Err((admission, _)) => {
                            pending.phase = Some(Phase::Admission(admission));
                            *resident.pending_gc = Some(seat);
                            return None;
                        }
                        Ok(dreamvm_gc::ProcessRegionCollectionOutcome::Deferred(deferred)) => {
                            let exceeded = deferred.admission.total_words > deferred.admission.limit;
                            if exceeded {
                                let mut info = pending.start_info.expect("admitted GC retains start info");
                                info.values[1] = info.values[1].saturating_add(deferred.admission.extra_old_words);
                                info.values[2] = info.values[2].saturating_add(deferred.admission.extra_young_words);
                                if let Some(trace) = &mut pending.trace { trace.max_heap_size(info); }
                                if resident.process().flags.max_heap_size_error_logger {
                                    tracing::error!(total_heap_words = deferred.admission.total_words, limit_words = deferred.admission.limit, kill = deferred.admission.kill, "max_heap_size limit reached");
                                }
                            }
                            pending.phase = Some(Phase::Max(deferred));
                            None
                        }
                        Ok(dreamvm_gc::ProcessRegionCollectionOutcome::Completed(commit)) => {
                            resident.process_mut().take_gc_request();
                            let process = resident.process_mut();
                            process
                                .inbox
                                .collection_completed(process.message_queue_data_off_heap());
                            let reductions =
                                u32::try_from(commit.reduction_cost).unwrap_or(u32::MAX);
                            if let Some(trace) = &mut pending.trace {
                                let after = commit.gc_trace_observation(heap.gc_info_observation());
                                trace.finish_collection(crate::run_loop::selected_gc_trace_info(
                                    after,
                                    task.interp.stack_words,
                                    commit.reclaimed_words,
                                ));
                            }
                            pending.phase = Some(Phase::Completed {
                                reductions,
                                retirement_incident: commit.retirement_incident,
                            });
                            Some(commit.reclaimed_words)
                        }
                    };
                    *resident.pending_gc = Some(seat);
                    Some(stats)
                })
                .map_err(|_| TasklessGcBlock::NotBeam)?;
            lease
                .restore_origin()
                .expect("original GC phase restores membership");
            match progress {
                Some(Some(reclaimed_words)) => accounting.record(reclaimed_words),
                Some(None) => {}
                None => return Ok(None),
            }
        }
    }

    /// Finish only the physical literal copy after the retained Major end.
    #[cfg(feature = "beam")]
    fn copy_parked_retired_persistent_literals(
        &mut self,
        pid: &DreamPid,
    ) -> Result<Option<ParkedLiteralCopyOutcome>, TasklessGcBlock> {
        use crate::run_loop::{PendingGc, PendingSystemTaskGcPurpose as Purpose};
        let (state, residents, absence) = self.split_resident_gc_owner(pid)?;
        let Some(mut lease) = residents
            .lease_pid(pid)
            .expect("the original literal GC owner")
        else {
            return Ok(None);
        };
        lease
            .prevalidate_gc_root_scope()
            .map_err(|_| TasklessGcBlock::NotBeam)?;
        let term_lease = state.term_domain_lease();
        let copied = lease
            .with_active_beam(|scope| {
                let (task, mut heap, store, mut resident) = scope.into_parts();
                let mut seat = resident.pending_gc
                    .take()
                    .expect("the retained Major purpose");
                let Some(PendingGc::SystemTask(pending)) = seat[0].as_mut() else {
                    panic!("literal copy keeps the original system GC seat");
                };
                let Purpose::LiteralRelease {
                    request,
                    copied,
                    allocation,
                    ..
                } = &mut pending.purpose
                else {
                    panic!("only the original literal purpose selects this copy");
                };
                if *copied {
                    let release_reductions = request
                        .as_ref()
                        .and_then(|request| request.release_gc_reductions())
                        .expect("a completed literal copy retains its original debit");
                    *resident.pending_gc = Some(seat);
                    return Some(ParkedLiteralCopyOutcome::Copied {
                        retirement_incident: false,
                        release_reductions,
                    });
                }
                let source = request
                    .as_ref()
                    .expect("an unfinished literal copy retains its source");
                let admitted = match *allocation {
                    Some(admitted) => admitted,
                    None => {
                        let flags = &resident.process().flags;
                        let policy = dreamvm_gc::ProcessRegionMaxHeapPolicy {
                            limit: flags.max_heap_size,
                            kill: flags.max_heap_size_kill,
                            include_shared_binaries: flags.max_heap_size_include_shared_binaries,
                            off_heap_mailbox: resident.process().message_queue_data_off_heap(),
                            check_minor_before_full: false,
                        };
                        let Ok(admitted) =
                            heap.prepare_retired_literal_area_allocation(&source.source, policy)
                        else {
                            *resident.pending_gc = Some(seat);
                            return None;
                        };
                        *allocation = Some(admitted);
                        if admitted.total_words > admitted.limit {
                            if let Some(trace) = &mut pending.trace {
                                let mut info = crate::run_loop::selected_gc_trace_info(
                                    heap.gc_info_observation(),
                                    task.interp.stack_words,
                                    0,
                                );
                                info.values[1] =
                                    info.values[1].saturating_add(admitted.extra_old_words);
                                info.values[2] =
                                    info.values[2].saturating_add(admitted.extra_young_words);
                                trace.max_heap_size_after_literal_major(info);
                            }
                            if flags.max_heap_size_error_logger {
                                tracing::error!(
                                    total_heap_words = admitted.total_words,
                                    limit_words = admitted.limit,
                                    kill = admitted.kill,
                                    "max_heap_size limit reached"
                                );
                            }
                            *resident.pending_gc = Some(seat);
                            return None;
                        }
                        admitted
                    }
                };
                if admitted.kill && admitted.total_words > admitted.limit {
                    resident.process_mut().transition_to_exiting(
                        dreamvm_process::ExitStatusReason { is_normal: false },
                    );
                    pending.phase = Some(crate::run_loop::PendingSelectedGcPhase::Refused);
                    *resident.pending_gc = Some(seat);
                    return Some(ParkedLiteralCopyOutcome::Refused);
                }
                let root_plan = RootCountPlan::running(
                    resident.process(),
                    &task.interp,
                    pending.x_extent,
                    pending.y_extent,
                    task.parked_apply_task(),
                );
                task.interp.seed_activated_dispatch_module(&task.module);
                let Some(authority) = task.interp.current_dispatch_literal_semantic_authority()
                else {
                    *resident.pending_gc = Some(seat);
                    return None;
                };
                let mut task_roots = task.split_gc_roots();
                let roots = RootScope::split_running(
                    resident.process_mut(),
                    &mut task_roots,
                    TaskNativeOwnerAuthority { absence },
                    pending.x_extent,
                    pending.y_extent,
                    BeamResidentRootAuthorities {
                        state: state.gc_root_authorities(),
                        store,
                    },
                );
                let inventory = RunningRootInventory::new(roots, root_plan);
                let mut zero = None;
                let outcome = authority.consume(|capability| {
                    heap.copy_retired_literal_area_lexical(
                        term_lease,
                        &capability,
                        &source.source,
                        admitted,
                        |admission| {
                            let inventory = inventory.admit(admission)?;
                            let (roots, zero_roots, post) =
                                inventory.into_process_region_collection_parts();
                            zero = Some(zero_roots);
                            Ok::<_, crate::root_inventory::RootInventoryAdmissionError>((
                                roots, post,
                            ))
                        },
                    )
                });
                drop(zero);
                let result = match outcome {
                    Ok(commit) => {
                        let semantic_words = usize::try_from(source.source.original_semantic_words())
                            .expect("a resident literal area's semantic extent fits usize");
                        let live_words = heap
                            .collection_heap_words()
                            .young_words
                            .checked_add(semantic_words)
                            .expect("literal release reduction extent fits usize");
                        let release_reductions = u32::try_from(dreamvm_gc::gc_cost(live_words, 0))
                            .expect("OTP literal copy reduction cost fits u32");
                        request
                            .as_mut()
                            .expect("a copied literal area retains its request")
                            .set_release_gc_reductions(release_reductions);
                        *copied = true;
                        Some(ParkedLiteralCopyOutcome::Copied {
                            retirement_incident: commit.retirement_incident,
                            release_reductions,
                        })
                    }
                    Err(dreamvm_gc::ProcessRegionCollectionFailure::Collection(
                        dreamvm_term::RegionSetCollectionRejection::AllocationFailure,
                    ) | dreamvm_gc::ProcessRegionCollectionFailure::Inventory(
                        crate::root_inventory::RootInventoryAdmissionError::Allocation,
                    )) => None,
                    Err(failure) => panic!(
                        "literal copy preserves the completed Major's mature source and complete roots: {failure:?}"
                    ),
                };
                *resident.pending_gc = Some(seat);
                result
            })
            .map_err(|_| TasklessGcBlock::NotBeam)?;
        lease
            .restore_origin()
            .expect("literal copy restores original membership");
        Ok(copied)
    }

    #[cfg(feature = "beam")]
    fn finish_parked_literal_hibernate(
        &mut self,
        pid: &DreamPid,
    ) -> Result<Option<ParkedHibernateOutcome>, TasklessGcBlock> {
        use crate::run_loop::{PendingGc, PendingSystemTaskGcPurpose as Purpose};

        let (state, residents, absence) = self.split_resident_gc_owner(pid)?;
        let Some(mut lease) = residents
            .lease_pid(pid)
            .expect("the original literal GC owner")
        else {
            return Ok(None);
        };
        lease
            .prevalidate_gc_root_scope()
            .map_err(|_| TasklessGcBlock::NotBeam)?;
        let term_lease = state.term_domain_lease();
        let attempted = lease
            .with_active_beam(|scope| {
                let (task, mut heap, store, mut resident) = scope.into_parts();
                let mut seat = resident
                    .pending_gc
                    .take()
                    .expect("the retained literal system task owns its GC seat");
                let Some(PendingGc::SystemTask(pending)) = seat[0].as_mut() else {
                    panic!("literal rehibernate keeps its original system GC purpose");
                };
                let Purpose::LiteralRelease {
                    request,
                    copied,
                    hibernate_reductions,
                    ..
                } = &mut pending.purpose
                else {
                    panic!("only literal release restores its original sleep state");
                };
                assert!(
                    *copied,
                    "hibernate follows the committed literal relocation"
                );
                if let Some(reductions) = *hibernate_reductions {
                    *resident.pending_gc = Some(seat);
                    return Some((
                        None,
                        ParkedHibernateOutcome::Completed {
                            reductions,
                            retirement_incident: false,
                        },
                    ));
                }
                assert!(
                    request.is_some(),
                    "the original completion receipt remains until rehibernate"
                );

                let saved_continuation = task
                    .hibernated_continuation
                    .filter(|_| task.interp.hibernate_park.is_some());
                let pending_continuation = task
                    .pending_hibernate_collection
                    .filter(|_| task.interp.hibernate_park.is_some());
                let continuation = saved_continuation.or(pending_continuation);
                let process_status = resident.process().status.clone();
                let woken_by_message = !resident.process().inbox.message_is_empty()
                    || resident.process().has_staged_message_arrival();
                let sleep_status = matches!(
                    &process_status,
                    ProcessStatus::Waiting | ProcessStatus::Runnable | ProcessStatus::Suspended
                );
                let original_sleep_survives = sleep_status
                    && (saved_continuation.is_some()
                        || (pending_continuation.is_some() && !woken_by_message));
                if !original_sleep_survives {
                    if pending_continuation.is_some() && woken_by_message {
                        task.pending_hibernate_collection = None;
                        // The first hibernate collection had not committed, so
                        // this message cancels its pending sleep request.
                        task.hibernated_continuation = None;
                    }
                    if woken_by_message
                        && matches!(
                            &process_status,
                            ProcessStatus::Waiting | ProcessStatus::Runnable
                        )
                    {
                        resident.process_mut().status = ProcessStatus::Runnable;
                    }
                    *hibernate_reductions = Some(0);
                    *resident.pending_gc = Some(seat);
                    return Some((
                        None,
                        ParkedHibernateOutcome::Completed {
                            reductions: 0,
                            retirement_incident: false,
                        },
                    ));
                }

                let continuation = continuation.expect("the hibernated owner remains asleep");
                task.interp.assert_hibernate_handoff(continuation);
                if let Some(prepared) = task.pending_hibernate_collection {
                    assert_eq!(prepared, continuation);
                } else {
                    task.interp.prepare_hibernate_collection(continuation);
                    task.pending_hibernate_collection = Some(continuation);
                }
                let capacity = crate::root_inventory::hibernate_collection_capacity(
                    &task.interp,
                    continuation,
                );
                let plan = RootCountPlan::hibernate(
                    resident.process(),
                    &task.interp,
                    continuation,
                    task.parked_apply_task(),
                );
                let mut task_roots = task.split_gc_roots();
                let root_scope = RootScope::split_hibernate(
                    resident.process_mut(),
                    &mut task_roots,
                    TaskNativeOwnerAuthority {
                        absence: absence.reborrow(),
                    },
                    continuation,
                    BeamResidentRootAuthorities {
                        state: state.gc_root_authorities(),
                        store,
                    },
                );
                let inventory = HibernateRootInventory::new(root_scope, plan);
                let mut zero_roots = None;
                let collected = heap.collect_with_region_root_inventory_and_max_heap_semantics(
                    term_lease,
                    dreamvm_term::RegionSetCollectionKind::Hibernate,
                    dreamvm_gc::INITIAL_HEAP_SIZE,
                    capacity,
                    |admission| {
                        let inventory = inventory.admit(admission)?;
                        let (roots, zero, post) = inventory.into_process_region_collection_parts();
                        zero_roots = Some(zero);
                        Ok::<_, crate::root_inventory::RootInventoryAdmissionError>((
                            roots, post, None,
                        ))
                    },
                );
                drop(zero_roots);
                let commit = match collected {
                    Ok(commit) => commit,
                    Err(
                        dreamvm_gc::ProcessRegionCollectionFailure::Collection(
                            dreamvm_term::RegionSetCollectionRejection::AllocationFailure,
                        )
                        | dreamvm_gc::ProcessRegionCollectionFailure::Inventory(
                            crate::root_inventory::RootInventoryAdmissionError::Allocation,
                        ),
                    ) => {
                        *resident.pending_gc = Some(seat);
                        return None;
                    }
                    Err(failure) => {
                        panic!("the exact hibernate inventory must collect: {failure:?}")
                    }
                };
                let process = resident.process_mut();
                process
                    .inbox
                    .collection_completed(process.message_queue_data_off_heap());
                task.pending_hibernate_collection = None;
                task.hibernated_continuation = Some(continuation);
                if process_status != ProcessStatus::Suspended {
                    resident.process_mut().status = ProcessStatus::Waiting;
                }
                let semantic_cost = commit.hibernate_reduction_cost(capacity) as u64;
                let scaled = semantic_cost.saturating_mul(
                    dreamvm_interp::LatencyPolicy::COST_MULTIPLIER_NUMERATOR as u64,
                ) / dreamvm_interp::LatencyPolicy::COST_MULTIPLIER_DENOMINATOR as u64;
                let reductions = u32::try_from(scaled).unwrap_or(u32::MAX);
                *hibernate_reductions = Some(reductions);
                let outcome = ParkedHibernateOutcome::Completed {
                    reductions,
                    retirement_incident: commit.retirement_incident,
                };
                *resident.pending_gc = Some(seat);
                let woken_by_message = !resident.process().inbox.message_is_empty()
                    || resident.process().has_staged_message_arrival();
                if process_status != ProcessStatus::Suspended {
                    resident.process_mut().status = if woken_by_message {
                        ProcessStatus::Runnable
                    } else {
                        ProcessStatus::Waiting
                    };
                }
                Some((None::<()>, outcome))
            })
            .map_err(|_| TasklessGcBlock::NotBeam)?;
        lease
            .restore_origin()
            .expect("literal rehibernate restores original membership");
        let Some((_, outcome)) = attempted else {
            return Ok(None);
        };
        Ok(Some(outcome))
    }

    /// Settle the exact root-free CPC dependency without folding a fatal exit.
    ///
    /// The caller qualifies its retained code operation before entering. The
    /// original boxed request remains installed until its non-fallible saved
    /// frame scan completes; then its prebuilt reply publishes off all loans.
    #[cfg(feature = "beam")]
    pub(crate) fn complete_retained_load_code_check(
        &mut self,
        pid: &DreamPid,
        module: &erly_symbols::Atom,
        coordinator: &DreamPid,
        code_server: &std::sync::Arc<std::sync::Mutex<dreamvm_code_server::CodeServer>>,
    ) -> Option<SelectedSystemCodeCheckCompletion> {
        if !self
            .with_resident(pid, |process| {
                process.has_retained_load_code_check(module, coordinator)
            })
            .unwrap_or(false)
        {
            return None;
        }
        let old = code_server
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .old_code_scan_identity(module);
        let (result, reductions) = self.with_beam_task(pid, |task| match old.as_ref() {
            Some(old) => {
                let scan = task.scan_process_code(old);
                (scan.has_live_frame, scan.reductions)
            }
            None => (false, dreamvm_interp::process_code_lookup_reductions()),
        })?;
        let reply = self
            .with_resident_mut(pid, |process| {
                process.take_retained_load_code_check(module, coordinator)
            })
            .flatten()?;
        let mut context = ResidentCallbackContext {
            state: &mut self.state,
            residents: ResidentAccess::Unleased(&mut self.residents),
            current_disposition: &Cell::new(CurrentLeaseDisposition::Restore),
            pending_selected_timer_delivery: None,
        };
        let publication =
            ResidentCallbackContext::publish_process_liveness_reply(&mut context, reply, result);
        Some(SelectedSystemCodeCheckCompletion {
            reductions,
            publication_incident: publication.err(),
        })
    }

    /// Publish selected code-check results for one parked BEAM resident.
    #[cfg(feature = "beam")]
    pub(crate) fn complete_parked_selected_system_code_checks(
        &mut self,
        pid: &DreamPid,
        code_server: &std::sync::Arc<std::sync::Mutex<dreamvm_code_server::CodeServer>>,
    ) -> Result<Option<SelectedSystemCodeCheckCompletion>, TasklessGcBlock> {
        if self.gc_source_is_frozen(pid) {
            return Ok(None);
        }
        let (state, residents, absence) = self.split_resident_gc_owner(pid)?;
        let Some(mut lease) = residents
            .lease_pid(pid)
            .expect("parked code-check completion observes coherent authority")
        else {
            return Ok(None);
        };
        let term_lease = state.term_domain_lease();
        let state_roots = state.gc_root_authorities();
        let native_owner = TaskNativeOwnerAuthority { absence };
        let mut detach_retirement = None;
        let prepared = lease
            .with_active_beam(|scope| {
                let (task, mut heap_scope, store, mut resident) = scope.into_parts();
                let pending = resident
                    .process()
                    .prepare_selected_pending_system_code_checks()
                    .ok()?;
                let mut internal_modules = resident
                    .process()
                    .prepare_internal_system_code_check_modules()
                    .ok()?;
                let mut results = Vec::new();
                results.try_reserve_exact(pending.len()).ok()?;
                let mut internal_results = Vec::new();
                internal_results
                    .try_reserve_exact(internal_modules.len())
                    .ok()?;
                let mut reductions = 0u32;
                for request in &pending {
                    let dreamvm_process::SystemTaskKind::CheckProcessCode { module } =
                        &request.kind
                    else {
                        return None;
                    };
                    let old = code_server
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .old_code_scan_identity(module.atom());
                    let (result, cost) = match old {
                        Some(old) => {
                            let scan = task.scan_process_code(&old);
                            (scan.has_live_frame, scan.reductions)
                        }
                        None => (false, dreamvm_interp::process_code_lookup_reductions()),
                    };
                    results.push(result);
                    reductions = reductions.saturating_add(cost);
                }
                for (module, _) in &internal_modules {
                    let old = code_server
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .old_code_scan_identity(module.atom());
                    let (result, cost) = match old {
                        Some(old) => {
                            let scan = task.scan_process_code(&old);
                            (scan.has_live_frame, scan.reductions)
                        }
                        None => (false, dreamvm_interp::process_code_lookup_reductions()),
                    };
                    internal_results.push(result);
                    reductions = reductions.saturating_add(cost);
                }
                let mut routes = Vec::new();
                routes.try_reserve_exact(pending.len()).ok()?;
                for request in &pending {
                    routes.push(
                        state
                            .prepare_resident_delivery_route(&request.requester)
                            .ok()?,
                    );
                }
                if pending.is_empty() {
                    let internal = resident
                        .process_mut()
                        .drain_pending_internal_system_code_checks(&mut internal_modules);
                    debug_assert_eq!(internal.len(), internal_results.len());
                    return Some((reductions, Vec::new(), internal, internal_results));
                }
                let mut roots = Vec::new();
                roots.try_reserve_exact(pending.len()).ok()?;
                roots.extend(pending.iter().map(|request| request.request_id));
                let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
                let root_plan =
                    RootCountPlan::running(resident.process(), &task.interp, x_extent, y_extent, task.parked_apply_task());
                let root_authorities = BeamResidentRootAuthorities {
                    state: state_roots,
                    store,
                };
                let mut task_roots = task.split_gc_roots();
                let scope = RootScope::split_running(
                    resident.process_mut(),
                    &mut task_roots,
                    native_owner,
                    x_extent,
                    y_extent,
                    root_authorities,
                );
                let inventory = RunningRootInventory::new(scope, root_plan);
                let ids = heap_scope
                    .detach_owned_term_cohort(term_lease, &roots, &mut detach_retirement)
                    .result
                    .ok()?;
                #[allow(
                    clippy::drop_non_drop,
                    reason = "the complete lexical root proof ends before its resident owners resume access"
                )]
                drop(inventory);
                let mut ids = ids.into_terms();
                let mut deliveries = Vec::new();
                deliveries.try_reserve_exact(pending.len()).ok()?;
                for ((request, result), route) in pending.iter().zip(results).zip(routes) {
                    let id = ids.next()?;
                    deliveries.push(
                        route
                            .map(|route| route.prepare_system_task_reply(id, &request.kind, result))
                            .transpose()
                            .ok()?,
                    );
                }
                if ids.next().is_some() {
                    return None;
                }
                resident
                    .process_mut()
                    .commit_selected_pending_system_code_checks(&pending);
                let internal = resident
                    .process_mut()
                    .drain_pending_internal_system_code_checks(&mut internal_modules);
                debug_assert_eq!(internal.len(), internal_results.len());
                Some((reductions, deliveries, internal, internal_results))
            })
            .map_err(|_| TasklessGcBlock::NotBeam)?;
        lease
            .restore_origin()
            .expect("parked code-check completion restores resident membership");
        if let Some(cancellation) = detach_retirement
            && let Err(payload) = cancellation.retire()
        {
            return Ok(Some(SelectedSystemCodeCheckCompletion {
                reductions: 0,
                publication_incident: Some(payload),
            }));
        }
        let Some((reductions, deliveries, internal, internal_results)) = prepared else {
            return Ok(None);
        };
        let mut context = ResidentCallbackContext {
            state,
            residents: ResidentAccess::Unleased(residents),
            current_disposition: &Cell::new(CurrentLeaseDisposition::Restore),
            pending_selected_timer_delivery: None,
        };
        let mut first = None;
        let public_count = deliveries.len();
        let mut internal = internal.into_iter().zip(internal_results).peekable();
        for (public_index, delivery) in deliveries.into_iter().enumerate() {
            while internal
                .peek()
                .is_some_and(|(request, _)| request.public_predecessors() == public_index)
            {
                let (request, result) = internal.next().expect("peeked parked internal CPC");
                let publication = ResidentCallbackContext::publish_process_liveness_reply(
                    &mut context,
                    request.reply,
                    result,
                )
                .map(|_| ());
                retain_first_panic(publication, &mut first);
            }
            if let Some(delivery) = delivery {
                let publication = dreamvm_process::commit_prepared_resident_signal_delivery(
                    &mut context,
                    delivery,
                )
                .map(|_| ());
                retain_first_panic(publication, &mut first);
            }
        }
        for (request, result) in internal {
            debug_assert_eq!(request.public_predecessors(), public_count);
            let publication = ResidentCallbackContext::publish_process_liveness_reply(
                &mut context,
                request.reply,
                result,
            )
            .map(|_| ());
            retain_first_panic(publication, &mut first);
        }
        Ok(Some(SelectedSystemCodeCheckCompletion {
            reductions,
            publication_incident: first,
        }))
    }
}
