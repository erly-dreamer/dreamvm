//! Running selected send preparation and settlement on the active slot.

use crate::process_kernel::send::OwnerLocalSendCopyAttempt;
use crate::process_kernel::*;

#[cfg(feature = "beam")]
impl<'scope> ActiveBeamKernelResidentScope<'scope> {
    /// Borrow the original current-home ingress for one monitor event.
    /// Its original wiring and directory snapshot were selected before the
    /// lease; no route observation is needed here.
    pub(crate) fn system_monitor_sender(&self) -> &dreamvm_node_substrate::HostOpSender {
        self.monitor_ingress_active
            .expect("an ordinary BEAM drive borrows its ingress activation")
            .store(true, Ordering::Relaxed);
        self.classic_datagram_home()
            .expect("an ordinary BEAM drive captures its current-home ingress")
    }

    /// Capture the exact recipient Home while the current resident is leased.
    /// The captured sender remains usable by the original offlease terminal.
    pub(crate) fn ets_transfer_sender(
        &self,
        recipient: &DreamPid,
    ) -> Option<dreamvm_node_substrate::HostOpSender> {
        let local = self.classic_datagram_home()?;
        let Some(router) = self.host_op_router else {
            return Some(local.clone());
        };
        let home = self.context.state.coordination_owner_home(recipient)?;
        if home == router.home {
            Some(local.clone())
        } else {
            router.senders.get(home).cloned()
        }
    }

    pub(crate) fn fitting_send_callback_parts(
        &mut self,
    ) -> (
        &mut ResidentCallbackContext<'scope, 'scope>,
        &mut HostAttachmentStore,
        &mut NativeFiberRegistry,
        Option<&dreamvm_bif_erlang::VmRegistries>,
        Option<NativeSelectedPendingWork<'_>>,
        &'scope dreamvm_process::ResidentSlotRequests,
    ) {
        let pending = self.native_quiet_pending.map(|mut pending| {
            pending.relationship = self.port_birth_trace_head.as_deref();
            pending.online_transitions = self.online_transitions.map(Arc::as_ref);
            pending.migration_home = self.migration_home.as_deref();
            pending
        });
        (
            &mut self.context,
            self.hosts,
            self.fibers,
            self.vm_registries,
            pending,
            self.slot_requests,
        )
    }

    /// Build one destination-neutral native encoding under the sender owner.
    pub(crate) fn build_running_native_send_source(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        source: crate::task::PendingNativeResidentSendSource,
    ) -> RunningNativeEncodeBuild {
        use crate::task::PendingNativeResidentSendSource;
        use dreamvm_gc::{
            ProcessRecoverableOwnedTermBuildFailure,
            ProcessRegionOwnedTermTermBuildPreparationFailure as PreparationFailure,
        };

        let PendingNativeResidentSendSource::Build { owned, plan } = (match source {
            PendingNativeResidentSendSource::Encode(recipe) => {
                let (owned, plan) = recipe.into_parts();
                PendingNativeResidentSendSource::Build { owned, plan }
            }
            PendingNativeResidentSendSource::Owned(source) => {
                return RunningNativeEncodeBuild::Ready {
                    source,
                    retirement_incident: false,
                };
            }
            source @ PendingNativeResidentSendSource::Build { .. } => source,
        }) else {
            unreachable!("one native send source normalizes to its build recipe")
        };
        let mut owned = Some(owned);
        let mut plan = Some(plan);
        let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
        let root_plan = RootCountPlan::running(
            self.process(),
            &task.interp,
            x_extent,
            y_extent,
            task.parked_apply_task(),
        );
        let atom_table = self.context.state.arc_atom_table();
        let mut detach_retirement = None;
        let attempt = self.with_running_root_inventory(
            task,
            x_extent,
            y_extent,
            root_plan,
            |term_lease, inventory| {
                let mut retained_zero_roots = None;
                let installer = heap_scope.prepare_guarded_owned_term_term_build(
                    term_lease,
                    &mut owned,
                    &mut plan,
                    |atom: erly_symbols::Atom| atom_table.intern(atom.as_str()),
                    |admission| {
                        let inventory = inventory.admit(admission)?;
                        let (roots, zero_roots) = inventory.into_process_region_install_parts();
                        retained_zero_roots = Some(zero_roots);
                        Ok::<_, crate::root_inventory::RootInventoryAdmissionError>(roots)
                    },
                );
                let installer = match installer {
                    Ok(installer) => installer,
                    Err(
                        PreparationFailure::Inventory(
                            crate::root_inventory::RootInventoryAdmissionError::Allocation,
                        )
                        | PreparationFailure::RootScratchAllocationFailure,
                    ) => return RunningNativeEncodeBuild::retry(&mut owned, &mut plan),
                    Err(_) => return RunningNativeEncodeBuild::fatal(&mut owned, &mut plan),
                };
                let retained_zero_roots = retained_zero_roots
                    .expect("a prepared native encoding admitted every running root");
                let result = match installer.build_owned(&mut detach_retirement) {
                    Ok((source, _objects, _words, retirement_incident)) => {
                        RunningNativeEncodeBuild::Ready {
                            source,
                            retirement_incident,
                        }
                    }
                    Err(ProcessRecoverableOwnedTermBuildFailure::Install {
                        owned,
                        plan,
                        failure,
                    }) => {
                        let source = PendingNativeResidentSendSource::Build { owned, plan };
                        if failure.rejection
                            == dreamvm_term::RegionSetFragmentInstallRejection::AllocationFailure
                            && !failure.retirement_incident
                        {
                            RunningNativeEncodeBuild::Retry(source)
                        } else {
                            RunningNativeEncodeBuild::Fatal(Some(source))
                        }
                    }
                    Err(
                        ProcessRecoverableOwnedTermBuildFailure::Detach { .. }
                        | ProcessRecoverableOwnedTermBuildFailure::Publication { .. },
                    ) => RunningNativeEncodeBuild::Fatal(None),
                };
                drop(retained_zero_roots);
                result
            },
        );
        if let Some(cancellation) = detach_retirement.take() {
            task.interp.retain_resident_code_mutation_retirement(
                dreamvm_interp::ResidentCodeMutationRetirement::DetachCancellation(cancellation),
            );
        }
        match attempt {
            Ok(attempt) => attempt,
            Err(_) => RunningNativeEncodeBuild::fatal(&mut owned, &mut plan),
        }
    }

    /// Resolve and reserve one selected send destination before source build.
    fn prepare_selected_send_destination(
        &mut self,
        target: crate::task::PendingResidentSendTarget,
        policy: dreamvm_interp::SelectedSendPolicy,
    ) -> Result<PreparedSelectedSendDestination, crate::task::PendingResidentSendTarget> {
        let sender = &self
            .context
            .residents
            .current_process()
            .expect("an active BEAM scope owns its current process")
            .pid;
        prepare_selected_send_destination_in(self.context.state, sender, target, policy)
    }

    /// Prepare the exact synthetic `erlang:send/2` badarg without publishing
    /// an ordinary trace. A rejected heap transaction changes no send state,
    /// so the same request can retry without replaying classification.
    fn prepare_running_selected_send_badarg(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        request: &dreamvm_interp::SelectedSendRequest,
    ) -> Result<bool, dreamvm_interp::SelectedSendFailure> {
        self.prepare_running_selected_send_badarg_qualified(task, heap_scope, request, None)
    }

    fn prepare_running_selected_send_badarg_qualified(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        request: &dreamvm_interp::SelectedSendRequest,
        port: Option<&dreamvm_term::Port>,
    ) -> Result<bool, dreamvm_interp::SelectedSendFailure> {
        use dreamvm_error::{RESIDENT_EXCEPTION_TERM_CAPACITY, ResidentExceptionInstallMetadata};
        use dreamvm_gc::ProcessRegionTermBuildPreparationFailure as PreparationFailure;
        use dreamvm_term::{PreparedTermBuildPlan, RegionSetTermBuildRejection};

        let qualified = match port {
            Some(port) => task.interp.selected_port_send_badarg_matches(
                request,
                port,
                self.identity_domain(),
            )?,
            None => task.interp.selected_send_requires_badarg(request)?,
        };
        if !qualified {
            return Err(dreamvm_interp::SelectedSendFailure::StaleRequest);
        }
        if task.interp.selected_send_badarg_prepared(request)? {
            return Ok(true);
        }
        let (function, arity) = task.interp.selected_send_badarg_signature(request)?;
        let plan = match PreparedTermBuildPlan::build(arity, |builder, roots| {
            let target = builder.existing(
                roots
                    .first()
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            )?;
            let message = builder.existing(
                roots
                    .get(1)
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            )?;
            let nil = builder.nil()?;
            let tail = if arity == 3 {
                let options = builder.existing(
                    roots
                        .get(2)
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                )?;
                builder.cons(options, nil)?
            } else {
                nil
            };
            let tail = builder.cons(message, tail)?;
            let args = builder.cons(target, tail)?;
            let reason = builder.atom(erly_symbols::Atom::known("badarg"))?;
            let module = builder.atom(erly_symbols::Atom::known("erlang"))?;
            let function = builder.atom(erly_symbols::Atom::known(function))?;
            let key = builder.atom(erly_symbols::Atom::known("module"))?;
            let error_module = builder.atom(erly_symbols::Atom::known("erl_erts_errors"))?;
            let error_info = builder.singleton_map(key, error_module)?;
            let roles = builder.tuple(&[reason, module, function, args, error_info])?;
            builder.select_result(roles)
        }) {
            Ok(plan) => plan,
            Err(_) => return Ok(false),
        };
        let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
        let root_plan = RootCountPlan::running(
            self.process(),
            &task.interp,
            x_extent,
            y_extent,
            task.parked_apply_task(),
        );
        let root_map = match root_plan.x_register_prefix_term_build_root_map(arity) {
            Ok(root_map) => root_map,
            Err(_) => return Err(dreamvm_interp::SelectedSendFailure::StaleRequest),
        };
        let atom_table = self.context.state.arc_atom_table();
        let built = self.with_running_root_inventory(
            task,
            x_extent,
            y_extent,
            root_plan,
            |term_lease, inventory| {
                let mut retained_zero_roots = None;
                let prepared = heap_scope.prepare_term_build(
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
                );
                let prepared = match prepared {
                    Ok(prepared) => prepared,
                    Err(
                        PreparationFailure::Inventory(_)
                        | PreparationFailure::Plan(_)
                        | PreparationFailure::Pins(_)
                        | PreparationFailure::RootScratchAllocationFailure
                        | PreparationFailure::EncodeFenced
                        | PreparationFailure::TermDomain(
                            dreamvm_term::TermDomainClockRejection::Closing,
                        ),
                    ) => return Ok(None),
                    Err(PreparationFailure::TermDomain(_)) => {
                        return Err(dreamvm_interp::SelectedSendFailure::Detach);
                    }
                };
                let retained_zero_roots =
                    retained_zero_roots.ok_or(dreamvm_interp::SelectedSendFailure::Detach)?;
                let commit = match prepared.build() {
                    Ok(commit) => commit,
                    Err(_) => return Ok(None),
                };
                let (built, _objects, _words, retirement_incident) = commit.into_parts();
                drop(retained_zero_roots);
                if retirement_incident {
                    return Err(dreamvm_interp::SelectedSendFailure::Detach);
                }
                Ok(Some(built))
            },
        );
        let built = match built {
            Ok(Ok(Some(built))) => built,
            Ok(Ok(None)) | Err(_) => return Ok(false),
            Ok(Err(failure)) => return Err(failure),
        };
        let owner_nil = heap_scope.nil();
        let mut installed = [owner_nil; RESIDENT_EXCEPTION_TERM_CAPACITY];
        let _literal_area_admissions = heap_scope
            .unpack_built_tuple_into_slice(built, &mut installed[..5])
            .map_err(|_| dreamvm_interp::SelectedSendFailure::Detach)?;
        let exception = ResidentExceptionInstallMetadata::bif_error_with_synthetic_frame(3)
            .finish_installed(installed, owner_nil);
        match port {
            Some(port) => task.interp.install_selected_port_send_badarg(
                request,
                port,
                self.identity_domain(),
                exception,
            )?,
            None => task
                .interp
                .install_selected_send_badarg(request, exception)?,
        }
        Ok(true)
    }

    /// Settle one selected BEAM or native send in OTP publication order.
    ///
    /// Target liveness is frozen before source detach. Every ordinary trace,
    /// sequential trace, and payload destination batch must then prepare
    /// successfully before the first publication. The final uninterrupted
    /// pass commits ordinary trace, sequential SEND, and payload in that
    /// order, so retry can neither replay an event nor expose the message
    /// before its traces.
    pub(crate) fn settle_running_selected_send(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        port_table: &mut dreamvm_port::PortTable,
        pending: crate::task::PendingResidentSend,
    ) -> RunningResidentSendSettlement {
        let mut disposition = crate::task::SelectedPortTracePending::ResourceRefusal;
        self.settle_running_selected_send_with_progress(
            task,
            heap_scope,
            port_table,
            pending,
            &mut disposition,
        )
    }

    // Normalization must finish before prepared publication opens the inbox
    // importer. Keeping sibling producer temporaries in that active frame can
    // exhaust the ordinary scheduler stack even without recursive calls.
    #[inline(never)]
    #[allow(
        clippy::result_large_err,
        reason = "normalization returns the original move-only retry or terminal carrier without adding allocation"
    )]
    fn prepare_running_selected_send(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        port_table: &mut dreamvm_port::PortTable,
        pending: crate::task::PendingResidentSend,
        vm: &dreamvm_bif_erlang::VmRegistries,
    ) -> Result<crate::task::PendingResidentSend, RunningResidentSendSettlement> {
        // Successful source-free admission advances the original send; it
        // does not create an OTP scheduling boundary. Continue into one
        // bounded source slice under the same roots and authored call debit.
        let pending = match pending {
            pending @ crate::task::PendingResidentSend::BeamUnprepared { .. } => self
                .prepare_running_selected_send_beam_unprepared(
                    task, heap_scope, port_table, pending, vm,
                )?,
            pending => pending,
        };
        let pending =
            self.prepare_running_selected_send_source(task, heap_scope, port_table, pending, vm)?;
        self.prepare_running_selected_send_traces(task, heap_scope, port_table, pending, vm)
    }

    #[inline(never)]
    #[allow(
        clippy::result_large_err,
        reason = "return the original move-only preparation carrier without allocation"
    )]
    fn prepare_running_selected_send_source(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        port_table: &mut dreamvm_port::PortTable,
        pending: crate::task::PendingResidentSend,
        vm: &dreamvm_bif_erlang::VmRegistries,
    ) -> Result<crate::task::PendingResidentSend, RunningResidentSendSettlement> {
        use crate::task::PendingResidentSend;
        match pending {
            pending @ PendingResidentSend::BeamUnprepared { .. } => self
                .prepare_running_selected_send_beam_unprepared(
                    task, heap_scope, port_table, pending, vm,
                ),
            pending @ PendingResidentSend::BeamPreparing { .. } => self
                .prepare_running_selected_send_beam_preparing(
                    task, heap_scope, port_table, pending, vm,
                ),
            pending @ PendingResidentSend::RuntimeDebuggerUnprepared { .. } => self
                .prepare_running_selected_send_runtime_debugger_unprepared(
                    task, heap_scope, port_table, pending, vm,
                ),
            preparing @ PendingResidentSend::RuntimeDebuggerPreparing { .. } => Ok(preparing),
            pending @ PendingResidentSend::NativeUnprepared { .. } => self
                .prepare_running_selected_send_native_unprepared(
                    task, heap_scope, port_table, pending, vm,
                ),
            preparing @ PendingResidentSend::NativePreparing { .. } => Ok(preparing),
            detaching @ PendingResidentSend::NativeDetaching { .. } => Ok(detaching),
            paid @ PendingResidentSend::NativePaidProgress { .. } => Ok(paid),
            prepared @ PendingResidentSend::SourcesPrepared { .. } => Ok(prepared),
            prepared @ PendingResidentSend::Prepared { .. } => Ok(prepared),
            pending @ PendingResidentSend::ClassicDatagram(_) => Ok(pending),
        }
    }

    #[inline(never)]
    #[allow(
        clippy::result_large_err,
        reason = "return the original move-only preparation carrier without allocation"
    )]
    fn prepare_running_selected_send_traces(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        port_table: &mut dreamvm_port::PortTable,
        pending: crate::task::PendingResidentSend,
        vm: &dreamvm_bif_erlang::VmRegistries,
    ) -> Result<crate::task::PendingResidentSend, RunningResidentSendSettlement> {
        use crate::task::PendingResidentSend;
        match pending {
            pending @ PendingResidentSend::SourcesPrepared { .. } => self
                .prepare_running_selected_send_sources_prepared(
                    task, heap_scope, port_table, pending, vm,
                ),
            pending @ PendingResidentSend::RuntimeDebuggerPreparing { .. } => self
                .prepare_running_selected_send_runtime_debugger_preparing(
                    task, heap_scope, port_table, pending, vm,
                ),
            pending @ PendingResidentSend::NativeDetaching { .. } => {
                self.prepare_running_selected_send_native_detaching(task, heap_scope, pending)
            }
            pending @ PendingResidentSend::NativePaidProgress { .. } => {
                self.prepare_running_selected_send_native_paid_progress(task, heap_scope, pending)
            }
            pending @ PendingResidentSend::NativePreparing { .. } => self
                .prepare_running_selected_send_native_preparing(
                    task, heap_scope, port_table, pending, vm,
                ),
            prepared @ PendingResidentSend::Prepared { .. } => Ok(prepared),
            _ => unreachable!("one native send normalizes before destination settlement"),
        }
    }

    #[inline(never)]
    #[allow(
        clippy::result_large_err,
        reason = "return the original move-only preparation carrier without allocation"
    )]
    fn prepare_running_selected_send_beam_unprepared(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        port_table: &mut dreamvm_port::PortTable,
        pending: crate::task::PendingResidentSend,
        vm: &dreamvm_bif_erlang::VmRegistries,
    ) -> Result<crate::task::PendingResidentSend, RunningResidentSendSettlement> {
        use crate::task::PendingResidentSend;
        use dreamvm_interp::SelectedSendFailure as Failure;
        use dreamvm_process::ResidentSendTraceOperation;
        let PendingResidentSend::BeamUnprepared { request } = pending else {
            unreachable!("the selected send dispatcher preserves its exact phase");
        };

        let (target, routes, policy) = match task.interp.selected_send_snapshot(&request) {
            Ok(snapshot) => snapshot,
            Err(failure) => return Err(RunningResidentSendSettlement::Fatal(failure)),
        };
        if selected_send_noconnect_short_circuit(self.context.state, vm, &target, policy) {
            if let Err(failure) = task.interp.validate_selected_send_completion(&request) {
                return Err(RunningResidentSendSettlement::Fatal(failure));
            }
            let terms = dreamvm_process::ProcessTermContext::new(heap_scope);
            let result = match task.interp.prepare_selected_send_atom_completion(
                &request,
                &terms,
                self.context.state.atom_table(),
                "noconnect",
            ) {
                Ok(result) => result,
                Err(failure) => return Err(RunningResidentSendSettlement::Fatal(failure)),
            };
            task.interp.complete_selected_send(request, result);
            return Err(RunningResidentSendSettlement::Installed(
                crate::task::PendingResidentSendOutcome::BeamContinue,
            ));
        }
        let badarg = match task.interp.selected_send_requires_badarg(&request) {
            Ok(badarg) => badarg,
            Err(failure) => return Err(RunningResidentSendSettlement::Fatal(failure)),
        };
        if badarg {
            match self.prepare_running_selected_send_badarg(task, heap_scope, &request) {
                Ok(true) => {}
                Ok(false) => {
                    return Err(RunningResidentSendSettlement::Retry(
                        PendingResidentSend::BeamUnprepared { request },
                    ));
                }
                Err(failure) => {
                    return Err(RunningResidentSendSettlement::Fatal(failure));
                }
            }
        }
        let mut original_port_home = None;
        if let dreamvm_interp::SelectedSendTarget::Port { port, .. } = &target {
            match port_table.selected_port_home(port) {
                Ok(Some(home)) => original_port_home = Some(home),
                Ok(None) => {
                    if let Err(failure) = task.interp.validate_selected_send_completion(&request) {
                        return Err(RunningResidentSendSettlement::Fatal(failure));
                    }
                    let terms = dreamvm_process::ProcessTermContext::new(heap_scope);
                    let result = match task.interp.prepare_selected_send_completion(
                        &request,
                        &terms,
                        self.context.state.atom_table(),
                    ) {
                        Ok(result) => result,
                        Err(failure) => {
                            return Err(RunningResidentSendSettlement::Fatal(failure));
                        }
                    };
                    self.process_mut()
                        .push_saved_call(dreamvm_process::SavedCallEvent::Send);
                    task.interp.complete_selected_send(request, result);
                    return Err(RunningResidentSendSettlement::Installed(
                        crate::task::PendingResidentSendOutcome::BeamContinue,
                    ));
                }
                Err(dreamvm_port::PortIdentityError::Storage) => {
                    return Err(RunningResidentSendSettlement::Retry(
                        PendingResidentSend::BeamUnprepared { request },
                    ));
                }
                Err(
                    dreamvm_port::PortIdentityError::NonLocalPid
                    | dreamvm_port::PortIdentityError::NonLocalPort
                    | dreamvm_port::PortIdentityError::NonLocalRef,
                ) => return Err(RunningResidentSendSettlement::Fatal(Failure::Detach)),
            }
        }
        let (mut destination, trace_target, additional_trace_target, seq_trace_receiver, operation) =
            match target {
                dreamvm_interp::SelectedSendTarget::InvalidTraceable { .. } => (
                    crate::task::PendingResidentSendDestination::Dead,
                    None,
                    None,
                    None,
                    ResidentSendTraceOperation::Send,
                ),
                target => {
                    let PreparedSelectedSendDestination {
                        destination,
                        trace_target,
                        additional_trace_target,
                        seq_trace_receiver,
                        operation,
                    } = match self.prepare_selected_send_destination(target.into(), policy) {
                        Ok(prepared) => prepared,
                        Err(_) => {
                            return Err(RunningResidentSendSettlement::Retry(
                                PendingResidentSend::BeamUnprepared { request },
                            ));
                        }
                    };
                    (
                        destination,
                        Some(trace_target),
                        additional_trace_target,
                        seq_trace_receiver,
                        operation,
                    )
                }
            };
        if let crate::task::PendingResidentSendDestination::Port { home, .. } = &mut destination {
            *home = original_port_home;
        }
        let ordinary_count = routes
            .len()
            .checked_mul(1 + usize::from(additional_trace_target.is_some()));
        let mut ordinary = Vec::new();
        if ordinary_count.is_none_or(|count| ordinary.try_reserve_exact(count).is_err()) {
            return Err(RunningResidentSendSettlement::Retry(
                PendingResidentSend::BeamUnprepared { request },
            ));
        }
        Ok(PendingResidentSend::BeamPreparing {
            request,
            destination,
            trace_target,
            additional_trace_target,
            seq_trace_receiver,
            operation,
            routes,
            ordinary,
        })
    }

    #[inline(never)]
    #[allow(
        clippy::type_complexity,
        reason = "preserve original native-owner refusal and move-only detach outcomes"
    )]
    fn advance_running_selected_send_source_detach(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        request: &dreamvm_interp::SelectedSendRequest,
        ordinary_trace_count: usize,
        seq_trace_effect: dreamvm_process::ResidentSendSeqTraceEffect,
        observe_local_copy: bool,
    ) -> Result<
        Result<
            crate::root_inventory::RunningResidentSendDetachOutcome,
            crate::root_inventory::RunningResidentSendPreparationFailure,
        >,
        TasklessGcBlock,
    > {
        use crate::root_inventory::{
            RunningResidentSendDetachOutcome, RunningResidentSendPreparationFailure as Failure,
        };

        use dreamvm_process::{
            ResidentSendAuthoredTargetSource as AuthoredSource,
            ResidentSendSourceDetachProgress as Progress,
        };

        let pid = &self.process().pid;
        if self.fibers.contains(pid) {
            return Err(TasklessGcBlock::NativeFiber);
        }
        if self.hosts.contains(pid) {
            return Err(TasklessGcBlock::RustHost);
        }
        let term_lease = self.context.state.term_domain_lease();
        let ResidentAccess::Current(resident) = &mut self.context.residents else {
            unreachable!("an active BEAM detach owns its current resident")
        };
        let process = resident.process_mut();
        let interp = &mut task.interp;
        let term_context = dreamvm_process::ProcessTermContext::new(heap_scope);
        // Detachment copies into new immutable backing and never collects or
        // relocates this owner. The original request/session remain rooted in
        // the same interpreter between steps; lower refresh qualifies every
        // retained coordinate again after an intervening collection.
        let mut advance = || -> Result<_, Failure> {
            if !interp
                .selected_send_detach_installed(request)
                .map_err(Failure::Request)?
            {
                let message = interp
                    .selected_send_message_word(request)
                    .map_err(Failure::Request)?;
                let port_target = interp
                    .selected_send_targets_port(request)
                    .map_err(Failure::Request)?;
                let detach = if port_target {
                    let project_command_data = interp
                        .selected_port_send_projects_command_data(request)
                        .map_err(Failure::Request)?;
                    let include_message_return = interp
                        .selected_port_send_includes_message_return(request)
                        .map_err(Failure::Request)?;
                    term_context.start_exact_resident_port_send_source_detach(
                        process,
                        term_lease,
                        message,
                        project_command_data,
                        include_message_return,
                        ordinary_trace_count,
                        seq_trace_effect,
                    )
                } else {
                    let authored_trace_target = interp
                        .selected_send_authored_target_word(request)
                        .map_err(Failure::Request)?
                        .map(AuthoredSource::from_request_rooted_word);
                    term_context.start_exact_resident_send_source_detach(
                        process,
                        term_lease,
                        message,
                        ordinary_trace_count,
                        seq_trace_effect,
                        authored_trace_target,
                        observe_local_copy,
                    )
                }
                .map_err(Failure::Source)?;
                interp
                    .install_selected_send_detach(request, detach)
                    .map_err(Failure::Request)?;
            }

            let budget = interp.resident_detach_work_allowance();
            let step = interp
                .with_selected_send_detach_mut(request, |detach| {
                    term_context
                        .advance_exact_resident_send_source_detach(term_lease, detach, budget)
                })
                .map_err(Failure::Request)?;
            interp.charge_resident_detach_work(step.work_performed);
            let progress = step.result.map_err(Failure::Source)?;
            let outcome = match progress {
                Progress::Pending => RunningResidentSendDetachOutcome::Retry,
                Progress::Ready => {
                    let mut detach = interp
                        .take_selected_send_detach(request)
                        .map_err(Failure::Request)?;
                    let finish = term_context.finish_exact_resident_send_source_detach(
                        process,
                        term_lease,
                        &mut detach,
                    );
                    interp.charge_resident_detach_work(finish.work_performed);
                    let sources = match finish.result {
                        Ok(sources) => sources,
                        Err(error) => {
                            interp
                                .restore_selected_send_detach(request, detach)
                                .map_err(Failure::Request)?;
                            return Err(Failure::Source(error));
                        }
                    };
                    if detach.has_deferred_send_token() {
                        interp
                            .restore_selected_send_detach(request, detach)
                            .map_err(Failure::Request)?;
                    }
                    RunningResidentSendDetachOutcome::Ready { sources }
                }
            };
            Ok(outcome)
        };
        Ok(advance())
    }

    #[inline(never)]
    /// Attempt the original untraced same-owner arrival before Fragment detach.
    /// Every miss retains the exact route and the sender's rooted request.
    #[allow(
        clippy::result_large_err,
        reason = "miss retains the original delivery route"
    )]
    pub(crate) fn try_running_same_owner_send_copy(
        &mut self,
        containment: &mut PreparedRunningProcessBifContainment,
        source: &mut dreamvm_gc::ProcessTermScope<'_>,
        route: dreamvm_process::PreparedResidentDeliveryRoute,
        priority: bool,
        message: dreamvm_term::ExecutionWord,
        copy_debit: &mut Option<u32>,
    ) -> Result<dreamvm_process::PreparedResidentDeliveryRoute, ()> {
        let sender = self.process().pid.clone();
        let route = match commit_owner_local_send_copy(
            &mut self.context,
            containment,
            source,
            route,
            priority,
            message,
            &sender,
            self.vm_registries,
            copy_debit,
        ) {
            OwnerLocalSendCopyAttempt::Unavailable(route) => route,
            OwnerLocalSendCopyAttempt::Declined(route) => return Ok(route),
            OwnerLocalSendCopyAttempt::Consumed => return Err(()),
        };
        if route
            .same_owner_arrival_pid()
            .is_none_or(|target| self.context.pending_local_monitor_for(target).is_some())
        {
            return Ok(route);
        }
        let from = dreamvm_resources::SelectedMessageFrom::Process(self.process().pid.clone());
        let outcome = route.with_same_owner_message_arrival(
            &mut self.context,
            |owner, target_pid, arrival| {
                let lease = owner.state.term_domain_lease();
                let mut published = false;
                let result = owner.residents.with_stopped_peer_terms(
                    target_pid,
                    |peer, mut target, stopped_stack_words, _| {
                        let Some(stack_words) = stopped_stack_words else {
                            return false;
                        };
                        let off_heap = peer.effective_message_queue_data_off_heap();
                        let incoming = crate::process_kernel::send::reserve_selected_signal_copy_envelope(
                            target.incoming_message_allocation(!off_heap, stack_words),
                            None, priority,
                        );
                        let Some((locator, batch)) = peer.inbox.prepare_same_owner_arrival(
                            target.nil(),
                            priority,
                            from,
                            dreamvm_process::inbox::InboxMessageDataMode::from_off_heap(
                                off_heap,
                            ),
                        ) else {
                            return false;
                        };
                        let accepted = if let Some(mut slot) =
                            peer.prepare_same_owner_arrival_install(&locator)
                        {
                            target
                                .with_prepared_resident_message_copy(
                                    source,
                                    lease,
                                    &[message],
                                    incoming,
                                    |copy| {
                                        let Some(copy) = copy else {
                                            return false;
                                        };
                                        let Some(words) = copy.message_copy_words(0) else {
                                            return false;
                                        };
                                        let debit = crate::process_kernel::send::selected_message_copy_debit(
                                            words, None, priority, off_heap,
                                            copy.requires_fragment_slot(),
                                        );
                                        let fragment_words = copy.fragment_words();
                                        arrival.commit_with(batch, || {
                                            let Ok(built) = copy.commit_with_fragment_slot(|| {
                                                slot.try_reserve_fragment_slot(fragment_words)
                                                    .map_err(|_| {
                                                        dreamvm_term::RegionSetTermBuildRejection::Allocation
                                                    })
                                            }) else {
                                                return false;
                                            };
                                            *copy_debit = Some(debit);
                                            if slot.install(built).is_err() {
                                                unreachable!(
                                                    "one prequalified copy fills its original receiver row"
                                                );
                                            }
                                            true
                                        })
                                    },
                                )
                                .unwrap_or(false)
                        } else {
                            false
                        };
                        if !accepted {
                            peer.inbox.cancel_same_owner_arrival(&locator);
                        }
                        published = accepted;
                        accepted
                    },
                );
                // A post-publication seat refusal cannot turn an accepted
                // queue entry into a retry of the original sender request.
                published || result.ok().flatten().unwrap_or(false)
            },
        );
        match outcome {
            Ok(Ok(true)) => Err(()),
            Ok(Ok(false)) => {
                unreachable!("same-owner admission returns accepted or its original batch")
            }
            Ok(Err((route, batch))) => {
                drop(batch);
                Ok(route)
            }
            Err(incident) => {
                // Queue publication already owns the rooted row. Contain the
                // original wake incident without replaying the accepted send.
                containment.terminal.holder_drop_panic = Some(incident);
                Err(())
            }
        }
    }

    #[allow(
        clippy::result_large_err,
        reason = "return the original move-only preparation carrier without allocation"
    )]
    fn prepare_running_selected_send_beam_preparing(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        _port_table: &mut dreamvm_port::PortTable,
        pending: crate::task::PendingResidentSend,
        vm: &dreamvm_bif_erlang::VmRegistries,
    ) -> Result<crate::task::PendingResidentSend, RunningResidentSendSettlement> {
        use crate::task::{
            PendingResidentOrdinarySendTrace, PendingResidentSend, PendingResidentSeqTraceSend,
        };
        use dreamvm_interp::SelectedSendFailure as Failure;
        let PendingResidentSend::BeamPreparing {
            request,
            destination,
            trace_target,
            additional_trace_target,
            seq_trace_receiver,
            operation,
            routes,
            mut ordinary,
        } = pending
        else {
            unreachable!("the selected send dispatcher preserves its exact phase");
        };
        let destination = if routes.is_empty()
            // A trace destination exists even for an ordinary tokenless send.
            // Current tokens still require canonical propagation and events.
            && !(seq_trace_receiver.is_some() && self.process().has_selected_seq_trace_token())
            && ordinary.is_empty()
            && matches!(
                task.interp.selected_send_detach_installed(&request),
                Ok(false)
            ) {
            match destination {
                crate::task::PendingResidentSendDestination::LocalPid {
                    route,
                    priority,
                    roots,
                } if roots.is_empty() => {
                    let message = match task.interp.selected_send_message_word(&request) {
                        Ok(message) => message,
                        Err(failure) => return Err(RunningResidentSendSettlement::Fatal(failure)),
                    };
                    let result = {
                        let terms = dreamvm_process::ProcessTermContext::new(heap_scope);
                        match task.interp.prepare_selected_send_completion(
                            &request,
                            &terms,
                            self.context.state.atom_table(),
                        ) {
                            Ok(result) => result,
                            Err(failure) => {
                                return Err(RunningResidentSendSettlement::Fatal(failure));
                            }
                        }
                    };
                    let mut copy_debit = None;
                    match self.prepare_running_process_bif_postpublication_containment() {
                        Ok(mut containment) => match self.try_running_same_owner_send_copy(
                            &mut containment,
                            heap_scope,
                            route,
                            priority,
                            message,
                            &mut copy_debit,
                        ) {
                            Ok(route) => crate::task::PendingResidentSendDestination::LocalPid {
                                route,
                                priority,
                                roots,
                            },
                            Err(()) => {
                                let Some(copy_debit) = copy_debit else {
                                    return Err(self.finish_selected_beam_send_postpublication(
                                        task,
                                        heap_scope,
                                        containment,
                                    ));
                                };
                                task.interp.settle_selected_send_copy(&request, copy_debit);
                                return Err(self.finish_selected_beam_send_after_publication(
                                    task,
                                    heap_scope,
                                    request,
                                    result,
                                    containment,
                                ));
                            }
                        },
                        Err(_) => crate::task::PendingResidentSendDestination::LocalPid {
                            route,
                            priority,
                            roots,
                        },
                    }
                }
                crate::task::PendingResidentSendDestination::LocalAlias {
                    alias,
                    route,
                    priority,
                    roots,
                } if roots.is_empty() => {
                    let message = match task.interp.selected_send_message_word(&request) {
                        Ok(message) => message,
                        Err(failure) => return Err(RunningResidentSendSettlement::Fatal(failure)),
                    };
                    let result = {
                        let terms = dreamvm_process::ProcessTermContext::new(heap_scope);
                        match task.interp.prepare_selected_send_completion(
                            &request,
                            &terms,
                            self.context.state.atom_table(),
                        ) {
                            Ok(result) => result,
                            Err(failure) => {
                                return Err(RunningResidentSendSettlement::Fatal(failure));
                            }
                        }
                    };
                    let mut copy_debit = None;
                    let work_budget = task.interp.resident_detach_work_allowance();
                    let mut work_performed = 0;
                    match self.prepare_running_process_bif_postpublication_containment() {
                        Ok(mut containment) => {
                            let attempt = self.try_running_same_owner_alias_copy(
                                &mut containment,
                                heap_scope,
                                route,
                                &alias,
                                priority,
                                message,
                                task.interp.stack_words,
                                work_budget,
                                &mut work_performed,
                                &mut copy_debit,
                            );
                            task.interp.charge_resident_detach_work(work_performed);
                            match attempt {
                                Ok(route) => {
                                    crate::task::PendingResidentSendDestination::LocalAlias {
                                        alias,
                                        route,
                                        priority,
                                        roots,
                                    }
                                }
                                Err(()) => {
                                    let Some(copy_debit) = copy_debit else {
                                        return Err(self
                                            .finish_selected_beam_send_postpublication(
                                                task,
                                                heap_scope,
                                                containment,
                                            ));
                                    };
                                    task.interp.settle_selected_send_copy(&request, copy_debit);
                                    return Err(self.finish_selected_beam_send_after_publication(
                                        task,
                                        heap_scope,
                                        request,
                                        result,
                                        containment,
                                    ));
                                }
                            }
                        }
                        Err(_) => crate::task::PendingResidentSendDestination::LocalAlias {
                            alias,
                            route,
                            priority,
                            roots,
                        },
                    }
                }
                destination => destination,
            }
        } else {
            destination
        };
        let prepared = {
            let ordinary_trace_count = routes
                .len()
                .saturating_mul(1 + usize::from(additional_trace_target.is_some()));
            let detach = self.advance_running_selected_send_source_detach(
                task,
                heap_scope,
                &request,
                ordinary_trace_count,
                if seq_trace_receiver.is_some() {
                    dreamvm_process::ResidentSendSeqTraceEffect::AdvanceAndEmit
                } else {
                    dreamvm_process::ResidentSendSeqTraceEffect::SuppressBeforeDelivery
                },
                matches!(
                    destination,
                    crate::task::PendingResidentSendDestination::LocalPid { .. }
                        | crate::task::PendingResidentSendDestination::LocalAlias { .. }
                ),
            );
            let sources = match detach {
                Ok(Ok(crate::root_inventory::RunningResidentSendDetachOutcome::Ready {
                    sources,
                })) => sources,
                Ok(Ok(crate::root_inventory::RunningResidentSendDetachOutcome::Retry)) => {
                    return Err(RunningResidentSendSettlement::Retry(
                        PendingResidentSend::BeamPreparing {
                            request,
                            destination,
                            trace_target,
                            additional_trace_target,
                            seq_trace_receiver,
                            operation,
                            routes,
                            ordinary,
                        },
                    ));
                }
                Ok(Err(crate::root_inventory::RunningResidentSendPreparationFailure::Request(
                    failure,
                ))) => return Err(RunningResidentSendSettlement::Fatal(failure)),
                Ok(Err(crate::root_inventory::RunningResidentSendPreparationFailure::Source(
                    ref error,
                ))) if error.is_allocation_retry() => {
                    return Err(RunningResidentSendSettlement::Retry(
                        PendingResidentSend::BeamPreparing {
                            request,
                            destination,
                            trace_target,
                            additional_trace_target,
                            seq_trace_receiver,
                            operation,
                            routes,
                            ordinary,
                        },
                    ));
                }
                Err(_) => {
                    return Err(RunningResidentSendSettlement::Retry(
                        PendingResidentSend::BeamPreparing {
                            request,
                            destination,
                            trace_target,
                            additional_trace_target,
                            seq_trace_receiver,
                            operation,
                            routes,
                            ordinary,
                        },
                    ));
                }
                Ok(Err(crate::root_inventory::RunningResidentSendPreparationFailure::Source(
                    _,
                ))) => {
                    let failure = task
                        .interp
                        .abort_selected_send(&request)
                        .err()
                        .unwrap_or(Failure::Detach);
                    return Err(RunningResidentSendSettlement::Fatal(failure));
                }
            };
            if destination.is_port() {
                let (command_data, return_message, ordinary_messages, seq_trace_event) =
                    sources.into_port_parts();
                if ordinary_messages.len() != ordinary_trace_count {
                    drop((
                        command_data,
                        return_message,
                        ordinary_messages,
                        seq_trace_event,
                    ));
                    let failure = task
                        .interp
                        .abort_selected_send(&request)
                        .err()
                        .unwrap_or(Failure::Detach);
                    return Err(RunningResidentSendSettlement::Fatal(failure));
                }
                let sender = self.process().pid.clone();
                let Some(trace_target) = trace_target else {
                    drop((
                        command_data,
                        return_message,
                        ordinary_messages,
                        seq_trace_event,
                    ));
                    let failure = task
                        .interp
                        .abort_selected_send(&request)
                        .err()
                        .unwrap_or(Failure::Detach);
                    return Err(RunningResidentSendSettlement::Fatal(failure));
                };
                let mut ordinary_messages = ordinary_messages.into_iter();
                for target in std::iter::once(trace_target).chain(additional_trace_target) {
                    for route in routes.iter().cloned() {
                        let ordinary_message = ordinary_messages
                            .next()
                            .expect("one port trace source exists for every frozen route");
                        let (route, recipe) =
                            dreamvm_bif_erlang::trace::prepare_selected_send_event(
                                route,
                                ordinary_message,
                                &sender,
                                target.clone(),
                                operation,
                            );
                        ordinary.push(PendingResidentOrdinarySendTrace::from_recipe(route, recipe));
                    }
                }
                debug_assert!(ordinary_messages.next().is_none());
                let seq_trace = match (seq_trace_event, seq_trace_receiver) {
                    (None, _) => None,
                    (Some((seq_message, token)), Some(seq_trace_receiver)) => {
                        match dreamvm_bif_erlang::seq_trace::prepare_selected_send_event(
                            vm,
                            seq_trace_receiver,
                            seq_message,
                            token,
                        ) {
                            Ok(Some((tracer, recipe))) => {
                                Some(PendingResidentSeqTraceSend::Recipe { tracer, recipe })
                            }
                            Ok(None) => None,
                            Err((message_source, token_source)) => {
                                drop((
                                    message_source,
                                    token_source,
                                    command_data,
                                    return_message,
                                    ordinary,
                                ));
                                let failure = task
                                    .interp
                                    .abort_selected_send(&request)
                                    .err()
                                    .unwrap_or(Failure::Detach);
                                return Err(RunningResidentSendSettlement::Fatal(failure));
                            }
                        }
                    }
                    (Some((seq_message, token)), None) => {
                        drop((seq_message, token, command_data, return_message, ordinary));
                        let failure = task
                            .interp
                            .abort_selected_send(&request)
                            .err()
                            .unwrap_or(Failure::Detach);
                        return Err(RunningResidentSendSettlement::Fatal(failure));
                    }
                };
                let payload = destination.bind_port_payload(command_data, return_message);
                return Err(RunningResidentSendSettlement::Retry(
                    PendingResidentSend::Prepared {
                        admission: None,
                        completion: crate::task::PendingResidentSendCompletion::Beam(request),
                        ordinary: crate::task::prepared_resident_send_traces_from_fresh(ordinary),
                        seq_trace,
                        payload,
                    },
                ));
            }
            let (
                payload_message,
                ordinary_messages,
                seq_trace_event,
                authored_trace_targets,
                copy_observation,
            ) = sources.into_parts();
            if ordinary_messages.len() != routes.len() {
                drop((
                    payload_message,
                    ordinary_messages,
                    seq_trace_event,
                    authored_trace_targets,
                ));
                let failure = task
                    .interp
                    .abort_selected_send(&request)
                    .err()
                    .unwrap_or(Failure::Detach);
                return Err(RunningResidentSendSettlement::Fatal(failure));
            }
            let sender = self.process().pid.clone();
            match trace_target {
                Some(trace_target) => {
                    if !authored_trace_targets.is_empty() {
                        drop((
                            payload_message,
                            ordinary_messages,
                            seq_trace_event,
                            authored_trace_targets,
                        ));
                        return Err(RunningResidentSendSettlement::Fatal(Failure::Detach));
                    }
                    for (route, ordinary_message) in routes.into_iter().zip(ordinary_messages) {
                        let (route, recipe) =
                            dreamvm_bif_erlang::trace::prepare_selected_send_event(
                                route,
                                ordinary_message,
                                &sender,
                                trace_target.clone(),
                                operation,
                            );
                        ordinary.push(PendingResidentOrdinarySendTrace::from_recipe(route, recipe));
                    }
                }
                None => {
                    if authored_trace_targets.len() != routes.len() {
                        drop((
                            payload_message,
                            ordinary_messages,
                            seq_trace_event,
                            authored_trace_targets,
                        ));
                        return Err(RunningResidentSendSettlement::Fatal(Failure::Detach));
                    }
                    for ((route, ordinary_message), authored_target) in routes
                        .into_iter()
                        .zip(ordinary_messages)
                        .zip(authored_trace_targets)
                    {
                        let (route, recipe) = dreamvm_bif_erlang::trace::prepare_selected_send_event_with_owned_target(
                                    route,
                                    ordinary_message,
                                    &sender,
                                    authored_target,
                                    operation,
                                );
                        ordinary.push(PendingResidentOrdinarySendTrace::from_recipe(route, recipe));
                    }
                }
            }
            let seq_trace = match (seq_trace_event, seq_trace_receiver) {
                (None, _) => None,
                (Some((seq_message, token)), Some(seq_trace_receiver)) => {
                    match dreamvm_bif_erlang::seq_trace::prepare_selected_send_event(
                        vm,
                        seq_trace_receiver,
                        seq_message,
                        token,
                    ) {
                        Ok(Some((tracer, recipe))) => {
                            Some(PendingResidentSeqTraceSend::Recipe { tracer, recipe })
                        }
                        Ok(None) => None,
                        Err((message_source, token_source)) => {
                            drop((message_source, token_source, payload_message, ordinary));
                            let failure = task
                                .interp
                                .abort_selected_send(&request)
                                .err()
                                .unwrap_or(Failure::Detach);
                            return Err(RunningResidentSendSettlement::Fatal(failure));
                        }
                    }
                }
                (Some((seq_message, token)), None) => {
                    drop((seq_message, token, payload_message, ordinary));
                    let failure = task
                        .interp
                        .abort_selected_send(&request)
                        .err()
                        .unwrap_or(Failure::Detach);
                    return Err(RunningResidentSendSettlement::Fatal(failure));
                }
            };
            let payload = destination.bind_payload(sender, payload_message, copy_observation);
            PendingResidentSend::Prepared {
                admission: None,
                completion: crate::task::PendingResidentSendCompletion::Beam(request),
                ordinary: crate::task::prepared_resident_send_traces_from_fresh(ordinary),
                seq_trace,
                payload,
            }
        };
        Ok(prepared)
    }

    #[inline(never)]
    #[allow(
        clippy::result_large_err,
        reason = "return the original move-only preparation carrier without allocation"
    )]
    fn prepare_running_selected_send_runtime_debugger_unprepared(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        _port_table: &mut dreamvm_port::PortTable,
        pending: crate::task::PendingResidentSend,
        vm: &dreamvm_bif_erlang::VmRegistries,
    ) -> Result<crate::task::PendingResidentSend, RunningResidentSendSettlement> {
        use crate::task::PendingResidentSend;
        let PendingResidentSend::RuntimeDebuggerUnprepared { request } = pending else {
            unreachable!("the selected send dispatcher preserves its exact phase");
        };
        let prepared = {
            let target = match task.interp.runtime_debugger_send_target(&request) {
                Ok(target) => target,
                Err(failure) => return Err(RunningResidentSendSettlement::Fatal(failure)),
            };
            let PreparedSelectedSendDestination {
                destination,
                trace_target,
                additional_trace_target: _,
                seq_trace_receiver,
                operation,
            } = match self.prepare_selected_send_destination(
                crate::task::PendingResidentSendTarget::Pid(target),
                dreamvm_interp::SelectedSendPolicy::default(),
            ) {
                Ok(prepared) => prepared,
                Err(_) => {
                    return Err(RunningResidentSendSettlement::Retry(
                        PendingResidentSend::RuntimeDebuggerUnprepared { request },
                    ));
                }
            };
            if matches!(
                destination,
                crate::task::PendingResidentSendDestination::Dead
            ) {
                let terms = dreamvm_process::ProcessTermContext::new(heap_scope);
                return Err(
                    match task.interp.prepare_runtime_debugger_send_completion(
                        &request,
                        false,
                        &terms,
                        self.context.state.atom_table(),
                    ) {
                        Ok(result) => {
                            task.interp.complete_runtime_debugger_send(request, result);
                            RunningResidentSendSettlement::Installed(
                                crate::task::PendingResidentSendOutcome::RuntimeDebuggerContinue,
                            )
                        }
                        Err(failure) => RunningResidentSendSettlement::Fatal(failure),
                    },
                );
            }
            let routes = match if self.process().flags.sensitive {
                Ok(Vec::new())
            } else {
                dreamvm_bif_erlang::trace::snapshot_selected_message_routes(
                    vm,
                    &self.process().pid,
                    dreamvm_trace::registry::SelectedMessageTraceClass::Send,
                )
            } {
                Ok(routes) => routes,
                Err(_) => {
                    return Err(RunningResidentSendSettlement::Retry(
                        PendingResidentSend::RuntimeDebuggerUnprepared { request },
                    ));
                }
            };

            let mut ordinary = Vec::new();
            if ordinary.try_reserve_exact(routes.len()).is_err() {
                return Err(RunningResidentSendSettlement::Retry(
                    PendingResidentSend::RuntimeDebuggerUnprepared { request },
                ));
            }
            PendingResidentSend::RuntimeDebuggerPreparing {
                request,
                destination,
                trace_target,
                seq_trace_receiver,
                operation,
                routes,
                ordinary,
            }
        };
        Ok(prepared)
    }

    #[inline(never)]
    #[allow(
        clippy::result_large_err,
        reason = "return the original move-only preparation carrier without allocation"
    )]
    fn prepare_running_selected_send_native_unprepared(
        &mut self,
        _task: &mut crate::Task,
        _heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        _port_table: &mut dreamvm_port::PortTable,
        pending: crate::task::PendingResidentSend,
        vm: &dreamvm_bif_erlang::VmRegistries,
    ) -> Result<crate::task::PendingResidentSend, RunningResidentSendSettlement> {
        use crate::task::PendingResidentSend;
        let PendingResidentSend::NativeUnprepared {
            target,
            source,
            mut completion,
        } = pending
        else {
            unreachable!("the selected send dispatcher preserves its exact phase");
        };
        let prepared = {
            let routes = match if self.process().flags.sensitive {
                Ok(Vec::new())
            } else {
                dreamvm_bif_erlang::trace::snapshot_selected_message_routes(
                    vm,
                    &self.process().pid,
                    dreamvm_trace::registry::SelectedMessageTraceClass::Send,
                )
            } {
                Ok(routes) => routes,
                Err(_) => {
                    return Err(RunningResidentSendSettlement::Retry(
                        PendingResidentSend::NativeUnprepared {
                            target,
                            source,
                            completion,
                        },
                    ));
                }
            };

            let mut ordinary = Vec::new();
            if ordinary.try_reserve_exact(routes.len()).is_err() {
                return Err(RunningResidentSendSettlement::Retry(
                    PendingResidentSend::NativeUnprepared {
                        target,
                        source,
                        completion,
                    },
                ));
            }
            let PreparedSelectedSendDestination {
                destination,
                trace_target,
                additional_trace_target: _,
                seq_trace_receiver,
                operation,
            } = match self.prepare_selected_send_destination(
                target,
                dreamvm_interp::SelectedSendPolicy::default(),
            ) {
                Ok(prepared) => prepared,
                Err(target) => {
                    return Err(RunningResidentSendSettlement::Retry(
                        PendingResidentSend::NativeUnprepared {
                            target,
                            source,
                            completion,
                        },
                    ));
                }
            };
            let admitted = !matches!(
                destination,
                crate::task::PendingResidentSendDestination::Dead
            );
            completion.set_rustler_nif_admitted(admitted);
            if !admitted && completion.complete_rustler_nif() {
                drop(source);
                return Err(RunningResidentSendSettlement::Installed(
                    crate::task::PendingResidentSendOutcome::RustlerNifComplete,
                ));
            }
            PendingResidentSend::NativePreparing {
                destination,
                trace_target,
                seq_trace_receiver,
                operation,
                routes,
                ordinary,
                source,
                completion,
            }
        };
        Ok(prepared)
    }

    #[inline(never)]
    #[allow(
        clippy::result_large_err,
        reason = "return the original move-only preparation carrier without allocation"
    )]
    fn prepare_running_selected_send_sources_prepared(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        _port_table: &mut dreamvm_port::PortTable,
        pending: crate::task::PendingResidentSend,
        vm: &dreamvm_bif_erlang::VmRegistries,
    ) -> Result<crate::task::PendingResidentSend, RunningResidentSendSettlement> {
        use crate::task::{
            PendingResidentOrdinarySendTrace, PendingResidentSend, PendingResidentSeqTraceSend,
        };
        use dreamvm_interp::SelectedSendFailure as Failure;
        if matches!(&pending, PendingResidentSend::SourcesPrepared { preflight, sources, .. }
            if preflight.completion.native_source_detach().is_some()
                && !sources.has_selected_send_copy_observation())
        {
            let PendingResidentSend::SourcesPrepared {
                preflight,
                sources,
                retirement_incident,
            } = pending
            else {
                unreachable!();
            };
            let request = preflight
                .completion
                .native_source_detach()
                .expect("the native request remains retained");
            let (mut roles, paid) = match sources.into_native_paid_roles() {
                Ok(parts) => parts,
                Err(sources) => {
                    return Err(RunningResidentSendSettlement::Retry(
                        PendingResidentSend::SourcesPrepared {
                            preflight,
                            sources,
                            retirement_incident,
                        },
                    ));
                }
            };
            let mut purposes = Vec::new();
            if purposes.try_reserve_exact(roles.len()).is_err() {
                return Err(RunningResidentSendSettlement::Retry(
                    PendingResidentSend::SourcesPrepared {
                        preflight,
                        sources: paid.restore(roles),
                        retirement_incident,
                    },
                ));
            }
            purposes.push(dreamvm_term::SelectedSendCopyRole::PayloadLitopt);
            if paid.has_label() {
                purposes.push(dreamvm_term::SelectedSendCopyRole::Ordinary);
            }
            let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
            let root_plan = RootCountPlan::running(
                self.process(),
                &task.interp,
                x_extent,
                y_extent,
                task.parked_apply_task(),
            );
            let context = dreamvm_process::ProcessTermContext::new(heap_scope);
            let started = self.with_running_root_inventory(
                task,
                x_extent,
                y_extent,
                root_plan,
                |lease, inventory| {
                    inventory.with_native_send_process(|process| {
                        let preparation = context
                            .start_selected_owned_send_preparation(lease, &mut roles, purposes)?;
                        process
                            .with_resident_send_source_detach_mut(request, |session| {
                                session.install_native_owned_preparation(preparation)
                            })
                            .expect("the native source retains its Process slot");
                        Ok::<_, dreamvm_gc::ProcessOwnedTermCohortDetachFailure>(())
                    })
                },
            );
            match started {
                Ok(Ok(())) => {
                    return Err(RunningResidentSendSettlement::Retry(
                        PendingResidentSend::NativePaidProgress {
                            preflight,
                            sources: paid,
                            retirement_incident,
                        },
                    ));
                }
                Ok(Err(error))
                    if !crate::root_inventory::cohort_detach_allocation_failure(&error) =>
                {
                    let sources = paid.restore(roles);
                    if self
                        .retire_unpublished_taskful_native_source(task, request)
                        .is_err()
                    {
                        return Err(RunningResidentSendSettlement::Retry(
                            PendingResidentSend::SourcesPrepared {
                                preflight,
                                sources,
                                retirement_incident,
                            },
                        ));
                    }
                    let mut preflight = preflight;
                    preflight.completion.take_native_source_detach();
                    let failure = self.abort_selected_send_completion(
                        task,
                        &mut preflight.completion,
                        Failure::Detach,
                    );
                    task.pending_resident_materialization.set(Some(
                        crate::task::PendingResidentMaterialization::Send(
                            PendingResidentSend::SourcesPrepared {
                                preflight,
                                sources,
                                retirement_incident,
                            },
                        ),
                    ));
                    return Err(RunningResidentSendSettlement::Fatal(failure));
                }
                _ => {
                    return Err(RunningResidentSendSettlement::Retry(
                        PendingResidentSend::SourcesPrepared {
                            preflight,
                            sources: paid.restore(roles),
                            retirement_incident,
                        },
                    ));
                }
            }
        }
        // Keep the original phase in its existing Task seat while selected
        // trace preparation can fail or unwind. Temporary immutable role
        // clones cannot become final owners under the current heap loan.
        assert!(task.pending_resident_materialization.is_none());
        task.pending_resident_materialization.set(Some(
            crate::task::PendingResidentMaterialization::Send(pending),
        ));
        let seq_trace = {
            let Some(crate::task::PendingResidentMaterialization::Send(
                PendingResidentSend::SourcesPrepared {
                    preflight,
                    sources,
                    retirement_incident,
                },
            )) = task.pending_resident_materialization.as_ref()
            else {
                unreachable!("the original source phase remains seated");
            };
            if *retirement_incident {
                Err(Failure::Publication)
            } else if sources.ordinary_trace_message_count() != preflight.routes.len() {
                Err(Failure::Detach)
            } else {
                match (
                    sources.seq_trace_event(),
                    preflight.seq_trace_receiver.as_ref(),
                ) {
                    (None, _) => Ok(None),
                    (Some((message, token)), Some(receiver)) => {
                        dreamvm_bif_erlang::seq_trace::prepare_selected_send_event(
                            vm,
                            receiver.clone(),
                            message.clone(),
                            token.clone(),
                        )
                        .map(|event| {
                            event.map(|(tracer, recipe)| PendingResidentSeqTraceSend::Recipe {
                                tracer,
                                recipe,
                            })
                        })
                        .map_err(|_original_role_clones| Failure::Detach)
                    }
                    (Some(_), None) => Err(Failure::Detach),
                }
            }
        };
        let seq_trace = match seq_trace {
            Ok(trace) => trace,
            Err(failure) => {
                let Some(crate::task::PendingResidentMaterialization::Send(
                    PendingResidentSend::SourcesPrepared {
                        mut preflight,
                        sources,
                        retirement_incident,
                    },
                )) = task.pending_resident_materialization.take()
                else {
                    unreachable!("failed preparation retains its exact original Task owner");
                };
                if let Some(request) = preflight.completion.native_source_detach() {
                    if self
                        .retire_unpublished_taskful_native_source(task, request)
                        .is_err()
                    {
                        return Err(RunningResidentSendSettlement::Retry(
                            PendingResidentSend::SourcesPrepared {
                                preflight,
                                sources,
                                retirement_incident,
                            },
                        ));
                    }
                    preflight.completion.take_native_source_detach();
                }
                let failure = self.abort_selected_send_completion_on_interp(
                    &mut task.interp,
                    &mut preflight.completion,
                    failure,
                );
                task.pending_resident_materialization.set(Some(
                    crate::task::PendingResidentMaterialization::Send(
                        PendingResidentSend::SourcesPrepared {
                            preflight,
                            sources,
                            retirement_incident,
                        },
                    ),
                ));
                return Err(RunningResidentSendSettlement::Fatal(failure));
            }
        };
        let Some(crate::task::PendingResidentMaterialization::Send(
            PendingResidentSend::SourcesPrepared {
                preflight, sources, ..
            },
        )) = task.pending_resident_materialization.take()
        else {
            unreachable!("only successful preparation withdraws the original source phase");
        };
        let crate::task::PendingResidentSendPreflight {
            completion,
            destination,
            trace_target,
            seq_trace_receiver: _,
            operation,
            routes,
            mut ordinary,
        } = preflight;
        let (
            payload_message,
            ordinary_messages,
            original_seq_event,
            authored_trace_target,
            copy_observation,
        ) = sources.into_parts();
        assert!(
            authored_trace_target.is_empty(),
            "a native send has no authored invalid-target source"
        );
        // Message roles share the immutable payload backing and event labels
        // share the payload delivery-token cohort. The original source stays
        // retained by that payload (and any selected recipe) on every result.
        drop(original_seq_event);
        let sender = self.process().pid.clone();
        for (route, ordinary_message) in routes.into_iter().zip(ordinary_messages) {
            let (route, recipe) = dreamvm_bif_erlang::trace::prepare_selected_send_event(
                route,
                ordinary_message,
                &sender,
                trace_target.clone(),
                operation,
            );
            ordinary.push(PendingResidentOrdinarySendTrace::from_recipe(route, recipe));
        }
        Ok(PendingResidentSend::Prepared {
            admission: None,
            completion,
            ordinary: crate::task::prepared_resident_send_traces_from_fresh(ordinary),
            seq_trace,
            payload: destination.bind_payload(sender, payload_message, copy_observation),
        })
    }

    fn retire_admitted_taskful_native_source(
        &mut self,
        task: &mut crate::Task,
        request: dreamvm_process::ResidentSendSourceDetachRequest,
        admission: &mut PreparedSelectedSendAdmission,
        completion: &mut crate::task::PendingResidentSendCompletion,
    ) {
        let source = self
            .process_mut()
            .take_resident_send_source_detach(request)
            .expect("the admitted native source remains installed");
        admission
            .native_source_retirement
            .push(source.into_retirement());
        let source = std::mem::take(&mut admission.native_source_retirement);
        task.interp.retain_resident_code_mutation_retirement(
            dreamvm_interp::ResidentCodeMutationRetirement::SendSource(source),
        );
        completion.take_native_source_detach();
    }

    fn retire_taskful_native_send_before_delivery(
        &mut self,
        task: &mut crate::Task,
        request: dreamvm_process::ResidentSendSourceDetachRequest,
        admission: &mut PreparedSelectedSendAdmission,
        completion: &mut crate::task::PendingResidentSendCompletion,
        payload: &mut crate::task::PendingResidentSendPayload,
        seq_trace: &mut Option<crate::task::PendingResidentSeqTraceSend>,
    ) {
        self.process_mut()
            .with_resident_send_source_detach_mut(request, |session| {
                session.settle_native_copy_once()
            })
            .expect("the rejected native source remains installed");
        self.retire_admitted_taskful_native_source(task, request, admission, completion);
        let crate::task::PendingResidentSendPayload::Ready(delivery, observation) =
            std::mem::replace(payload, crate::task::PendingResidentSendPayload::Dropped)
        else {
            unreachable!("the native send retains its delivery")
        };
        admission
            .native_delivery_retirement
            .push((delivery, observation));
        if let Some(event) = seq_trace.take() {
            let crate::task::PendingResidentSeqTraceSend::Ready(event) = event else {
                unreachable!("the seq event is prepared")
            };
            admission
                .native_delivery_retirement
                .push((event, Vec::new()));
        }
        let deliveries = std::mem::take(&mut admission.native_delivery_retirement);
        task.interp.retain_resident_code_mutation_retirement(
            dreamvm_interp::ResidentCodeMutationRetirement::SendDelivery(deliveries),
        );
    }

    fn retire_unpublished_taskful_native_source(
        &mut self,
        task: &mut crate::Task,
        request: dreamvm_process::ResidentSendSourceDetachRequest,
    ) -> Result<(), ()> {
        let mut sources = Vec::new();
        sources.try_reserve_exact(1).map_err(|_| ())?;
        let source = self
            .process_mut()
            .take_resident_send_source_detach(request)?;
        sources.push(source.into_retirement());
        task.interp.retain_resident_code_mutation_retirement(
            dreamvm_interp::ResidentCodeMutationRetirement::SendSource(sources),
        );
        Ok(())
    }

    #[inline(never)]
    #[allow(
        clippy::result_large_err,
        reason = "return the original move-only preparation carrier without allocation"
    )]
    fn prepare_running_selected_send_native_detaching(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        pending: crate::task::PendingResidentSend,
    ) -> Result<crate::task::PendingResidentSend, RunningResidentSendSettlement> {
        use crate::root_inventory::RustHostResidentSendDetachOutcome;
        use crate::task::PendingResidentSend;
        let PendingResidentSend::NativeDetaching { mut preflight } = pending else {
            unreachable!("the native source phase retains its preflight");
        };
        let request = preflight
            .completion
            .native_source_detach()
            .expect("the running native source retains its Process request");
        let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
        let root_plan = RootCountPlan::running(
            self.process(),
            &task.interp,
            x_extent,
            y_extent,
            task.parked_apply_task(),
        );
        let budget = task.interp.resident_detach_work_allowance();
        let term_context = dreamvm_process::ProcessTermContext::new(heap_scope);
        let mut retirement = None;
        let step = self.with_running_root_inventory(
            task,
            x_extent,
            y_extent,
            root_plan,
            |term_lease, inventory| {
                inventory.advance_owned_send_source_detach(
                    &term_context,
                    term_lease,
                    request,
                    budget,
                    &mut retirement,
                )
            },
        );
        if let Some(cancellation) = retirement {
            task.interp.retain_resident_code_mutation_retirement(
                dreamvm_interp::ResidentCodeMutationRetirement::DetachCancellation(cancellation),
            );
        }
        let step = match step {
            Ok(step) => step,
            Err(_) => {
                return Err(RunningResidentSendSettlement::Retry(
                    PendingResidentSend::NativeDetaching { preflight },
                ));
            }
        };
        task.interp.charge_resident_detach_work(step.work_performed);
        match step.result {
            Ok(RustHostResidentSendDetachOutcome::Retry) => {
                Err(RunningResidentSendSettlement::Retry(
                    PendingResidentSend::NativeDetaching { preflight },
                ))
            }
            Ok(RustHostResidentSendDetachOutcome::Ready { sources }) => {
                if matches!(
                    preflight.destination,
                    crate::task::PendingResidentSendDestination::Dead
                ) {
                    preflight.completion.take_native_source_detach();
                }
                Err(RunningResidentSendSettlement::Retry(
                    PendingResidentSend::SourcesPrepared {
                        preflight,
                        sources,
                        retirement_incident: false,
                    },
                ))
            }
            Err(error) if error.is_allocation_retry() => Err(RunningResidentSendSettlement::Retry(
                PendingResidentSend::NativeDetaching { preflight },
            )),
            Err(_) => {
                if self
                    .retire_unpublished_taskful_native_source(task, request)
                    .is_err()
                {
                    return Err(RunningResidentSendSettlement::Retry(
                        PendingResidentSend::NativeDetaching { preflight },
                    ));
                }
                preflight.completion.take_native_source_detach();
                let failure = self.abort_selected_send_completion(
                    task,
                    &mut preflight.completion,
                    dreamvm_interp::SelectedSendFailure::Detach,
                );
                Err(RunningResidentSendSettlement::Fatal(failure))
            }
        }
    }

    #[inline(never)]
    #[allow(
        clippy::result_large_err,
        reason = "return the original move-only preparation carrier without allocation"
    )]
    fn prepare_running_selected_send_native_paid_progress(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        pending: crate::task::PendingResidentSend,
    ) -> Result<crate::task::PendingResidentSend, RunningResidentSendSettlement> {
        use crate::task::PendingResidentSend;
        use dreamvm_gc::ProcessOwnedTermCohortDetachProgress;
        let PendingResidentSend::NativePaidProgress {
            preflight,
            mut sources,
            retirement_incident,
        } = pending
        else {
            unreachable!()
        };
        let request = preflight
            .completion
            .native_source_detach()
            .expect("paid sources retain their Process request");
        let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
        let plan = RootCountPlan::running(
            self.process(),
            &task.interp,
            x_extent,
            y_extent,
            task.parked_apply_task(),
        );
        let budget = task.interp.resident_detach_work_allowance();
        let context = dreamvm_process::ProcessTermContext::new(heap_scope);
        let mut work = 0;
        let mut retirement = None;
        let progressed =
            self.with_running_root_inventory(task, x_extent, y_extent, plan, |lease, inventory| {
                inventory.with_native_send_process(|process| {
                    let step = process
                        .with_resident_send_source_detach_mut(request, |session| {
                            context.advance_selected_owned_send_preparation_with_budget(
                                lease,
                                session
                                    .native_owned_preparation_mut()
                                    .expect("the paid child remains installed"),
                                budget,
                            )
                        })
                        .expect("the original Process source remains installed");
                    work = step.work_performed;
                    let result = match step.result {
                        Ok(ProcessOwnedTermCohortDetachProgress::Pending) => return Ok(None),
                        Ok(ProcessOwnedTermCohortDetachProgress::Ready) => {
                            let finish = process
                                .with_resident_send_source_detach_mut(request, |session| {
                                    context.finish_selected_owned_send_preparation(
                                        lease,
                                        session
                                            .native_owned_preparation_mut()
                                            .expect("the paid child remains installed"),
                                    )
                                })
                                .expect("the original Process source remains installed");
                            work = work.saturating_add(finish.work_performed);
                            finish.result
                        }
                        Err(error) => Err(error),
                    };
                    let child = process
                        .with_resident_send_source_detach_mut(request, |session| {
                            session.take_native_owned_preparation()
                        })
                        .expect("the original Process source remains installed")
                        .expect("the paid child remains installed");
                    match result {
                        Ok((roles, observation)) => {
                            retirement = Some(child.into_cancellation());
                            Ok(Some((roles, Some(observation))))
                        }
                        Err(error) => {
                            let (roles, previous, cancellation) = child.into_retry();
                            assert!(
                                previous.is_none(),
                                "initial paid preparation has no previous observation"
                            );
                            retirement = Some(cancellation);
                            Err((error, roles))
                        }
                    }
                })
            });
        task.interp.charge_resident_detach_work(work);
        if let Some(cancellation) = retirement {
            task.interp.retain_resident_code_mutation_retirement(
                dreamvm_interp::ResidentCodeMutationRetirement::DetachCancellation(cancellation),
            );
        }
        match progressed {
            Err(_) | Ok(Ok(None)) => Err(RunningResidentSendSettlement::Retry(
                PendingResidentSend::NativePaidProgress {
                    preflight,
                    sources,
                    retirement_incident,
                },
            )),
            Ok(Ok(Some((roles, Some(observation))))) => {
                sources.set_observation(observation);
                Err(RunningResidentSendSettlement::Retry(
                    PendingResidentSend::SourcesPrepared {
                        preflight,
                        sources: sources.restore(roles),
                        retirement_incident,
                    },
                ))
            }
            Ok(Ok(Some((_, None)))) => unreachable!(),
            Ok(Err((error, roles))) => {
                let sources = sources.restore(roles);
                if crate::root_inventory::cohort_detach_allocation_failure(&error)
                    || self
                        .retire_unpublished_taskful_native_source(task, request)
                        .is_err()
                {
                    return Err(RunningResidentSendSettlement::Retry(
                        PendingResidentSend::SourcesPrepared {
                            preflight,
                            sources,
                            retirement_incident,
                        },
                    ));
                }
                let mut preflight = preflight;
                preflight.completion.take_native_source_detach();
                let failure = self.abort_selected_send_completion(
                    task,
                    &mut preflight.completion,
                    dreamvm_interp::SelectedSendFailure::Detach,
                );
                task.pending_resident_materialization.set(Some(
                    crate::task::PendingResidentMaterialization::Send(
                        PendingResidentSend::SourcesPrepared {
                            preflight,
                            sources,
                            retirement_incident,
                        },
                    ),
                ));
                Err(RunningResidentSendSettlement::Fatal(failure))
            }
        }
    }

    #[inline(never)]
    #[allow(
        clippy::result_large_err,
        reason = "return the original move-only preparation carrier without allocation"
    )]
    fn prepare_running_selected_send_runtime_debugger_preparing(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        _port_table: &mut dreamvm_port::PortTable,
        pending: crate::task::PendingResidentSend,
        _vm: &dreamvm_bif_erlang::VmRegistries,
    ) -> Result<crate::task::PendingResidentSend, RunningResidentSendSettlement> {
        use crate::task::{PendingResidentOrdinarySendTrace, PendingResidentSend};
        use dreamvm_interp::SelectedSendFailure as Failure;
        let PendingResidentSend::RuntimeDebuggerPreparing {
            request,
            destination,
            trace_target,
            seq_trace_receiver,
            operation,
            routes,
            mut ordinary,
        } = pending
        else {
            unreachable!("the selected send dispatcher preserves its exact phase");
        };
        let prepared = {
            let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
            let root_plan = RootCountPlan::running(
                self.process(),
                &task.interp,
                x_extent,
                y_extent,
                task.parked_apply_task(),
            );
            let term_context = dreamvm_process::ProcessTermContext::new(heap_scope);
            let mut detach_retirement = None;
            let sources = self.with_running_root_inventory(
                task,
                x_extent,
                y_extent,
                root_plan,
                |term_lease, inventory| {
                    inventory.prepare_exact_runtime_debugger_send_sources(
                        &term_context,
                        term_lease,
                        &request,
                        routes.len(),
                        &mut detach_retirement,
                    )
                },
            );
            if let Some(cancellation) = detach_retirement.take() {
                task.interp.retain_resident_code_mutation_retirement(
                    dreamvm_interp::ResidentCodeMutationRetirement::DetachCancellation(
                        cancellation,
                    ),
                );
            }
            let sources = match sources {
                Ok(Ok(step)) => match step.result {
                    Ok(sources) => sources,
                    Err(dreamvm_process::ResidentSendSourcePreparationFailure::Storage)
                    | Err(dreamvm_process::ResidentSendSourcePreparationFailure::Detach(_)) => {
                        return Err(RunningResidentSendSettlement::Retry(
                            PendingResidentSend::RuntimeDebuggerPreparing {
                                request,
                                destination,
                                trace_target,
                                seq_trace_receiver,
                                operation,
                                routes,
                                ordinary,
                            },
                        ));
                    }
                    Err(_) => {
                        let failure = task
                            .interp
                            .abort_runtime_debugger_send(&request)
                            .err()
                            .unwrap_or(Failure::Detach);
                        return Err(RunningResidentSendSettlement::Fatal(failure));
                    }
                },
                Ok(Err(crate::root_inventory::RunningResidentSendPreparationFailure::Request(
                    failure,
                ))) => return Err(RunningResidentSendSettlement::Fatal(failure)),
                Ok(Err(crate::root_inventory::RunningResidentSendPreparationFailure::Source(
                    dreamvm_process::ResidentSendSourcePreparationFailure::Storage
                    | dreamvm_process::ResidentSendSourcePreparationFailure::Detach(_),
                ))) => {
                    return Err(RunningResidentSendSettlement::Retry(
                        PendingResidentSend::RuntimeDebuggerPreparing {
                            request,
                            destination,
                            trace_target,
                            seq_trace_receiver,
                            operation,
                            routes,
                            ordinary,
                        },
                    ));
                }
                Ok(Err(crate::root_inventory::RunningResidentSendPreparationFailure::Source(
                    _,
                ))) => {
                    let failure = task
                        .interp
                        .abort_runtime_debugger_send(&request)
                        .err()
                        .unwrap_or(Failure::Detach);
                    return Err(RunningResidentSendSettlement::Fatal(failure));
                }
                Err(_) => {
                    return Err(RunningResidentSendSettlement::Retry(
                        PendingResidentSend::RuntimeDebuggerPreparing {
                            request,
                            destination,
                            trace_target,
                            seq_trace_receiver,
                            operation,
                            routes,
                            ordinary,
                        },
                    ));
                }
            };
            let (
                payload_message,
                ordinary_messages,
                seq_trace_event,
                authored_trace_target,
                copy_observation,
            ) = sources.into_parts();
            assert!(
                authored_trace_target.is_empty(),
                "a debugger send has no authored invalid-target source"
            );
            if ordinary_messages.len() != routes.len() || seq_trace_event.is_some() {
                drop((payload_message, ordinary_messages, seq_trace_event));
                let failure = task
                    .interp
                    .abort_runtime_debugger_send(&request)
                    .err()
                    .unwrap_or(Failure::Detach);
                return Err(RunningResidentSendSettlement::Fatal(failure));
            }
            let sender = self.process().pid.clone();
            for (route, ordinary_message) in routes.into_iter().zip(ordinary_messages) {
                let (route, recipe) = dreamvm_bif_erlang::trace::prepare_selected_send_event(
                    route,
                    ordinary_message,
                    &sender,
                    trace_target.clone(),
                    operation,
                );
                ordinary.push(PendingResidentOrdinarySendTrace::from_recipe(route, recipe));
            }
            PendingResidentSend::Prepared {
                admission: None,
                completion: crate::task::PendingResidentSendCompletion::RuntimeDebugger(request),
                ordinary: crate::task::prepared_resident_send_traces_from_fresh(ordinary),
                seq_trace: None,
                payload: destination.bind_payload(sender, payload_message, copy_observation),
            }
        };
        Ok(prepared)
    }

    #[inline(never)]
    #[allow(
        clippy::result_large_err,
        reason = "return the original move-only preparation carrier without allocation"
    )]
    fn prepare_running_selected_send_native_preparing(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        _port_table: &mut dreamvm_port::PortTable,
        pending: crate::task::PendingResidentSend,
        vm: &dreamvm_bif_erlang::VmRegistries,
    ) -> Result<crate::task::PendingResidentSend, RunningResidentSendSettlement> {
        use crate::task::{
            PendingResidentOrdinarySendTrace, PendingResidentSend, PendingResidentSeqTraceSend,
        };
        use dreamvm_interp::SelectedSendFailure as Failure;
        let PendingResidentSend::NativePreparing {
            destination,
            trace_target,
            seq_trace_receiver,
            operation,
            routes,
            mut ordinary,
            source,
            mut completion,
        } = pending
        else {
            unreachable!("the selected send dispatcher preserves its exact phase");
        };
        let prepared = {
            let source = match self.build_running_native_send_source(task, heap_scope, source) {
                RunningNativeEncodeBuild::Ready {
                    source,
                    retirement_incident: false,
                } => source,
                RunningNativeEncodeBuild::Ready {
                    source,
                    retirement_incident: true,
                } => {
                    let failure = self.abort_selected_send_completion(
                        task,
                        &mut completion,
                        Failure::Publication,
                    );
                    Self::retain_failed_native_build(
                        task,
                        Some(crate::task::PendingNativeResidentSendSource::Owned(source)),
                        crate::task::PendingNativeBuildPurpose::Send {
                            destination,
                            trace_target,
                            seq_trace_receiver,
                            operation,
                            routes,
                            ordinary,
                            completion,
                        },
                    );
                    return Err(RunningResidentSendSettlement::Fatal(failure));
                }
                RunningNativeEncodeBuild::Retry(source) => {
                    return Err(RunningResidentSendSettlement::Retry(
                        PendingResidentSend::NativePreparing {
                            destination,
                            trace_target,
                            seq_trace_receiver,
                            operation,
                            routes,
                            ordinary,
                            source,
                            completion,
                        },
                    ));
                }
                RunningNativeEncodeBuild::Fatal(source) => {
                    let failure =
                        self.abort_selected_send_completion(task, &mut completion, Failure::Detach);
                    Self::retain_failed_native_build(
                        task,
                        source,
                        crate::task::PendingNativeBuildPurpose::Send {
                            destination,
                            trace_target,
                            seq_trace_receiver,
                            operation,
                            routes,
                            ordinary,
                            completion,
                        },
                    );
                    return Err(RunningResidentSendSettlement::Fatal(failure));
                }
            };
            let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
            let root_plan = RootCountPlan::running(
                self.process(),
                &task.interp,
                x_extent,
                y_extent,
                task.parked_apply_task(),
            );
            let term_context = dreamvm_process::ProcessTermContext::new(heap_scope);
            let rustler_nif = matches!(
                &completion,
                crate::task::PendingResidentSendCompletion::RustlerNif { .. }
            );
            let selected_local = matches!(
                destination,
                crate::task::PendingResidentSendDestination::LocalPid { .. }
                    | crate::task::PendingResidentSendDestination::LocalAlias { .. }
            );
            let known_dead = matches!(
                destination,
                crate::task::PendingResidentSendDestination::Dead
            );
            let taskful_native = matches!(
                completion,
                crate::task::PendingResidentSendCompletion::NativeFiber(..)
                    | crate::task::PendingResidentSendCompletion::NativeRequest { .. }
                    | crate::task::PendingResidentSendCompletion::MailboxAwait(..)
            );
            if taskful_native && (selected_local || known_dead) {
                let seq_effect = if seq_trace_receiver.is_some() && !known_dead {
                    dreamvm_process::ResidentSendSeqTraceEffect::AdvanceAndEmit
                } else {
                    dreamvm_process::ResidentSendSeqTraceEffect::SuppressBeforeDelivery
                };
                let started = self.with_running_root_inventory(
                    task,
                    x_extent,
                    y_extent,
                    root_plan,
                    |term_lease, inventory| {
                        inventory.start_owned_send_source_detach(
                            &term_context,
                            term_lease,
                            source,
                            routes.len(),
                            selected_local,
                            seq_effect,
                        )
                    },
                );
                let request = match started {
                    Ok(Ok(request)) => request,
                    Ok(Err(failure)) if !failure.failure.is_allocation_retry() => {
                        let reason = self.abort_selected_send_completion(
                            task,
                            &mut completion,
                            Failure::Detach,
                        );
                        Self::retain_failed_native_build(
                            task,
                            Some(crate::task::PendingNativeResidentSendSource::Owned(
                                failure.source,
                            )),
                            crate::task::PendingNativeBuildPurpose::Send {
                                destination,
                                trace_target,
                                seq_trace_receiver,
                                operation,
                                routes,
                                ordinary,
                                completion,
                            },
                        );
                        return Err(RunningResidentSendSettlement::Fatal(reason));
                    }
                    Ok(Err(failure)) => {
                        return Err(RunningResidentSendSettlement::Retry(
                            PendingResidentSend::NativePreparing {
                                destination,
                                trace_target,
                                seq_trace_receiver,
                                operation,
                                routes,
                                ordinary,
                                source: crate::task::PendingNativeResidentSendSource::Owned(
                                    failure.source,
                                ),
                                completion,
                            },
                        ));
                    }
                    Err(_) => {
                        let failure = self.abort_selected_send_completion(
                            task,
                            &mut completion,
                            Failure::Detach,
                        );
                        return Err(RunningResidentSendSettlement::Fatal(failure));
                    }
                };
                completion.set_native_source_detach(request);
                return Err(RunningResidentSendSettlement::Retry(
                    PendingResidentSend::NativeDetaching {
                        preflight: crate::task::PendingResidentSendPreflight {
                            completion,
                            destination,
                            trace_target,
                            seq_trace_receiver,
                            operation,
                            routes,
                            ordinary,
                        },
                    },
                ));
            }
            let mut detach_retirement = None;
            let sources = self.with_running_root_inventory(
                task,
                x_extent,
                y_extent,
                root_plan,
                |term_lease, inventory| {
                    if rustler_nif {
                        inventory.prepare_owned_resident_nif_send_sources(
                            &term_context,
                            source,
                            routes.len(),
                        )
                    } else {
                        inventory.prepare_owned_resident_send_sources(
                            &term_context,
                            term_lease,
                            source,
                            routes.len(),
                            &mut detach_retirement,
                        )
                    }
                },
            );
            if let Some(cancellation) = detach_retirement.take() {
                task.interp.retain_resident_code_mutation_retirement(
                    dreamvm_interp::ResidentCodeMutationRetirement::DetachCancellation(
                        cancellation,
                    ),
                );
            }
            let sources = match sources {
                Ok(step) => {
                    match step.result {
                        Ok(sources) => sources,
                        Err(failure) => {
                            let retry =
                                crate::task::PendingNativeResidentSendSource::Owned(failure.source);
                            return Err(match failure.failure {
                        dreamvm_process::ResidentSendSourcePreparationFailure::Storage
                        | dreamvm_process::ResidentSendSourcePreparationFailure::Detach(_) => {
                            RunningResidentSendSettlement::Retry(
                                PendingResidentSend::NativePreparing {
                                    destination,
                                    trace_target,
                                    seq_trace_receiver,
                                    operation,
                                    routes,
                                    ordinary,
                                    source: retry,
                                    completion,
                                },
                            )
                        }
                        dreamvm_process::ResidentSendSourcePreparationFailure::Cohort(_)
                        | dreamvm_process::ResidentSendSourcePreparationFailure::Projection(_)
                        | dreamvm_process::ResidentSendSourcePreparationFailure::ShapeChanged => {
                            let failure = self.abort_selected_send_completion(
                                task,
                                &mut completion,
                                Failure::Detach,
                            );
                            RunningResidentSendSettlement::Fatal(failure)
                        }
                    });
                        }
                    }
                }
                Err(_) => {
                    let failure =
                        self.abort_selected_send_completion(task, &mut completion, Failure::Detach);
                    return Err(RunningResidentSendSettlement::Fatal(failure));
                }
            };
            let (
                payload_message,
                ordinary_messages,
                seq_trace_event,
                authored_trace_target,
                copy_observation,
            ) = sources.into_parts();
            assert!(
                authored_trace_target.is_empty(),
                "a native send has no authored invalid-target source"
            );
            if ordinary_messages.len() != routes.len() || (rustler_nif && seq_trace_event.is_some())
            {
                drop((payload_message, ordinary_messages, seq_trace_event));
                let failure =
                    self.abort_selected_send_completion(task, &mut completion, Failure::Detach);
                return Err(RunningResidentSendSettlement::Fatal(failure));
            }
            let sender = self.process().pid.clone();
            for (route, ordinary_message) in routes.into_iter().zip(ordinary_messages) {
                let (route, recipe) = dreamvm_bif_erlang::trace::prepare_selected_send_event(
                    route,
                    ordinary_message,
                    &sender,
                    trace_target.clone(),
                    operation,
                );
                ordinary.push(PendingResidentOrdinarySendTrace::from_recipe(route, recipe));
            }
            let seq_trace = match (seq_trace_event, seq_trace_receiver) {
                (None, _) => None,
                (Some((seq_message, token)), Some(seq_trace_receiver)) => {
                    match dreamvm_bif_erlang::seq_trace::prepare_selected_send_event(
                        vm,
                        seq_trace_receiver,
                        seq_message,
                        token,
                    ) {
                        Ok(Some((tracer, recipe))) => {
                            Some(PendingResidentSeqTraceSend::Recipe { tracer, recipe })
                        }
                        Ok(None) => None,
                        Err((message_source, token_source)) => {
                            drop((message_source, token_source, payload_message, ordinary));
                            let failure = self.abort_selected_send_completion(
                                task,
                                &mut completion,
                                Failure::Detach,
                            );
                            return Err(RunningResidentSendSettlement::Fatal(failure));
                        }
                    }
                }
                (Some((seq_message, token)), None) => {
                    drop((seq_message, token, payload_message, ordinary));
                    let failure =
                        self.abort_selected_send_completion(task, &mut completion, Failure::Detach);
                    return Err(RunningResidentSendSettlement::Fatal(failure));
                }
            };
            let payload = destination.bind_payload(sender, payload_message, copy_observation);
            PendingResidentSend::Prepared {
                admission: None,
                completion,
                ordinary: crate::task::prepared_resident_send_traces_from_fresh(ordinary),
                seq_trace,
                payload,
            }
        };
        Ok(prepared)
    }

    pub(crate) fn settle_running_selected_send_with_progress(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        port_table: &mut dreamvm_port::PortTable,
        mut pending: crate::task::PendingResidentSend,
        disposition: &mut crate::task::SelectedPortTracePending,
    ) -> RunningResidentSendSettlement {
        pending = match pending {
            crate::task::PendingResidentSend::ClassicDatagram(pending) => {
                return self.settle_running_classic_datagram_send(task, heap_scope, pending);
            }
            pending => pending,
        };
        *disposition = crate::task::SelectedPortTracePending::ResourceRefusal;
        use dreamvm_interp::SelectedSendFailure as Failure;

        let vm_registries = match self.vm_registries {
            Some(vm) => vm,
            None => {
                let failure = self.abort_pending_nif_init_send(
                    task,
                    &mut pending,
                    Failure::ProgramGeneration,
                );
                task.pending_resident_materialization.set(Some(
                    crate::task::PendingResidentMaterialization::Send(pending),
                ));
                return RunningResidentSendSettlement::Fatal(failure);
            }
        };
        let vm = vm_registries;

        let pending =
            match self.prepare_running_selected_send(task, heap_scope, port_table, pending, vm) {
                Ok(pending) => pending,
                Err(settlement) => return settlement,
            };

        self.settle_running_prepared_send_phase(task, heap_scope, port_table, pending, disposition)
    }

    #[inline(never)]
    #[allow(
        clippy::too_many_arguments,
        reason = "one prepared send retains its exact owner and retry disposition"
    )]
    fn settle_running_prepared_send_phase(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        port_table: &mut dreamvm_port::PortTable,
        pending: crate::task::PendingResidentSend,
        disposition: &mut crate::task::SelectedPortTracePending,
    ) -> RunningResidentSendSettlement {
        use crate::task::{
            PendingResidentOrdinarySendTrace, PendingResidentSend, PendingResidentSendPayload,
            PendingResidentSeqTraceSend,
        };
        use dreamvm_interp::SelectedSendFailure as Failure;
        let PendingResidentSend::Prepared {
            admission,
            mut completion,
            mut ordinary,
            mut seq_trace,
            mut payload,
        } = pending
        else {
            unreachable!("one selected send is prepared before destination settlement")
        };
        let first_ordinary = ordinary.next_to_advance();

        if let crate::task::PendingResidentSendCompletion::Beam(request) = &completion
            && let Err(failure) = task.interp.validate_selected_send(request)
        {
            task.pending_resident_materialization.set(Some(
                crate::task::PendingResidentMaterialization::Send(PendingResidentSend::Prepared {
                    admission,
                    completion,
                    ordinary,
                    seq_trace,
                    payload,
                }),
            ));
            return RunningResidentSendSettlement::Fatal(failure);
        }
        if let crate::task::PendingResidentSendCompletion::RuntimeDebugger(request) = &completion
            && let Err(failure) = task.interp.runtime_debugger_send_target(request)
        {
            let failure = self.abort_selected_send_completion(task, &mut completion, failure);
            task.pending_resident_materialization.set(Some(
                crate::task::PendingResidentMaterialization::Send(PendingResidentSend::Prepared {
                    admission,
                    completion,
                    ordinary,
                    seq_trace,
                    payload,
                }),
            ));
            return RunningResidentSendSettlement::Fatal(failure);
        }
        for index in first_ordinary..ordinary.len() {
            if matches!(
                &ordinary[index],
                PendingResidentOrdinarySendTrace::Filter { .. }
            ) {
                match self.advance_running_send_filter(task, heap_scope, &mut ordinary[index]) {
                    Ok((true, _, _)) => {}
                    Ok((false, _, allocation_retry)) => {
                        *disposition = if allocation_retry {
                            crate::task::SelectedPortTracePending::ResourceRefusal
                        } else {
                            crate::task::SelectedPortTracePending::Work
                        };
                        return RunningResidentSendSettlement::Retry(
                            PendingResidentSend::Prepared {
                                admission,
                                completion,
                                ordinary,
                                seq_trace,
                                payload,
                            },
                        );
                    }
                    Err(_) => {
                        let failure = self.abort_selected_send_completion(
                            task,
                            &mut completion,
                            Failure::Publication,
                        );
                        task.pending_resident_materialization.set(Some(
                            crate::task::PendingResidentMaterialization::Send(
                                PendingResidentSend::Prepared {
                                    admission,
                                    completion,
                                    ordinary,
                                    seq_trace,
                                    payload,
                                },
                            ),
                        ));
                        return RunningResidentSendSettlement::Fatal(failure);
                    }
                }
            }
            let state = std::mem::replace(
                &mut ordinary[index],
                PendingResidentOrdinarySendTrace::Dropped,
            );
            match Self::advance_selected_ordinary_send_trace(
                &mut self.context,
                Some(port_table),
                state,
            ) {
                RunningOrdinarySendTraceAdvance::Ready(next, work_charged) => {
                    task.interp
                        .charge_reductions(u32::try_from(work_charged).unwrap_or(u32::MAX));
                    ordinary[index] = next;
                    ordinary.advance_after_ready(index);
                }
                RunningOrdinarySendTraceAdvance::Retry(next, work_charged, observed) => {
                    *disposition = observed;
                    task.interp
                        .charge_reductions(u32::try_from(work_charged).unwrap_or(u32::MAX));
                    ordinary[index] = next;
                    return RunningResidentSendSettlement::Retry(PendingResidentSend::Prepared {
                        admission,
                        completion,
                        ordinary,
                        seq_trace,
                        payload,
                    });
                }
                RunningOrdinarySendTraceAdvance::Unsupported => {
                    let failure = self.abort_selected_send_completion(
                        task,
                        &mut completion,
                        Failure::Publication,
                    );
                    task.pending_resident_materialization.set(Some(
                        crate::task::PendingResidentMaterialization::Send(
                            PendingResidentSend::Prepared {
                                admission,
                                completion,
                                ordinary,
                                seq_trace,
                                payload,
                            },
                        ),
                    ));
                    return RunningResidentSendSettlement::Fatal(failure);
                }
            }
        }

        if let Some(state) = seq_trace.take() {
            match state {
                PendingResidentSeqTraceSend::Recipe { tracer, recipe } => {
                    let route = match self.context.state.prepare_resident_delivery_route(&tracer) {
                        Ok(Some(route)) => Some(route),
                        Ok(None) => None,
                        Err(()) => {
                            seq_trace =
                                Some(PendingResidentSeqTraceSend::Recipe { tracer, recipe });
                            return RunningResidentSendSettlement::Retry(
                                PendingResidentSend::Prepared {
                                    admission,
                                    completion,
                                    ordinary,
                                    seq_trace,
                                    payload,
                                },
                            );
                        }
                    };
                    if let Some(route) = route {
                        match route.prepare_seq_trace_send(recipe) {
                            Ok(delivery) => {
                                seq_trace = Some(PendingResidentSeqTraceSend::Ready(delivery));
                            }
                            Err(failure) => {
                                seq_trace = Some(PendingResidentSeqTraceSend::Recipe {
                                    tracer,
                                    recipe: failure.into_recipe(),
                                });
                                return RunningResidentSendSettlement::Retry(
                                    PendingResidentSend::Prepared {
                                        admission,
                                        completion,
                                        ordinary,
                                        seq_trace,
                                        payload,
                                    },
                                );
                            }
                        }
                    }
                }
                ready @ PendingResidentSeqTraceSend::Ready(_) => seq_trace = Some(ready),
            }
        }

        let payload_state = std::mem::replace(&mut payload, PendingResidentSendPayload::Dropped);
        match payload_state {
            PendingResidentSendPayload::LocalMessage {
                route,
                message,
                copy_observation,
            } => match route.prepare_user_message_recover(message) {
                Ok(delivery) => {
                    payload = PendingResidentSendPayload::Ready(delivery, copy_observation)
                }
                Err((route, message)) => {
                    payload = PendingResidentSendPayload::LocalMessage {
                        route,
                        message,
                        copy_observation,
                    };
                    return RunningResidentSendSettlement::Retry(PendingResidentSend::Prepared {
                        admission,
                        completion,
                        ordinary,
                        seq_trace,
                        payload,
                    });
                }
            },
            PendingResidentSendPayload::AliasSignal {
                route,
                recipe,
                copy_observation,
            } => match route.prepare_signal_recipe_recover(recipe) {
                Ok(delivery) => {
                    payload = PendingResidentSendPayload::Ready(delivery, copy_observation)
                }
                Err((route, recipe)) => {
                    payload = PendingResidentSendPayload::AliasSignal {
                        route,
                        recipe,
                        copy_observation,
                    };
                    return RunningResidentSendSettlement::Retry(PendingResidentSend::Prepared {
                        admission,
                        completion,
                        ordinary,
                        seq_trace,
                        payload,
                    });
                }
            },
            channel @ PendingResidentSendPayload::DeferredCallerAlias { .. }
            | channel @ PendingResidentSendPayload::ChannelAlias { .. }
            | channel @ PendingResidentSendPayload::ChannelReplyReady { .. }
            | channel @ PendingResidentSendPayload::Remote { .. }
            | channel @ PendingResidentSendPayload::Port { .. }
            | channel @ PendingResidentSendPayload::DeadSource(_) => payload = channel,
            ready @ (PendingResidentSendPayload::Ready(..)
            | PendingResidentSendPayload::SelfReady(..)) => payload = ready,
            PendingResidentSendPayload::Dropped => {}
        }

        if let Err(error) = Self::prepare_selected_send_port_trace_batch(
            port_table,
            self.host_op_router,
            &mut ordinary,
        ) {
            if matches!(error, dreamvm_port::SelectedTracePortBatchError::Storage) {
                return RunningResidentSendSettlement::Retry(PendingResidentSend::Prepared {
                    admission,
                    completion,
                    ordinary,
                    seq_trace,
                    payload,
                });
            }
            let failure =
                self.abort_selected_send_completion(task, &mut completion, Failure::Publication);
            task.pending_resident_materialization.set(Some(
                crate::task::PendingResidentMaterialization::Send(PendingResidentSend::Prepared {
                    admission,
                    completion,
                    ordinary,
                    seq_trace,
                    payload,
                }),
            ));
            return RunningResidentSendSettlement::Fatal(failure);
        }

        if ordinary.iter().any(|entry| {
            matches!(
                entry,
                PendingResidentOrdinarySendTrace::CustomRecipe { .. }
                    | PendingResidentOrdinarySendTrace::ModuleEvent(_)
                    | PendingResidentOrdinarySendTrace::RoutedPort(_)
                    | PendingResidentOrdinarySendTrace::PortBatch { .. }
                    | PendingResidentOrdinarySendTrace::PortBatched(_)
            )
        }) {
            return RunningResidentSendSettlement::Retry(PendingResidentSend::Prepared {
                admission,
                completion,
                ordinary,
                seq_trace,
                payload,
            });
        }

        // OTP traces the port send before attempting the command, including
        // busy and badarg outcomes. A callback never retains a PortTable loan.
        if matches!(payload, PendingResidentSendPayload::Port { .. })
            && ordinary.iter().any(|entry| {
                matches!(
                    entry,
                    PendingResidentOrdinarySendTrace::PreparedModuleEvent(_)
                        | PendingResidentOrdinarySendTrace::CallbackReady(_)
                )
            })
        {
            if let Err(incident) =
                Self::commit_selected_send_prefix_before_callback(&mut self.context, &mut ordinary)
            {
                task.interp.retain_resident_code_mutation_retirement(
                    dreamvm_interp::ResidentCodeMutationRetirement::Incident(incident),
                );
                let failure = self.abort_selected_send_completion(
                    task,
                    &mut completion,
                    Failure::Publication,
                );
                task.pending_resident_materialization.set(Some(
                    crate::task::PendingResidentMaterialization::Send(
                        PendingResidentSend::Prepared {
                            admission,
                            completion,
                            ordinary,
                            seq_trace,
                            payload,
                        },
                    ),
                ));
                return RunningResidentSendSettlement::Fatal(failure);
            }
            return RunningResidentSendSettlement::Retry(PendingResidentSend::Prepared {
                admission,
                completion,
                ordinary,
                seq_trace,
                payload,
            });
        }

        self.finish_prepared_selected_send(
            task, heap_scope, port_table, admission, completion, ordinary, seq_trace, payload,
        )
    }

    fn advance_selected_ordinary_send_trace(
        context: &mut ResidentCallbackContext<'_, '_>,
        port_table: Option<&dreamvm_port::PortTable>,
        state: crate::task::PendingResidentOrdinarySendTrace,
    ) -> RunningOrdinarySendTraceAdvance {
        use crate::task::PendingResidentOrdinarySendTrace as Trace;
        use dreamvm_trace::registry::SelectedTraceDestination;

        match state {
            filter @ Trace::Filter { .. } => RunningOrdinarySendTraceAdvance::Retry(
                filter,
                0,
                crate::task::SelectedPortTracePending::Work,
            ),
            Trace::Recipe {
                tracer: SelectedTraceDestination::Module { module, state },
                recipe,
                flags,
            } if module.as_str() != "erl_tracer" => RunningOrdinarySendTraceAdvance::Ready(
                Trace::CustomRecipe {
                    module,
                    state,
                    parts: recipe.into_selected_port_parts(),
                    flags,
                },
                0,
            ),
            Trace::Recipe {
                tracer: tracer @ SelectedTraceDestination::Module { .. },
                recipe,
                flags,
            } => match selected_builtin_tracer_destination(
                &tracer,
                Some(recipe.tracee()),
                port_table,
            ) {
                Ok(Some(destination)) => Self::advance_selected_ordinary_send_trace(
                    context,
                    port_table,
                    Trace::Recipe {
                        tracer: destination,
                        recipe,
                        flags,
                    },
                ),
                Ok(None) => RunningOrdinarySendTraceAdvance::Ready(Trace::Dropped, 0),
                Err(()) => RunningOrdinarySendTraceAdvance::Unsupported,
            },
            Trace::Recipe {
                tracer: SelectedTraceDestination::Process(tracer),
                recipe,
                flags,
            } => {
                let route = match context.state.prepare_resident_delivery_route(&tracer) {
                    Ok(Some(route)) => route,
                    Ok(None) => return RunningOrdinarySendTraceAdvance::Ready(Trace::Dropped, 0),
                    Err(()) => {
                        return RunningOrdinarySendTraceAdvance::Retry(
                            Trace::Recipe {
                                tracer: SelectedTraceDestination::Process(tracer),
                                recipe,
                                flags,
                            },
                            0,
                            crate::task::SelectedPortTracePending::ResourceRefusal,
                        );
                    }
                };
                match route.prepare_send_trace(recipe) {
                    Ok(delivery) => {
                        RunningOrdinarySendTraceAdvance::Ready(Trace::Ready(delivery), 0)
                    }
                    Err(failure) => RunningOrdinarySendTraceAdvance::Retry(
                        Trace::Recipe {
                            tracer: SelectedTraceDestination::Process(tracer),
                            recipe: failure.into_recipe(),
                            flags,
                        },
                        0,
                        crate::task::SelectedPortTracePending::ResourceRefusal,
                    ),
                }
            }
            Trace::Recipe {
                tracer: SelectedTraceDestination::Port(port),
                recipe,
                flags: _,
            } => Self::advance_selected_ordinary_port_trace(
                crate::task::PendingSelectedPortTrace::new(port, recipe.into_selected_port_parts()),
            ),
            Trace::Port(event) => Self::advance_selected_ordinary_port_trace(event),
            ready => RunningOrdinarySendTraceAdvance::Ready(ready, 0),
        }
    }

    /// Reserve all ordinary IP trace frames without publishing a prefix.
    /// The first port event retains the owned batch through any later payload
    /// or containment retry; every other port event retains its exact source.
    fn prepare_selected_send_port_trace_batch(
        port_table: &mut dreamvm_port::PortTable,
        router: Option<&HostOpRouter>,
        ordinary: &mut [crate::task::PendingResidentOrdinarySendTrace],
    ) -> Result<(), dreamvm_port::SelectedTracePortBatchError> {
        use crate::task::PendingResidentOrdinarySendTrace as Trace;

        for entry in ordinary.iter_mut() {
            if router.is_some()
                && matches!(entry, Trace::Port(event) if port_table.selected_port_home(&event.port).ok().flatten().is_some_and(|home| home != port_table.original_home()))
            {
                let Trace::Port(event) = std::mem::replace(entry, Trace::Dropped) else {
                    unreachable!("same event");
                };
                *entry = match prepare_routed_port_trace(port_table, router, event) {
                    Ok(routed) => Trace::RoutedPort(routed),
                    Err(event) => {
                        *entry = Trace::Port(event);
                        return Err(dreamvm_port::SelectedTracePortBatchError::Storage);
                    }
                };
            }
        }
        if ordinary
            .iter()
            .any(|entry| matches!(entry, Trace::PortBatch { .. }))
        {
            return Ok(());
        }
        let count = ordinary
            .iter()
            .filter(|entry| matches!(entry, Trace::Port(_)))
            .count();
        if count == 0 {
            return Ok(());
        }
        let mut payloads = Vec::new();
        payloads
            .try_reserve_exact(count)
            .map_err(|_| dreamvm_port::SelectedTracePortBatchError::Storage)?;
        for entry in ordinary.iter_mut() {
            if let Trace::Port(event) = entry {
                payloads.push((
                    event.port.clone(),
                    event
                        .ready
                        .take()
                        .expect("all ordinary port traces finish encoding before batch admission"),
                ));
            }
        }
        let batch = match port_table.prepare_selected_trace_port_batch(payloads) {
            Ok(batch) => batch,
            Err((error, payloads)) => {
                let mut restored = payloads.into_iter();
                for entry in ordinary.iter_mut() {
                    if let Trace::Port(event) = entry {
                        let (port, payload) = restored
                            .next()
                            .expect("one restored payload per port event");
                        debug_assert_eq!(port, event.port);
                        event.ready = Some(payload);
                    }
                }
                debug_assert!(restored.next().is_none());
                return Err(error);
            }
        };
        let mut first = Some(batch);
        for entry in ordinary.iter_mut() {
            if matches!(entry, Trace::Port(_)) {
                let Trace::Port(event) = std::mem::replace(entry, Trace::Dropped) else {
                    unreachable!("one selected port trace remains in its slot")
                };
                *entry = match first.take() {
                    Some(batch) => Trace::PortBatch { batch, event },
                    None => Trace::PortBatched(event),
                };
            }
        }
        Ok(())
    }

    /// Settle one Rust-host-owned send without projecting a running Task.
    ///
    /// Source construction has already occurred under the exact RustHost
    /// inventory. This terminal consumes only the source-free destination
    /// preflight and owned send roles, then preserves OTP's ordinary trace,
    /// sequential SEND, and payload publication order.
    /// Normalize only owned host sources before any resident owner loan.
    #[allow(
        clippy::result_large_err,
        reason = "refusal returns the original move-only send owner without fallible allocation"
    )]
    pub(crate) fn prepare_rust_host_send_trace_sources(
        sender: &DreamPid,
        vm_registries: Option<&dreamvm_bif_erlang::VmRegistries>,
        pending: crate::task::PendingResidentSend,
    ) -> Result<crate::task::PendingResidentSend, RustHostResidentSendSettlement> {
        use crate::task::{
            PendingResidentOrdinarySendTrace, PendingResidentSend, PendingResidentSendCompletion,
            PendingResidentSeqTraceSend,
        };
        use dreamvm_interp::SelectedSendFailure as Failure;
        let fatal =
            |failure, retirement_incident, incident| RustHostResidentSendSettlement::Fatal {
                failure,
                retirement_incident,
                incident,
            };
        let Some(vm) = vm_registries else {
            return Err(RustHostResidentSendSettlement::FatalRetiring {
                retirement_incident: false,
                pending,
                failure: Failure::ProgramGeneration,
                incident: None,
            });
        };
        Ok(match pending {
            PendingResidentSend::SourcesPrepared {
                preflight,
                sources,
                retirement_incident,
            } => {
                if retirement_incident
                    || !matches!(
                        preflight.completion,
                        PendingResidentSendCompletion::RustHost(..)
                    )
                {
                    let failure = if retirement_incident {
                        Failure::Publication
                    } else {
                        Failure::StaleRequest
                    };
                    return Err(RustHostResidentSendSettlement::FatalRetiring {
                        retirement_incident,
                        pending: PendingResidentSend::SourcesPrepared {
                            preflight,
                            sources,
                            retirement_incident,
                        },
                        failure,
                        incident: None,
                    });
                }
                let crate::task::PendingResidentSendPreflight {
                    completion,
                    destination,
                    trace_target,
                    seq_trace_receiver,
                    operation,
                    routes,
                    mut ordinary,
                } = preflight;
                let (
                    payload_source,
                    ordinary_sources,
                    seq_source,
                    authored_trace_target,
                    copy_observation,
                ) = sources.into_parts();
                assert!(
                    authored_trace_target.is_empty(),
                    "a Rust-host send has no authored invalid-target source"
                );
                if ordinary_sources.len() != routes.len() {
                    let mut incident =
                        retire_selected_send_values((payload_source, ordinary_sources, seq_source));
                    retain_first_panic(
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            drop((routes, ordinary))
                        })),
                        &mut incident,
                    );
                    retain_first_panic(
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            drop((
                                completion,
                                destination,
                                trace_target,
                                seq_trace_receiver,
                                authored_trace_target,
                            ))
                        })),
                        &mut incident,
                    );
                    return Err(fatal(Failure::Detach, incident.is_some(), incident));
                }
                let mut remaining = routes.into_iter().zip(ordinary_sources);
                for (route, message) in remaining.by_ref() {
                    let (route, recipe) = dreamvm_bif_erlang::trace::prepare_selected_send_event(
                        route,
                        message,
                        sender,
                        trace_target.clone(),
                        operation,
                    );
                    ordinary.push(PendingResidentOrdinarySendTrace::from_recipe(route, recipe));
                }
                drop(remaining);
                let seq_trace = match (seq_source, seq_trace_receiver) {
                    (None, _) => None,
                    (Some((message, token)), Some(seq_trace_receiver)) => {
                        match dreamvm_bif_erlang::seq_trace::prepare_selected_send_event(
                            vm,
                            seq_trace_receiver,
                            message,
                            token,
                        ) {
                            Ok(Some((tracer, recipe))) => {
                                Some(PendingResidentSeqTraceSend::Recipe { tracer, recipe })
                            }
                            Ok(None) => None,
                            Err((message, token)) => {
                                let mut incident = retire_selected_send_values((
                                    message,
                                    token,
                                    payload_source,
                                    ordinary,
                                ));
                                retain_first_panic(
                                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                        drop((
                                            completion,
                                            destination,
                                            trace_target,
                                            authored_trace_target,
                                        ))
                                    })),
                                    &mut incident,
                                );
                                return Err(fatal(Failure::Detach, incident.is_some(), incident));
                            }
                        }
                    }
                    (Some((message, token)), None) => {
                        let mut incident =
                            retire_selected_send_values((message, token, payload_source, ordinary));
                        retain_first_panic(
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                drop((completion, destination, trace_target, authored_trace_target))
                            })),
                            &mut incident,
                        );
                        return Err(fatal(Failure::Detach, incident.is_some(), incident));
                    }
                };
                PendingResidentSend::Prepared {
                    admission: None,
                    completion,
                    ordinary: crate::task::prepared_resident_send_traces_from_fresh(ordinary),
                    seq_trace,
                    payload: destination.bind_payload(
                        sender.clone(),
                        payload_source,
                        copy_observation,
                    ),
                }
            }
            prepared @ PendingResidentSend::Prepared { .. } => prepared,
            other => {
                return Err(RustHostResidentSendSettlement::FatalRetiring {
                    retirement_incident: false,
                    pending: other,
                    failure: Failure::StaleRequest,
                    incident: None,
                });
            }
        })
    }

    fn with_rust_host_send_process<R>(
        context: &mut ResidentCallbackContext<'_, '_>,
        sender: &DreamPid,
        purpose: crate::host_attachment::RustHostEffectPurpose,
        use_process: impl FnOnce(&mut dreamvm_process::Process) -> R,
    ) -> Option<R> {
        let ResidentAccess::Unleased(residents) = &mut context.residents else {
            return None;
        };
        match purpose {
            crate::host_attachment::RustHostEffectPurpose::Live => residents
                .with_resident_mut(sender, use_process)
                .ok()
                .flatten(),
            crate::host_attachment::RustHostEffectPurpose::TerminalCallback => {
                let mut claim = claim_deferred_selected_owner_exit(residents, sender)
                    .ok()
                    .flatten()?;
                let result = use_process(
                    claim
                        .lease
                        .as_mut()
                        .expect("callback retains its resident")
                        .process_mut(),
                );
                drop(claim);
                Some(result)
            }
        }
    }

    pub(crate) fn settle_rust_host_selected_send_in(
        context: &mut ResidentCallbackContext<'_, '_>,
        port_table: Option<&mut dreamvm_port::PortTable>,
        vm_registries: Option<&dreamvm_bif_erlang::VmRegistries>,
        sender: &DreamPid,
        purpose: crate::host_attachment::RustHostEffectPurpose,
        pending: crate::task::PendingResidentSend,
        mut request: Option<&mut crate::process_kernel::ResidentRequest>,
    ) -> RustHostResidentSendSettlement {
        use crate::task::{
            PendingResidentOrdinarySendTrace, PendingResidentSend, PendingResidentSendCompletion,
            PendingResidentSendPayload, PendingResidentSeqTraceSend,
        };
        use dreamvm_interp::SelectedSendFailure as Failure;

        let fatal =
            |failure, retirement_incident, incident| RustHostResidentSendSettlement::Fatal {
                failure,
                retirement_incident,
                incident,
            };
        let Some(_vm) = vm_registries else {
            return RustHostResidentSendSettlement::FatalRetiring {
                retirement_incident: false,
                pending,
                failure: Failure::ProgramGeneration,
                incident: None,
            };
        };

        let PendingResidentSend::Prepared {
            admission,
            mut completion,
            mut ordinary,
            mut seq_trace,
            mut payload,
        } = pending
        else {
            unreachable!("one RustHost send normalizes to prepared publication")
        };
        let first_ordinary = ordinary.next_to_advance();
        if !matches!(completion, PendingResidentSendCompletion::RustHost(..)) {
            return RustHostResidentSendSettlement::FatalRetiring {
                retirement_incident: false,
                pending: PendingResidentSend::Prepared {
                    admission,
                    completion,
                    ordinary,
                    seq_trace,
                    payload,
                },
                failure: Failure::StaleRequest,
                incident: None,
            };
        }

        if let PendingResidentSendCompletion::RustHost(Some(detach), _, Some(debit)) = &completion {
            assert!(matches!(payload, PendingResidentSendPayload::Dropped));
            let detach = *detach;
            let debit = *debit;
            let session = Self::with_rust_host_send_process(context, sender, purpose, |process| {
                process
                    .settle_native_send_copy(detach, debit)
                    .expect("the accepted native copy retains its Process slot");
                process
                    .take_resident_send_source_detach(detach)
                    .expect("the settled native source remains installed")
            });
            let Some(session) = session else {
                return RustHostResidentSendSettlement::Retry(PendingResidentSend::Prepared {
                    admission,
                    completion,
                    ordinary,
                    seq_trace,
                    payload,
                });
            };
            if let Some(vm) = vm_registries {
                vm.runtime_metrics.add_reductions(u64::from(debit));
            }
            #[cfg(feature = "test-observability")]
            crate::effect_counters::record_native_copy_receipt(debit);
            let session_incident = retire_selected_send_values(session);
            let PendingResidentSendCompletion::RustHost(_, incident, _) = completion else {
                unreachable!()
            };
            let mut incident = incident;
            if let Some(later) = session_incident {
                retain_first_panic(Err(later), &mut incident);
            }
            if let Some(incident) = incident {
                return fatal(Failure::Publication, true, Some(incident));
            }
            return RustHostResidentSendSettlement::Installed;
        }

        for index in first_ordinary..ordinary.len() {
            let state = std::mem::replace(
                &mut ordinary[index],
                PendingResidentOrdinarySendTrace::Dropped,
            );
            match Self::advance_selected_ordinary_send_trace(context, port_table.as_deref(), state)
            {
                RunningOrdinarySendTraceAdvance::Ready(next, _) => {
                    ordinary[index] = next;
                    ordinary.advance_after_ready(index);
                }
                RunningOrdinarySendTraceAdvance::Retry(next, _, _) => {
                    ordinary[index] = next;
                    return RustHostResidentSendSettlement::Retry(PendingResidentSend::Prepared {
                        admission,
                        completion,
                        ordinary,
                        seq_trace,
                        payload,
                    });
                }
                RunningOrdinarySendTraceAdvance::Unsupported => {
                    return RustHostResidentSendSettlement::FatalRetiring {
                        retirement_incident: false,
                        pending: PendingResidentSend::Prepared {
                            admission,
                            completion,
                            ordinary,
                            seq_trace,
                            payload,
                        },
                        failure: Failure::Publication,
                        incident: None,
                    };
                }
            }
        }

        if let Some(state) = seq_trace.take() {
            match state {
                PendingResidentSeqTraceSend::Recipe { tracer, recipe } => {
                    let route = match context.state.prepare_resident_delivery_route(&tracer) {
                        Ok(Some(route)) => Some(route),
                        Ok(None) => None,
                        Err(()) => {
                            seq_trace =
                                Some(PendingResidentSeqTraceSend::Recipe { tracer, recipe });
                            return RustHostResidentSendSettlement::Retry(
                                PendingResidentSend::Prepared {
                                    admission,
                                    completion,
                                    ordinary,
                                    seq_trace,
                                    payload,
                                },
                            );
                        }
                    };
                    if let Some(route) = route {
                        match route.prepare_seq_trace_send(recipe) {
                            Ok(delivery) => {
                                seq_trace = Some(PendingResidentSeqTraceSend::Ready(delivery));
                            }
                            Err(failure) => {
                                seq_trace = Some(PendingResidentSeqTraceSend::Recipe {
                                    tracer,
                                    recipe: failure.into_recipe(),
                                });
                                return RustHostResidentSendSettlement::Retry(
                                    PendingResidentSend::Prepared {
                                        admission,
                                        completion,
                                        ordinary,
                                        seq_trace,
                                        payload,
                                    },
                                );
                            }
                        }
                    }
                }
                ready @ PendingResidentSeqTraceSend::Ready(_) => seq_trace = Some(ready),
            }
        }

        let payload_state = std::mem::replace(&mut payload, PendingResidentSendPayload::Dropped);
        match payload_state {
            PendingResidentSendPayload::LocalMessage {
                route,
                message,
                copy_observation,
            } => match route.prepare_user_message_recover(message) {
                Ok(delivery) => {
                    payload = PendingResidentSendPayload::Ready(delivery, copy_observation)
                }
                Err((route, message)) => {
                    payload = PendingResidentSendPayload::LocalMessage {
                        route,
                        message,
                        copy_observation,
                    };
                    return RustHostResidentSendSettlement::Retry(PendingResidentSend::Prepared {
                        admission,
                        completion,
                        ordinary,
                        seq_trace,
                        payload,
                    });
                }
            },
            PendingResidentSendPayload::AliasSignal {
                route,
                recipe,
                copy_observation,
            } => match route.prepare_signal_recipe_recover(recipe) {
                Ok(delivery) => {
                    payload = PendingResidentSendPayload::Ready(delivery, copy_observation)
                }
                Err((route, recipe)) => {
                    payload = PendingResidentSendPayload::AliasSignal {
                        route,
                        recipe,
                        copy_observation,
                    };
                    return RustHostResidentSendSettlement::Retry(PendingResidentSend::Prepared {
                        admission,
                        completion,
                        ordinary,
                        seq_trace,
                        payload,
                    });
                }
            },
            retained @ PendingResidentSendPayload::DeferredCallerAlias { .. }
            | retained @ PendingResidentSendPayload::ChannelAlias { .. }
            | retained @ PendingResidentSendPayload::ChannelReplyReady { .. }
            | retained @ PendingResidentSendPayload::Remote { .. }
            | retained @ PendingResidentSendPayload::Port { .. }
            | retained @ PendingResidentSendPayload::Ready(..)
            | retained @ PendingResidentSendPayload::SelfReady(..)
            | retained @ PendingResidentSendPayload::DeadSource(_) => payload = retained,
            PendingResidentSendPayload::Dropped => {}
        }

        let Some(_vm) = vm_registries else {
            return RustHostResidentSendSettlement::FatalRetiring {
                retirement_incident: false,
                pending: PendingResidentSend::Prepared {
                    admission,
                    completion,
                    ordinary,
                    seq_trace,
                    payload,
                },
                failure: Failure::ProgramGeneration,
                incident: None,
            };
        };

        if request.is_some()
            && let PendingResidentSendPayload::Ready(delivery, _) = &mut payload
            && delivery.prepare_owner_local_message_storage().is_err()
        {
            return RustHostResidentSendSettlement::Retry(PendingResidentSend::Prepared {
                admission,
                completion,
                ordinary,
                seq_trace,
                payload,
            });
        }
        if ordinary.iter().any(|event| {
            matches!(
                event,
                PendingResidentOrdinarySendTrace::Port(_)
                    | PendingResidentOrdinarySendTrace::RoutedPort(_)
                    | PendingResidentOrdinarySendTrace::PortBatch { .. }
                    | PendingResidentOrdinarySendTrace::PortBatched(_)
            )
        }) {
            let Some(table) = port_table else {
                return RustHostResidentSendSettlement::FatalRetiring {
                    retirement_incident: false,
                    pending: PendingResidentSend::Prepared {
                        admission,
                        completion,
                        ordinary,
                        seq_trace,
                        payload,
                    },
                    failure: Failure::Publication,
                    incident: None,
                };
            };
            if let Err(error) =
                Self::prepare_selected_send_port_trace_batch(table, None, &mut ordinary)
            {
                if matches!(error, dreamvm_port::SelectedTracePortBatchError::Storage) {
                    return RustHostResidentSendSettlement::Retry(PendingResidentSend::Prepared {
                        admission,
                        completion,
                        ordinary,
                        seq_trace,
                        payload,
                    });
                }
                return RustHostResidentSendSettlement::FatalRetiring {
                    retirement_incident: false,
                    pending: PendingResidentSend::Prepared {
                        admission,
                        completion,
                        ordinary,
                        seq_trace,
                        payload,
                    },
                    failure: Failure::Publication,
                    incident: None,
                };
            }
        }
        if ordinary.iter().any(|entry| {
            matches!(
                entry,
                PendingResidentOrdinarySendTrace::CustomRecipe { .. }
                    | PendingResidentOrdinarySendTrace::ModuleEvent(_)
                    | PendingResidentOrdinarySendTrace::PreparedModuleEvent(_)
                    | PendingResidentOrdinarySendTrace::CallbackReady(_)
                    | PendingResidentOrdinarySendTrace::RoutedPort(_)
                    | PendingResidentOrdinarySendTrace::PortBatch { .. }
                    | PendingResidentOrdinarySendTrace::PortBatched(_)
            )
        }) {
            let arguments_ready = !ordinary.iter().any(|entry| {
                matches!(
                    entry,
                    PendingResidentOrdinarySendTrace::CustomRecipe { .. }
                        | PendingResidentOrdinarySendTrace::ModuleEvent(_)
                )
            });
            let stop = ordinary
                .iter()
                .position(|entry| {
                    matches!(
                        entry,
                        PendingResidentOrdinarySendTrace::RoutedPort(_)
                            | PendingResidentOrdinarySendTrace::PreparedModuleEvent(_)
                            | PendingResidentOrdinarySendTrace::CallbackReady(_)
                    )
                })
                .unwrap_or(ordinary.len());
            let commits_prefix = arguments_ready
                && ordinary[..stop]
                    .iter()
                    .any(|entry| matches!(entry, PendingResidentOrdinarySendTrace::Ready(_)))
                && !ordinary.iter().any(|entry| {
                    matches!(
                        entry,
                        PendingResidentOrdinarySendTrace::RoutedPort(_)
                            | PendingResidentOrdinarySendTrace::PortBatch { .. }
                            | PendingResidentOrdinarySendTrace::PortBatched(_)
                    )
                });
            if commits_prefix
                && request
                    .as_deref_mut()
                    .is_some_and(|request| !request.begin_send_publication())
            {
                return RustHostResidentSendSettlement::Cancelled(PendingResidentSend::Prepared {
                    admission,
                    completion,
                    ordinary,
                    seq_trace,
                    payload,
                });
            }
            if arguments_ready
                && !ordinary.iter().any(|entry| {
                    matches!(
                        entry,
                        PendingResidentOrdinarySendTrace::RoutedPort(_)
                            | PendingResidentOrdinarySendTrace::PortBatch { .. }
                            | PendingResidentOrdinarySendTrace::PortBatched(_)
                    )
                })
                && let Err(incident) =
                    Self::commit_selected_send_prefix_before_callback(context, &mut ordinary)
            {
                let pending = PendingResidentSend::Prepared {
                    admission,
                    completion,
                    ordinary,
                    seq_trace,
                    payload,
                };
                return RustHostResidentSendSettlement::FatalRetiring {
                    retirement_incident: false,
                    pending,
                    failure: Failure::Publication,
                    incident: Some(incident),
                };
            }
            return RustHostResidentSendSettlement::Retry(PendingResidentSend::Prepared {
                admission,
                completion,
                ordinary,
                seq_trace,
                payload,
            });
        }
        if let PendingResidentSendPayload::ChannelAlias {
            reservation,
            payload: source,
        } = payload
        {
            return RustHostResidentSendSettlement::Retry(PendingResidentSend::Prepared {
                admission,
                completion,
                ordinary,
                seq_trace,
                payload: PendingResidentSendPayload::ChannelReplyReady {
                    reservation,
                    payload: source,
                },
            });
        }
        if request.is_some_and(|request| !request.begin_send_publication()) {
            return RustHostResidentSendSettlement::Cancelled(PendingResidentSend::Prepared {
                admission,
                completion,
                ordinary,
                seq_trace,
                payload,
            });
        }
        let native_detach = match &completion {
            PendingResidentSendCompletion::RustHost(request, _, _) => *request,
            _ => None,
        };
        if let Err(incident) = Self::commit_prepared_selected_send_traces_in(
            context,
            ordinary,
            if native_detach.is_some() {
                None
            } else {
                seq_trace.take()
            },
        ) {
            if let Some(later) = retire_selected_send_values(payload) {
                crate::host_attachment::retire_panic_contained(later);
            }
            return fatal(Failure::Publication, true, Some(incident));
        }
        let mut native_token_accepted = None;
        if let Some(detach) = native_detach {
            #[cfg(feature = "test-observability")]
            if crate::effect_counters::take_native_lookup_pause(false) {
                return RustHostResidentSendSettlement::Retry(PendingResidentSend::Prepared {
                    admission,
                    completion,
                    ordinary: Default::default(),
                    seq_trace,
                    payload,
                });
            }
            let PendingResidentSendPayload::Ready(delivery, _) = &payload else {
                unreachable!("a native local send retains its prepared delivery");
            };
            let target = delivery.destination_pid().clone();
            let directory = context.state.pid_directory_handle();
            let accepted = Self::with_rust_host_send_process(context, sender, purpose, |process| {
                let previous = process
                    .with_resident_send_source_detach_mut(detach, |session| {
                        session.native_send_acceptance().map(|(_, token)| token)
                    })
                    .map_err(|_| ())?;
                if let Some(token) = previous {
                    return Ok(Ok(token));
                }
                let receipt = directory
                    .prepare_send_copy_acceptance(&target)
                    .map_err(|_| ())?;
                match receipt {
                    Some(receipt) => process.accept_native_send_copy(detach, receipt).map(Ok),
                    None => {
                        process.settle_native_send_copy(detach, 0)?;
                        process.take_resident_send_source_detach(detach).map(Err)
                    }
                }
            });
            let token_accepted = match accepted {
                Some(Ok(Ok(token))) => token,
                Some(Ok(Err(session))) => {
                    #[cfg(feature = "test-observability")]
                    crate::effect_counters::record_native_copy_receipt(0);
                    let incident = retire_selected_send_values((payload, seq_trace, session));
                    if let Some(incident) = incident {
                        return fatal(Failure::Publication, true, Some(incident));
                    }
                    return RustHostResidentSendSettlement::Installed;
                }
                _ => {
                    return RustHostResidentSendSettlement::Retry(PendingResidentSend::Prepared {
                        admission,
                        completion,
                        ordinary: Default::default(),
                        seq_trace,
                        payload,
                    });
                }
            };
            native_token_accepted = Some(token_accepted);
            if token_accepted
                && let Err(incident) = Self::commit_prepared_selected_send_traces_in(
                    context,
                    Default::default(),
                    seq_trace.take(),
                )
            {
                let PendingResidentSendCompletion::RustHost(_, retained, _) = &mut completion
                else {
                    unreachable!("native acceptance retains its RustHost completion");
                };
                retain_first_panic(Err(incident), retained);
            }
            #[cfg(feature = "test-observability")]
            if crate::effect_counters::take_native_lookup_pause(true) {
                return RustHostResidentSendSettlement::Retry(PendingResidentSend::Prepared {
                    admission,
                    completion,
                    ordinary: Default::default(),
                    seq_trace,
                    payload,
                });
            }
        }
        match payload {
            PendingResidentSendPayload::Ready(delivery, mut copy_observation)
                if native_detach.is_some() =>
            {
                let detach = native_detach.expect("the local native source retains its request");
                let token_accepted =
                    native_token_accepted.expect("native lookup precedes delivery");
                if (!token_accepted && delivery.selected_send_has_token())
                    || copy_observation
                        .first()
                        .and_then(|observation| observation.paid_copy_words())
                        .is_none()
                {
                    return RustHostResidentSendSettlement::Reprice(
                        PendingResidentSend::Prepared {
                            admission,
                            completion,
                            ordinary: Default::default(),
                            seq_trace,
                            payload: PendingResidentSendPayload::Ready(delivery, copy_observation),
                        },
                    );
                }
                let observation = &mut copy_observation[0];
                let (mut words, label) = observation
                    .paid_copy_words()
                    .expect("all paid roles are qualified");
                let (alias, priority) = delivery.selected_send_copy_shape();
                let alias = alias.cloned();
                if (alias.is_some() || priority) && token_accepted {
                    words = words
                        .saturating_add(7)
                        .saturating_add(label.expect("the accepted token has a paid label"));
                }
                let mut accepted = None;
                let mut claim_failure = None;
                let committed = context.commit_selected_message_with_pending_monitor(
                    delivery,
                    None,
                    alias.is_some() || priority,
                    || match observation.try_admit_literal_areas() {
                        Ok(claims) => Some(claims),
                        Err(error) => {
                            claim_failure = Some(error);
                            None
                        }
                    },
                    &mut accepted,
                );
                if let Some(mode) = accepted {
                    let debit = crate::process_kernel::send::selected_message_copy_debit(
                        words,
                        alias.as_ref(),
                        priority,
                        mode == dreamvm_process::InboxMessageDataMode::OffHeap,
                        true,
                    );
                    let PendingResidentSendCompletion::RustHost(_, incident, pending_debit) =
                        &mut completion
                    else {
                        unreachable!()
                    };
                    *pending_debit = Some(debit);
                    if let Err(later) = committed {
                        retain_first_panic(Err(later), incident);
                    }
                    if let Some(later) = retire_selected_send_values(copy_observation) {
                        retain_first_panic(Err(later), incident);
                    }
                    // Settle the accepted receipt before another turn can close
                    // the live sender. The retained debit branch cannot publish.
                    return Self::settle_rust_host_selected_send_in(
                        context,
                        None,
                        vm_registries,
                        sender,
                        purpose,
                        PendingResidentSend::Prepared {
                            admission,
                            completion,
                            ordinary: Default::default(),
                            seq_trace: None,
                            payload: PendingResidentSendPayload::Dropped,
                        },
                        None,
                    );
                }
                let delivery = match committed {
                    Ok(Err(delivery)) => delivery,
                    Ok(Ok(_)) => unreachable!("an accepted native delivery records its mode"),
                    Err(incident) => return fatal(Failure::Publication, true, Some(incident)),
                };
                if matches!(
                    claim_failure,
                    Some(dreamvm_term::SelectedSendLiteralAdmissionFailure::CounterOverflow)
                ) {
                    return RustHostResidentSendSettlement::FatalRetiring {
                        retirement_incident: false,
                        pending: PendingResidentSend::Prepared {
                            admission,
                            completion,
                            ordinary: Default::default(),
                            seq_trace,
                            payload: PendingResidentSendPayload::Ready(delivery, copy_observation),
                        },
                        failure: Failure::Detach,
                        incident: None,
                    };
                }
                if context.monitor_target_is_live(delivery.destination_pid()) {
                    let pending = PendingResidentSend::Prepared {
                        admission,
                        completion,
                        ordinary: Default::default(),
                        seq_trace,
                        payload: PendingResidentSendPayload::Ready(delivery, copy_observation),
                    };
                    return if claim_failure.is_some() {
                        RustHostResidentSendSettlement::Reprice(pending)
                    } else {
                        RustHostResidentSendSettlement::Retry(pending)
                    };
                }
                let off_heap =
                    Self::with_rust_host_send_process(context, sender, purpose, |process| {
                        process
                            .with_resident_send_source_detach_mut(detach, |session| {
                                session
                                    .native_send_acceptance()
                                    .map(|(receipt, _)| receipt.effective_off_heap())
                            })
                            .ok()
                            .flatten()
                    })
                    .flatten();
                let Some(off_heap) = off_heap else {
                    return RustHostResidentSendSettlement::Retry(PendingResidentSend::Prepared {
                        admission,
                        completion,
                        ordinary: Default::default(),
                        seq_trace,
                        payload: PendingResidentSendPayload::Ready(delivery, copy_observation),
                    });
                };
                let qualified = match observation.try_admit_literal_areas() {
                    Ok(_claims) => Ok(crate::process_kernel::send::selected_message_copy_debit(
                        words,
                        alias.as_ref(),
                        priority,
                        off_heap,
                        true,
                    )),
                    Err(error) => Err(error),
                };
                let debit = match qualified {
                    Ok(debit) => debit,
                    Err(dreamvm_term::SelectedSendLiteralAdmissionFailure::NeedsReprice) => {
                        return RustHostResidentSendSettlement::Reprice(
                            PendingResidentSend::Prepared {
                                admission,
                                completion,
                                ordinary: Default::default(),
                                seq_trace,
                                payload: PendingResidentSendPayload::Ready(
                                    delivery,
                                    copy_observation,
                                ),
                            },
                        );
                    }
                    Err(dreamvm_term::SelectedSendLiteralAdmissionFailure::CounterOverflow) => {
                        return RustHostResidentSendSettlement::FatalRetiring {
                            retirement_incident: false,
                            pending: PendingResidentSend::Prepared {
                                admission,
                                completion,
                                ordinary: Default::default(),
                                seq_trace,
                                payload: PendingResidentSendPayload::Ready(
                                    delivery,
                                    copy_observation,
                                ),
                            },
                            failure: Failure::Detach,
                            incident: None,
                        };
                    }
                };
                let PendingResidentSendCompletion::RustHost(_, incident, pending_debit) =
                    &mut completion
                else {
                    unreachable!()
                };
                *pending_debit = Some(debit);
                if let Some(later) = retire_selected_send_values((delivery, copy_observation)) {
                    retain_first_panic(Err(later), incident);
                }
                return Self::settle_rust_host_selected_send_in(
                    context,
                    None,
                    vm_registries,
                    sender,
                    purpose,
                    PendingResidentSend::Prepared {
                        admission,
                        completion,
                        ordinary: Default::default(),
                        seq_trace: None,
                        payload: PendingResidentSendPayload::Dropped,
                    },
                    None,
                );
            }
            PendingResidentSendPayload::Ready(delivery, copy_observation) => {
                assert!(
                    copy_observation.is_empty(),
                    "RustHost has no BEAM copy invoice"
                );
                if let Err(incident) =
                    dreamvm_process::commit_prepared_resident_signal_delivery(context, delivery)
                {
                    return fatal(Failure::Publication, true, Some(incident));
                }
            }
            PendingResidentSendPayload::ChannelAlias { .. }
            | PendingResidentSendPayload::ChannelReplyReady { .. } => {
                unreachable!("channel reply settles on the original postloan send")
            }
            PendingResidentSendPayload::DeferredCallerAlias {
                alias,
                generation,
                payload,
            } => {
                let directory = context.state.pid_directory_handle();
                let completion = match &mut context.residents {
                    ResidentAccess::Unleased(residents) => {
                        claim_deferred_selected_owner_exit(residents, sender)
                            .ok()
                            .flatten()
                            .and_then(|mut claim| {
                                let prepared =
                                    claim.prepared.as_mut().expect("callback retains its close");
                                if prepared.prepared.directory != generation
                                    || !prepared
                                        .prepared
                                        .cleanup
                                        .owner_exit()
                                        .matches_resident_close(&directory, sender, generation)
                                {
                                    return None;
                                }
                                prepared
                                    .prepared
                                    .cleanup
                                    .owner_exit_mut()
                                    .take_closed_caller_alias(&alias)
                            })
                    }
                    ResidentAccess::Current(_) | ResidentAccess::CurrentMetadata { .. } => None,
                };
                let (message, token) = payload.into_owned_parts();
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    drop(token);
                    if let Some(completion) = completion {
                        completion.send_owned(message);
                    } else {
                        drop(message);
                    }
                }));
                if let Err(incident) = result {
                    return fatal(Failure::Publication, true, Some(incident));
                }
            }
            PendingResidentSendPayload::Remote { admission, payload } => {
                context.state.commit_owned_dist_send(admission, payload)
            }
            PendingResidentSendPayload::DeadSource(source) => {
                if let Some(incident) = retire_selected_send_values(source) {
                    return fatal(Failure::Publication, true, Some(incident));
                }
                let PendingResidentSendCompletion::RustHost(None, _, debit) = &mut completion
                else {
                    unreachable!("a prelookup dead host send has no accepted Process session");
                };
                *debit = Some(0);
                #[cfg(feature = "test-observability")]
                crate::effect_counters::record_native_copy_receipt(0);
            }
            PendingResidentSendPayload::Dropped => {}
            PendingResidentSendPayload::LocalMessage { .. }
            | PendingResidentSendPayload::AliasSignal { .. }
            | PendingResidentSendPayload::SelfReady(..)
            | PendingResidentSendPayload::Port { .. } => {
                unreachable!("the RustHost local payload prepares before commit")
            }
        }
        if let PendingResidentSendCompletion::RustHost(_, Some(incident), _) = completion {
            return fatal(Failure::Publication, true, Some(incident));
        }
        RustHostResidentSendSettlement::Installed
    }

    fn commit_selected_send_prefix_before_callback(
        context: &mut ResidentCallbackContext<'_, '_>,
        ordinary: &mut [crate::task::PendingResidentOrdinarySendTrace],
    ) -> std::thread::Result<()> {
        use crate::task::PendingResidentOrdinarySendTrace as Trace;
        let stop = ordinary
            .iter()
            .position(|entry| {
                matches!(
                    entry,
                    Trace::RoutedPort(_) | Trace::PreparedModuleEvent(_) | Trace::CallbackReady(_)
                )
            })
            .expect("one prepared custom route remains");
        for entry in &mut ordinary[..stop] {
            match std::mem::replace(entry, Trace::Dropped) {
                Trace::Ready(delivery) => {
                    dreamvm_process::commit_prepared_resident_signal_delivery(context, delivery)?;
                }
                Trace::Dropped => {}
                _ => unreachable!("Port trace prefixes settle through the original postlease send"),
            }
        }
        if matches!(ordinary[stop], Trace::PreparedModuleEvent(_)) {
            let Trace::PreparedModuleEvent(event) =
                std::mem::replace(&mut ordinary[stop], Trace::Dropped)
            else {
                unreachable!("same prepared callback");
            };
            ordinary[stop] = Trace::CallbackReady(event);
        }
        Ok(())
    }

    pub(crate) fn commit_prepared_selected_send_traces_in(
        context: &mut ResidentCallbackContext<'_, '_>,
        ordinary: crate::task::PreparedResidentSendTraces,
        seq_trace: Option<crate::task::PendingResidentSeqTraceSend>,
    ) -> std::thread::Result<()> {
        use crate::task::{PendingResidentOrdinarySendTrace as Trace, PendingResidentSeqTraceSend};
        // Every original Port frame has settled on the existing postlease purpose.
        for event in ordinary {
            match event {
                Trace::Ready(delivery) => {
                    dreamvm_process::commit_prepared_resident_signal_delivery(context, delivery)?;
                }
                Trace::Dropped => {}
                _ => unreachable!(
                    "the original send settles Port and custom traces before its payload"
                ),
            }
        }
        if let Some(event) = seq_trace {
            let delivery = match event {
                PendingResidentSeqTraceSend::Ready(delivery) => Some(delivery),
                PendingResidentSeqTraceSend::Recipe { .. } => {
                    unreachable!("the selected sequential trace prepares before publication")
                }
            };
            if let Some(delivery) = delivery {
                dreamvm_process::commit_prepared_resident_signal_delivery(context, delivery)?;
            }
        }
        Ok(())
    }

    fn commit_prepared_selected_send_traces(
        &mut self,
        ordinary: crate::task::PreparedResidentSendTraces,
        seq_trace: Option<crate::task::PendingResidentSeqTraceSend>,
    ) -> std::thread::Result<()> {
        Self::commit_prepared_selected_send_traces_in(&mut self.context, ordinary, seq_trace)
    }

    pub(crate) fn finish_selected_beam_send_after_publication(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        request: dreamvm_interp::SelectedSendRequest,
        result: dreamvm_interp::ProcessWord,
        containment: PreparedRunningProcessBifContainment,
    ) -> RunningResidentSendSettlement {
        if task.interp.mark_selected_send_saved_call(&request) {
            self.process_mut()
                .push_saved_call(dreamvm_process::SavedCallEvent::Send);
        }
        task.interp.complete_selected_send(request, result);
        self.finish_selected_beam_send_postpublication(task, heap_scope, containment)
    }

    pub(crate) fn finish_selected_beam_send_postpublication(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        containment: PreparedRunningProcessBifContainment,
    ) -> RunningResidentSendSettlement {
        // A self-directed port exit must reach the ordinary signal fold before
        // another opcode, even when staging owns no pending action.
        let self_signal_drain = self.context.residents.has_required_inbox_prefix();
        if containment.terminal.holder_drop_panic.is_some() {
            let completion = crate::run_loop::PendingActiveBeamCompletion::new(
                self.process().pid.clone(),
                OwnedTerm::portable_small(0).expect("zero belongs to the portable small domain"),
                crate::run_loop::PostBeamSlotEffect::None,
            );
            self.contain_running_process_bif_postpublication(
                task,
                heap_scope,
                containment,
                completion,
            );
            return RunningResidentSendSettlement::Installed(
                crate::task::PendingResidentSendOutcome::BeamYield,
            );
        }
        if !self.has_current_resident_action() {
            drop(containment);
            return RunningResidentSendSettlement::Installed(if self_signal_drain {
                crate::task::PendingResidentSendOutcome::BeamYield
            } else {
                crate::task::PendingResidentSendOutcome::BeamContinue
            });
        }
        match self.drain_current_selected_staging(task, heap_scope) {
            ActiveSelectedStagingDrain::Drained {
                preclose_panic: None,
            } => {
                drop(containment);
                RunningResidentSendSettlement::Installed(if self_signal_drain {
                    crate::task::PendingResidentSendOutcome::BeamYield
                } else {
                    crate::task::PendingResidentSendOutcome::BeamContinue
                })
            }
            ActiveSelectedStagingDrain::Parked { preclose_panic } => {
                if let Some(incident) = preclose_panic {
                    crate::host_attachment::retire_panic_contained(incident);
                }
                drop(containment);
                RunningResidentSendSettlement::Installed(
                    crate::task::PendingResidentSendOutcome::BeamYield,
                )
            }
            ActiveSelectedStagingDrain::Drained {
                preclose_panic: Some(incident),
            } => {
                crate::host_attachment::retire_panic_contained(incident);
                drop(containment);
                RunningResidentSendSettlement::Installed(
                    crate::task::PendingResidentSendOutcome::BeamYield,
                )
            }
            ActiveSelectedStagingDrain::Fatal(mut fatal) => {
                if let Err(incident) =
                    commit_contained_staged_failures(&mut self.context, &mut fatal)
                {
                    crate::host_attachment::retire_panic_contained(incident);
                }
                let completion = crate::run_loop::PendingActiveBeamCompletion::new(
                    self.process().pid.clone(),
                    OwnedTerm::portable_small(0)
                        .expect("zero belongs to the portable small domain"),
                    crate::run_loop::PostBeamSlotEffect::None,
                );
                self.contain_running_process_bif_postpublication(
                    task,
                    heap_scope,
                    containment,
                    completion,
                );
                RunningResidentSendSettlement::Installed(
                    crate::task::PendingResidentSendOutcome::BeamYield,
                )
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn finish_prepared_selected_port_send(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        port_table: &mut dreamvm_port::PortTable,
        request: dreamvm_interp::SelectedSendRequest,
        ordinary: crate::task::PreparedResidentSendTraces,
        seq_trace: Option<crate::task::PendingResidentSeqTraceSend>,
        port: dreamvm_term::Port,
        home: Option<usize>,
        operation: dreamvm_port::ResidentPortBang,
        policy: dreamvm_interp::SelectedSendPolicy,
        command_data: Option<OwnedTerm>,
        return_message: Option<OwnedTerm>,
        normal_result: dreamvm_interp::ProcessWord,
    ) -> RunningResidentSendSettlement {
        use crate::task::{
            PendingResidentSend, PendingResidentSendCompletion, PendingResidentSendPayload,
        };
        use dreamvm_interp::SelectedSendFailure as Failure;

        if let Some(home) = home {
            use dreamvm_node_substrate::selected_port_home::{
                SelectedPortHomeCall, SelectedPortHomeRequest,
            };
            let admitted = task.pending_resident_materialization.try_admit().is_ok();
            let sender = self.classic_datagram_home().cloned();
            let containment = if admitted && sender.is_some() {
                self.prepare_running_process_bif_postpublication_containment()
                    .ok()
            } else {
                None
            };
            let Some(mut containment) = containment else {
                return RunningResidentSendSettlement::Retry(PendingResidentSend::Prepared {
                    admission: None,
                    completion: PendingResidentSendCompletion::Beam(request),
                    ordinary,
                    seq_trace,
                    payload: PendingResidentSendPayload::Port {
                        port,
                        home: Some(home),
                        operation,
                        policy,
                        command_data,
                        return_message,
                    },
                });
            };
            let call = SelectedPortHomeCall::Bang {
                operation,
                data: command_data,
                policy: dreamvm_port::ResidentPortCommandPolicy {
                    nosuspend: policy.nosuspend,
                    force: false,
                },
            };
            let completion = dreamvm_node_substrate::ResidentHostEffects::bind(
                sender.expect("original Home ingress was admitted"),
                self.process().pid.clone(),
                self.schedule_directory_generation(),
            );
            if let Err(incident) = self.commit_prepared_selected_send_traces(ordinary, seq_trace) {
                retain_first_panic(Err(incident), &mut containment.terminal.holder_drop_panic);
            }
            let resume_ip = task.interp.ip;
            let source = SelectedPortHomeRequest {
                command_execution:
                    dreamvm_node_substrate::selected_port_home::SelectedPortCommandExecution::Queued,
                port: port.clone(),
                resume_ip,
                call,
                completion: completion.into(),
            };
            return RunningResidentSendSettlement::PortHome(
                crate::port_home_operation::PendingResidentPortHome {
                    port,
                    home,
                    request: None,
                    link_trace: None,
                    link: None,
                    demonitor_ack: None,
                    bang: Some(crate::port_home_operation::PortHomeBangCaller {
                        request: Some(request),
                        containment: Some(containment),
                        sources: [None, return_message],
                        resume_ip,
                    }),
                    phase: crate::port_home_operation::PortHomePhase::Admission(source),
                },
            );
        }
        let owner = match port_table.owner_snapshot(&port) {
            Ok(owner) => owner,
            Err(dreamvm_port::PortIdentityError::Storage) => {
                return RunningResidentSendSettlement::Retry(PendingResidentSend::Prepared {
                    admission: None,
                    completion: PendingResidentSendCompletion::Beam(request),
                    ordinary,
                    seq_trace,
                    payload: PendingResidentSendPayload::Port {
                        port,
                        home,
                        operation,
                        policy,
                        command_data,
                        return_message,
                    },
                });
            }
            Err(
                dreamvm_port::PortIdentityError::NonLocalPid
                | dreamvm_port::PortIdentityError::NonLocalPort
                | dreamvm_port::PortIdentityError::NonLocalRef,
            ) => {
                drop((ordinary, seq_trace, command_data, return_message));
                let failure = task
                    .interp
                    .abort_selected_send(&request)
                    .err()
                    .unwrap_or(Failure::Detach);
                return RunningResidentSendSettlement::Fatal(failure);
            }
        };
        let Some(owner) = owner else {
            let containment = match self.prepare_running_process_bif_postpublication_containment() {
                Ok(containment) => containment,
                Err(_) => {
                    return RunningResidentSendSettlement::Retry(PendingResidentSend::Prepared {
                        admission: None,
                        completion: PendingResidentSendCompletion::Beam(request),
                        ordinary,
                        seq_trace,
                        payload: PendingResidentSendPayload::Port {
                            port,
                            home,
                            operation,
                            policy,
                            command_data,
                            return_message,
                        },
                    });
                }
            };
            if let Err(incident) = self.commit_prepared_selected_send_traces(ordinary, seq_trace) {
                crate::host_attachment::retire_panic_contained(incident);
                drop((command_data, return_message));
                let failure = task
                    .interp
                    .abort_selected_send(&request)
                    .err()
                    .unwrap_or(Failure::Publication);
                return RunningResidentSendSettlement::Fatal(failure);
            }
            drop((command_data, return_message));
            return self.finish_selected_beam_send_after_publication(
                task,
                heap_scope,
                request,
                normal_result,
                containment,
            );
        };

        let connected = match &operation {
            dreamvm_port::ResidentPortBang::Command { connected }
            | dreamvm_port::ResidentPortBang::Close { connected }
            | dreamvm_port::ResidentPortBang::Connect { connected, .. } => Some(connected),
            dreamvm_port::ResidentPortBang::BadSignal => None,
        };
        if connected.is_none_or(|connected| connected != &owner) {
            let badsig = OwnedTerm::portable_atom(erly_symbols::Atom::known("badsig"));
            let caller = self.process().pid.clone();
            let delivery = match self.context.state.prepare_resident_port_exit(
                &owner,
                &caller,
                &port,
                dreamvm_process::PreparedResidentPortExitReason::Abnormal(&badsig),
            ) {
                dreamvm_process::PreparedResidentPortExit::Ready(delivery) => Some(delivery),
                dreamvm_process::PreparedResidentPortExit::Missing => None,
                dreamvm_process::PreparedResidentPortExit::Retry => {
                    drop(badsig);
                    return RunningResidentSendSettlement::Retry(PendingResidentSend::Prepared {
                        admission: None,
                        completion: PendingResidentSendCompletion::Beam(request),
                        ordinary,
                        seq_trace,
                        payload: PendingResidentSendPayload::Port {
                            port,
                            home,
                            operation,
                            policy,
                            command_data,
                            return_message,
                        },
                    });
                }
            };
            let mut containment = match self
                .prepare_running_process_bif_postpublication_containment()
            {
                Ok(containment) => containment,
                Err(_) => {
                    drop((delivery, badsig));
                    return RunningResidentSendSettlement::Retry(PendingResidentSend::Prepared {
                        admission: None,
                        completion: PendingResidentSendCompletion::Beam(request),
                        ordinary,
                        seq_trace,
                        payload: PendingResidentSendPayload::Port {
                            port,
                            home,
                            operation,
                            policy,
                            command_data,
                            return_message,
                        },
                    });
                }
            };
            if let Err(incident) = self.commit_prepared_selected_send_traces(ordinary, seq_trace) {
                crate::host_attachment::retire_panic_contained(incident);
                drop((delivery, badsig, command_data, return_message));
                let failure = task
                    .interp
                    .abort_selected_send(&request)
                    .err()
                    .unwrap_or(Failure::Publication);
                return RunningResidentSendSettlement::Fatal(failure);
            }
            if let Some(delivery) = delivery {
                match dreamvm_process::commit_prepared_resident_port_exit(
                    &mut self.context,
                    delivery,
                ) {
                    Ok(commit) if commit.must_drain_self() => {
                        self.context.residents.request_self_signal_drain();
                    }
                    Ok(_) => {}
                    Err(incident) => retain_first_panic(
                        Err(incident),
                        &mut containment.terminal.holder_drop_panic,
                    ),
                }
            }
            for source in [command_data, return_message].into_iter().flatten() {
                retain_first_panic(
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(source))),
                    &mut containment.terminal.holder_drop_panic,
                );
            }
            retain_first_panic(
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(badsig))),
                &mut containment.terminal.holder_drop_panic,
            );
            return self.finish_selected_beam_send_after_publication(
                task,
                heap_scope,
                request,
                normal_result,
                containment,
            );
        }

        match operation {
            dreamvm_port::ResidentPortBang::Command { connected: _ } => {
                let Some(command_data) = command_data else {
                    drop((ordinary, seq_trace, return_message));
                    let failure = task
                        .interp
                        .abort_selected_send(&request)
                        .err()
                        .unwrap_or(Failure::Detach);
                    return RunningResidentSendSettlement::Fatal(failure);
                };
                let data = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    dreamvm_port::decode_owned_port_iodata(command_data)
                })) {
                    Ok(Ok(data)) => data,
                    Ok(Err(_)) => {
                        drop((ordinary, seq_trace, return_message));
                        let failure = task
                            .interp
                            .abort_selected_send(&request)
                            .err()
                            .unwrap_or(Failure::Detach);
                        return RunningResidentSendSettlement::Fatal(failure);
                    }
                    Err(incident) => {
                        crate::host_attachment::retire_panic_contained(incident);
                        drop((ordinary, seq_trace, return_message));
                        let failure = task
                            .interp
                            .abort_selected_send(&request)
                            .err()
                            .unwrap_or(Failure::Detach);
                        return RunningResidentSendSettlement::Fatal(failure);
                    }
                };
                let mut containment =
                    match self.prepare_running_process_bif_postpublication_containment() {
                        Ok(containment) => containment,
                        Err(_) => {
                            drop((data, ordinary, seq_trace, return_message));
                            let failure = task
                                .interp
                                .abort_selected_send(&request)
                                .err()
                                .unwrap_or(Failure::Publication);
                            return RunningResidentSendSettlement::Fatal(failure);
                        }
                    };
                match port_table.prepare_ram_file_command(&port, &data) {
                    Ok(Some(prepared)) => {
                        if let Err(incident) = Self::commit_prepared_selected_send_traces_in(
                            &mut self.context,
                            ordinary,
                            seq_trace,
                        ) {
                            crate::host_attachment::retire_panic_contained(incident);
                            task.interp.retain_resident_code_mutation_retirement(
                                dreamvm_interp::ResidentCodeMutationRetirement::PortSources(
                                    prepared.into_retirement(),
                                ),
                            );
                            drop(return_message);
                            let failure = task
                                .interp
                                .abort_selected_send(&request)
                                .err()
                                .unwrap_or(Failure::Publication);
                            return RunningResidentSendSettlement::Fatal(failure);
                        }
                        let (_, sources) = prepared.commit();
                        task.interp.retain_resident_code_mutation_retirement(
                            dreamvm_interp::ResidentCodeMutationRetirement::PortSources(sources),
                        );
                        if let Some(source) = return_message {
                            retain_first_panic(
                                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                    drop(source)
                                })),
                                &mut containment.terminal.holder_drop_panic,
                            );
                        }
                        return self.finish_selected_beam_send_after_publication(
                            task,
                            heap_scope,
                            request,
                            normal_result,
                            containment,
                        );
                    }
                    Ok(None) => {}
                    Err(_) => {
                        drop((data, ordinary, seq_trace, return_message));
                        let failure = task
                            .interp
                            .abort_selected_send(&request)
                            .err()
                            .unwrap_or(Failure::Publication);
                        return RunningResidentSendSettlement::Fatal(failure);
                    }
                }
                if let Ok(Some(deliveries)) = port_table.classic_datagram_delivery_route(&port) {
                    let runtime = match tokio::runtime::Handle::try_current() {
                        Ok(runtime) => runtime,
                        Err(_) => {
                            task.pending_resident_materialization.set(Some(
                                crate::task::PendingResidentMaterialization::Send(
                                    PendingResidentSend::Prepared {
                                        admission: None,
                                        completion: PendingResidentSendCompletion::Beam(request),
                                        ordinary,
                                        seq_trace,
                                        payload: PendingResidentSendPayload::Port {
                                            port,
                                            home,
                                            operation,
                                            policy,
                                            command_data: None,
                                            return_message,
                                        },
                                    },
                                ),
                            ));
                            return RunningResidentSendSettlement::Fatal(Failure::Publication);
                        }
                    };
                    let preparation =
                        match port_table.prepare_classic_datagram_command_owned(&port, data) {
                            Ok(command) => {
                                Ok(crate::classic_datagram::ClassicDatagramPreparation::new(
                                    command,
                                    port_table.identity_domain().clone(),
                                ))
                            }
                            Err((_failure, original_data)) => Err(original_data),
                        };
                    return RunningResidentSendSettlement::Retry(
                        PendingResidentSend::ClassicDatagram(
                            crate::classic_datagram::PendingResidentClassicDatagramSend {
                                request: Some(request),
                                ordinary,
                                seq_trace,
                                return_message,
                                preparation: Some(preparation),
                                home: self
                                    .classic_datagram_home()
                                    .expect("original BEAM scope captures its Port home")
                                    .clone(),
                                runtime,
                                deliveries,
                                port,
                                prepared_callback: None,
                                published: None,
                            },
                        ),
                    );
                }
                let preparation = port_table.prepare_port_command_owned(
                    &port,
                    data,
                    dreamvm_port::ResidentPortCommandPolicy {
                        force: false,
                        nosuspend: policy.nosuspend,
                    },
                );
                match preparation {
                    Ok(dreamvm_port::SelectedPortCommandPreparation::Busy) => {
                        let terms = dreamvm_process::ProcessTermContext::new(heap_scope);
                        let nosuspend = match task.interp.prepare_selected_send_atom_completion(
                            &request,
                            &terms,
                            self.context.state.atom_table(),
                            "nosuspend",
                        ) {
                            Ok(word) => word,
                            Err(failure) => {
                                drop((ordinary, seq_trace, return_message));
                                return RunningResidentSendSettlement::Fatal(failure);
                            }
                        };
                        if let Err(incident) =
                            self.commit_prepared_selected_send_traces(ordinary, seq_trace)
                        {
                            crate::host_attachment::retire_panic_contained(incident);
                            drop(return_message);
                            let failure = task
                                .interp
                                .abort_selected_send(&request)
                                .err()
                                .unwrap_or(Failure::Publication);
                            return RunningResidentSendSettlement::Fatal(failure);
                        }
                        drop(return_message);
                        // Busy is a refused send, despite its ordinary return.
                        task.interp.complete_selected_send(request, nosuspend);
                        self.finish_selected_beam_send_postpublication(
                            task,
                            heap_scope,
                            containment,
                        )
                    }
                    Ok(dreamvm_port::SelectedPortCommandPreparation::Tracer(prepared)) => {
                        if let Err(incident) =
                            self.commit_prepared_selected_send_traces(ordinary, seq_trace)
                        {
                            crate::host_attachment::retire_panic_contained(incident);
                            task.interp.retain_resident_code_mutation_retirement(
                                dreamvm_interp::ResidentCodeMutationRetirement::PortSources(
                                    prepared.into_retirement(),
                                ),
                            );
                            drop(return_message);
                            let failure = task
                                .interp
                                .abort_selected_send(&request)
                                .err()
                                .unwrap_or(Failure::Publication);
                            return RunningResidentSendSettlement::Fatal(failure);
                        }
                        let (profiled, sources) = prepared.commit(port_table);
                        task.interp.retain_resident_code_mutation_retirement(
                            dreamvm_interp::ResidentCodeMutationRetirement::PortSources(sources),
                        );
                        if let Some(source) = return_message {
                            retain_first_panic(
                                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                    drop(source)
                                })),
                                &mut containment.terminal.holder_drop_panic,
                            );
                        }
                        let settlement = self.finish_selected_beam_send_after_publication(
                            task,
                            heap_scope,
                            request,
                            normal_result,
                            containment,
                        );
                        match settlement {
                            RunningResidentSendSettlement::Installed(
                                crate::task::PendingResidentSendOutcome::BeamContinue,
                            ) if profiled => RunningResidentSendSettlement::Installed(
                                crate::task::PendingResidentSendOutcome::BeamYield,
                            ),
                            other => other,
                        }
                    }
                    Ok(dreamvm_port::SelectedPortCommandPreparation::Prepared(mut prepared)) => {
                        let return_value = match return_message {
                            Some(message) => dreamvm_port::SelectedPortWriteReturn::Owned(message),
                            None => dreamvm_port::SelectedPortWriteReturn::Atom(
                                erly_symbols::Atom::known("ok"),
                            ),
                        };
                        let future = prepared.take_return_trap(return_value);
                        if !self.install_pending_trap(&task.pid, future) {
                            task.interp.retain_resident_code_mutation_retirement(
                                dreamvm_interp::ResidentCodeMutationRetirement::PortSources(
                                    prepared.into_retirement(),
                                ),
                            );
                            drop((ordinary, seq_trace));
                            let failure = task
                                .interp
                                .abort_selected_send(&request)
                                .err()
                                .unwrap_or(Failure::Publication);
                            return RunningResidentSendSettlement::Fatal(failure);
                        }
                        self.process_mut()
                            .push_saved_call(dreamvm_process::SavedCallEvent::Send);
                        task.interp.complete_selected_send_trap(request);
                        if let Err(incident) = Self::commit_prepared_selected_send_traces_in(
                            &mut self.context,
                            ordinary,
                            seq_trace,
                        ) {
                            retain_first_panic(
                                Err(incident),
                                &mut containment.terminal.holder_drop_panic,
                            );
                            task.interp.retain_resident_code_mutation_retirement(
                                dreamvm_interp::ResidentCodeMutationRetirement::PortSources(
                                    prepared.into_retirement(),
                                ),
                            );

                            let completion = crate::run_loop::PendingActiveBeamCompletion::new(
                                self.process().pid.clone(),
                                OwnedTerm::portable_small(0)
                                    .expect("zero belongs to the portable small domain"),
                                crate::run_loop::PostBeamSlotEffect::None,
                            );
                            self.contain_running_process_bif_postpublication(
                                task,
                                heap_scope,
                                containment,
                                completion,
                            );
                            return RunningResidentSendSettlement::Installed(
                                crate::task::PendingResidentSendOutcome::BeamYield,
                            );
                        }
                        let sources = prepared.commit();
                        task.interp.retain_resident_code_mutation_retirement(
                            dreamvm_interp::ResidentCodeMutationRetirement::PortSources(sources),
                        );
                        drop(containment);
                        RunningResidentSendSettlement::Installed(
                            crate::task::PendingResidentSendOutcome::BeamYield,
                        )
                    }
                    Err(_) => {
                        drop((ordinary, seq_trace, return_message));
                        let failure = task
                            .interp
                            .abort_selected_send(&request)
                            .err()
                            .unwrap_or(Failure::Publication);
                        RunningResidentSendSettlement::Fatal(failure)
                    }
                }
            }
            dreamvm_port::ResidentPortBang::Close { connected } => {
                let prepared = match port_table.prepare_port_bang_close(&port, &connected) {
                    Ok(Some(prepared)) => prepared,
                    Ok(None) => {
                        drop((command_data, return_message));
                        let containment = match self
                            .prepare_running_process_bif_postpublication_containment()
                        {
                            Ok(containment) => containment,
                            Err(_) => {
                                return RunningResidentSendSettlement::Fatal(Failure::Publication);
                            }
                        };
                        if let Err(incident) =
                            self.commit_prepared_selected_send_traces(ordinary, seq_trace)
                        {
                            crate::host_attachment::retire_panic_contained(incident);
                            let failure = task
                                .interp
                                .abort_selected_send(&request)
                                .err()
                                .unwrap_or(Failure::Publication);
                            return RunningResidentSendSettlement::Fatal(failure);
                        }
                        return self.finish_selected_beam_send_after_publication(
                            task,
                            heap_scope,
                            request,
                            normal_result,
                            containment,
                        );
                    }
                    Err(_) => {
                        drop((ordinary, seq_trace, command_data, return_message));
                        let failure = task
                            .interp
                            .abort_selected_send(&request)
                            .err()
                            .unwrap_or(Failure::Publication);
                        return RunningResidentSendSettlement::Fatal(failure);
                    }
                };
                let mut containment =
                    match self.prepare_running_process_bif_postpublication_containment() {
                        Ok(containment) => containment,
                        Err(_) => {
                            drop((prepared, ordinary, seq_trace, command_data, return_message));
                            let failure = task
                                .interp
                                .abort_selected_send(&request)
                                .err()
                                .unwrap_or(Failure::Publication);
                            return RunningResidentSendSettlement::Fatal(failure);
                        }
                    };
                if let Err(incident) =
                    self.commit_prepared_selected_send_traces(ordinary, seq_trace)
                {
                    crate::host_attachment::retire_panic_contained(incident);
                    drop((prepared, command_data, return_message));
                    let failure = task
                        .interp
                        .abort_selected_send(&request)
                        .err()
                        .unwrap_or(Failure::Publication);
                    return RunningResidentSendSettlement::Fatal(failure);
                }
                let normal = OwnedTerm::portable_atom(erly_symbols::Atom::known("normal"));
                let (closed, profiled) = prepared.commit(&normal);
                let _ = self.services.unregister_port(&port);
                let (_closed_port, _owner, port_data) = closed.into_parts();
                if port_data.is_some() {
                    task.interp.retain_resident_code_mutation_retirement(
                        dreamvm_interp::ResidentCodeMutationRetirement::PortSources(port_data),
                    );
                }
                for source in [command_data, return_message].into_iter().flatten() {
                    retain_first_panic(
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(source))),
                        &mut containment.terminal.holder_drop_panic,
                    );
                }
                retain_first_panic(
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(normal))),
                    &mut containment.terminal.holder_drop_panic,
                );
                let settlement = self.finish_selected_beam_send_after_publication(
                    task,
                    heap_scope,
                    request,
                    normal_result,
                    containment,
                );
                match settlement {
                    RunningResidentSendSettlement::Installed(
                        crate::task::PendingResidentSendOutcome::BeamContinue,
                    ) if profiled => RunningResidentSendSettlement::Installed(
                        crate::task::PendingResidentSendOutcome::BeamYield,
                    ),
                    other => other,
                }
            }
            dreamvm_port::ResidentPortBang::Connect {
                connected,
                new_owner,
            } => {
                let prepared = match port_table.prepare_port_bang_connect(
                    &port,
                    &connected,
                    new_owner.clone(),
                ) {
                    Ok(Some(prepared)) => Some(prepared),
                    Ok(None) => None,
                    Err(_) => {
                        drop((ordinary, seq_trace, command_data, return_message));
                        let failure = task
                            .interp
                            .abort_selected_send(&request)
                            .err()
                            .unwrap_or(Failure::Publication);
                        return RunningResidentSendSettlement::Fatal(failure);
                    }
                };
                let target_runtime = if prepared
                    .as_ref()
                    .is_some_and(|prepared| prepared.requires_target_service())
                {
                    match tokio::runtime::Handle::try_current() {
                        Ok(runtime) => Some(runtime),
                        Err(_) => {
                            drop(prepared);
                            return RunningResidentSendSettlement::Retry(
                                PendingResidentSend::Prepared {
                                    admission: None,
                                    completion: PendingResidentSendCompletion::Beam(request),
                                    ordinary,
                                    seq_trace,
                                    payload: PendingResidentSendPayload::Port {
                                        port,
                                        home,
                                        operation: dreamvm_port::ResidentPortBang::Connect {
                                            connected,
                                            new_owner,
                                        },
                                        policy,
                                        command_data,
                                        return_message,
                                    },
                                },
                            );
                        }
                    }
                } else {
                    None
                };
                let mut containment =
                    match self.prepare_running_process_bif_postpublication_containment() {
                        Ok(containment) => containment,
                        Err(_) => {
                            drop((prepared, ordinary, seq_trace, command_data, return_message));
                            let failure = task
                                .interp
                                .abort_selected_send(&request)
                                .err()
                                .unwrap_or(Failure::Publication);
                            return RunningResidentSendSettlement::Fatal(failure);
                        }
                    };
                if let Err(incident) =
                    self.commit_prepared_selected_send_traces(ordinary, seq_trace)
                {
                    crate::host_attachment::retire_panic_contained(incident);
                    drop((prepared, command_data, return_message));
                    let failure = task
                        .interp
                        .abort_selected_send(&request)
                        .err()
                        .unwrap_or(Failure::Publication);
                    return RunningResidentSendSettlement::Fatal(failure);
                }
                if let Some(runtime) = target_runtime {
                    let resume_ip = task.interp.ip;
                    return RunningResidentSendSettlement::PrimitivePortConnect(
                        crate::primitive_port_connect::PendingResidentPrimitivePortConnect::new(
                            crate::primitive_port_connect::PrimitiveConnectCall::Bang {
                                request: Some(request),
                                containment: Some(containment),
                                sources: [command_data, return_message],
                            },
                            prepared.expect("same prepared classic bang connect"),
                            resume_ip,
                            runtime,
                        ),
                    );
                }
                let profiled = match prepared {
                    Some(prepared) => match prepared.commit(port_table) {
                        Ok(profiled) => profiled,
                        Err(prepared) => {
                            // Bang returns its message even when the port no
                            // longer accepts this owner signal. No Connected
                            // acknowledgement or link effect is published.
                            drop(prepared);
                            false
                        }
                    },
                    None => false,
                };
                for source in [command_data, return_message].into_iter().flatten() {
                    retain_first_panic(
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(source))),
                        &mut containment.terminal.holder_drop_panic,
                    );
                }
                let settlement = self.finish_selected_beam_send_after_publication(
                    task,
                    heap_scope,
                    request,
                    normal_result,
                    containment,
                );
                match settlement {
                    RunningResidentSendSettlement::Installed(
                        crate::task::PendingResidentSendOutcome::BeamContinue,
                    ) if profiled => RunningResidentSendSettlement::Installed(
                        crate::task::PendingResidentSendOutcome::BeamYield,
                    ),
                    other => other,
                }
            }
            dreamvm_port::ResidentPortBang::BadSignal => {
                unreachable!("a bad port signal is selected by the owner-mismatch terminal")
            }
        }
    }

    fn begin_request_send_publication(
        task: &mut crate::Task,
        completion: &crate::task::PendingResidentSendCompletion,
    ) -> bool {
        match completion {
            crate::task::PendingResidentSendCompletion::NativeRequest { reference, .. } => task
                .pending_process_requests
                .as_mut()
                .expect("the original request group precedes its send")[0]
                .begin_send_publication(reference),
            _ => true,
        }
    }

    // Rebuild the actual paid sources under the original selected holder.
    // The delivery keeps its route and monitor prefix while its roles are
    // withdrawn. Pending retains the session; allocation refusal recovers
    // original roles and retires the failed traversal before restarting.
    #[allow(
        clippy::too_many_arguments,
        reason = "the source, trace and rooted caller remain distinct loans of one transaction "
    )]
    fn advance_selected_owned_send_preparation(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        request: &dreamvm_interp::SelectedSendRequest,
        delivery: &mut dreamvm_process::PreparedResidentSignalDelivery,
        observation: &mut Vec<dreamvm_gc::ProcessSelectedSendCopyObservation>,
        seq_trace: &mut Option<crate::task::PendingResidentSeqTraceSend>,
        stale_token: bool,
    ) -> Result<bool, dreamvm_gc::ProcessOwnedTermCohortDetachFailure> {
        use dreamvm_gc::{
            ProcessOwnedTermCohortDetachFailure as Failure, ProcessOwnedTermCohortDetachProgress,
        };
        use dreamvm_term::SelectedSendCopyRole;

        let lease = self.context.state.term_domain_lease();
        if !task
            .interp
            .selected_owned_send_preparation_installed(request)
            .expect("the selected send retains its preparation seat")
        {
            let has_token = delivery.selected_send_has_token();
            let mut purposes = Vec::new();
            purposes
                .try_reserve_exact(1 + usize::from(has_token && !stale_token))
                .map_err(|_| Failure::Scratch)?;
            purposes.push(SelectedSendCopyRole::PayloadLitopt);
            if has_token && !stale_token {
                purposes.push(SelectedSendCopyRole::Ordinary);
            }
            let mut retired_label = Vec::new();
            if stale_token {
                retired_label
                    .try_reserve_exact(1)
                    .map_err(|_| Failure::Scratch)?;
            }
            let mut roles = delivery.take_selected_send_roles();
            let label = stale_token.then(|| roles.pop().expect("a stale token retains its label"));
            let mut preparation = match heap_scope
                .start_selected_owned_send_preparation(lease, &mut roles, purposes)
            {
                Ok(preparation) => preparation,
                Err(error) => {
                    if let Some(label) = label {
                        roles.push(label);
                    }
                    delivery.restore_selected_send_roles(roles);
                    return Err(error);
                }
            };
            preparation.retain_previous_observation(
                observation
                    .pop()
                    .expect("the original observation remains selected"),
            );
            task.interp
                .install_selected_owned_send_preparation(request, preparation)
                .expect("the original selected holder remains installed");
            if let Some(label) = label {
                delivery.reset_selected_send_token();
                let _ = task
                    .interp
                    .take_selected_send_deferred_token(request)
                    .expect("the stale selected token remains rooted");
                retired_label
                    .push(dreamvm_process::ResidentOwnedSendPayload::from_owned_message(label));
                task.interp.retain_resident_code_mutation_retirement(
                    dreamvm_interp::ResidentCodeMutationRetirement::SendPayload(retired_label),
                );
                if let Some(event) = seq_trace.take() {
                    let crate::task::PendingResidentSeqTraceSend::Ready(event) = event else {
                        unreachable!("the sequential event is prepared before lookup");
                    };
                    let mut retirement = task.interp.take_selected_send_retirement(request);
                    retirement.push((event, Vec::new()));
                    task.interp.retain_resident_code_mutation_retirement(
                        dreamvm_interp::ResidentCodeMutationRetirement::SendDelivery(retirement),
                    );
                }
            }
            // Return to the postlease barrier before any second retirement.
            return Ok(false);
        }
        let budget = task.interp.resident_detach_work_allowance();
        let step = task
            .interp
            .with_selected_owned_send_preparation_mut(request, |preparation| {
                heap_scope.advance_selected_owned_send_preparation_with_budget(
                    lease,
                    preparation,
                    budget,
                )
            })
            .expect("the selected preparation remains installed");
        task.interp.charge_resident_detach_work(step.work_performed);
        match step.result {
            Ok(ProcessOwnedTermCohortDetachProgress::Pending) => return Ok(false),
            Ok(ProcessOwnedTermCohortDetachProgress::Ready) => {}
            Err(error) => {
                Self::recover_selected_owned_send_preparation(task, request, delivery, observation);
                return Err(error);
            }
        }
        let finish = task
            .interp
            .with_selected_owned_send_preparation_mut(request, |preparation| {
                heap_scope.finish_selected_owned_send_preparation(lease, preparation)
            })
            .expect("the selected preparation remains installed");
        task.interp
            .charge_resident_detach_work(finish.work_performed);
        let (roles, replacement) = match finish.result {
            Ok(output) => output,
            Err(error) => {
                Self::recover_selected_owned_send_preparation(task, request, delivery, observation);
                return Err(error);
            }
        };
        delivery.restore_selected_send_roles(roles);
        observation.push(replacement);
        task.interp.retire_selected_owned_send_preparation();
        Ok(true)
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "the exact native source, delivery and trace owners advance together"
    )]
    fn advance_taskful_native_send_reprice(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        request: dreamvm_process::ResidentSendSourceDetachRequest,
        delivery: &mut dreamvm_process::PreparedResidentSignalDelivery,
        observation: &mut Vec<dreamvm_gc::ProcessSelectedSendCopyObservation>,
        seq_trace: &mut Option<crate::task::PendingResidentSeqTraceSend>,
        stale_token: bool,
    ) -> Result<bool, dreamvm_gc::ProcessOwnedTermCohortDetachFailure> {
        use dreamvm_gc::{
            ProcessOwnedTermCohortDetachFailure as Failure, ProcessOwnedTermCohortDetachProgress,
        };
        use dreamvm_term::SelectedSendCopyRole;
        let lease = self.context.state.term_domain_lease();
        let ResidentAccess::Current(resident) = &mut self.context.residents else {
            unreachable!("taskful send retains the running resident");
        };
        let installed = resident
            .process_mut()
            .with_resident_send_source_detach_mut(request, |session| {
                session.native_owned_preparation_mut().is_some()
            })
            .expect("native source remains installed");
        if !installed {
            let has_token = delivery.selected_send_has_token();
            let mut purposes = Vec::new();
            purposes
                .try_reserve_exact(1 + usize::from(has_token && !stale_token))
                .map_err(|_| Failure::Scratch)?;
            purposes.push(SelectedSendCopyRole::PayloadLitopt);
            if has_token && !stale_token {
                purposes.push(SelectedSendCopyRole::Ordinary);
            }
            let mut retired_label = Vec::new();
            let mut retired_event = Vec::new();
            if stale_token {
                retired_label
                    .try_reserve_exact(1)
                    .map_err(|_| Failure::Scratch)?;
                retired_event
                    .try_reserve_exact(1)
                    .map_err(|_| Failure::Scratch)?;
            }
            let mut roles = delivery.take_selected_send_roles();
            let label = stale_token.then(|| roles.pop().expect("stale token retains its label"));
            let mut child = match heap_scope
                .start_selected_owned_send_preparation(lease, &mut roles, purposes)
            {
                Ok(child) => child,
                Err(error) => {
                    if let Some(label) = label {
                        roles.push(label);
                    }
                    delivery.restore_selected_send_roles(roles);
                    return Err(error);
                }
            };
            child.retain_previous_observation(
                observation
                    .pop()
                    .expect("native send retains its observation"),
            );
            resident
                .process_mut()
                .with_resident_send_source_detach_mut(request, |session| {
                    session.install_native_owned_preparation(child)
                })
                .expect("native source remains installed");
            if let Some(label) = label {
                delivery.reset_selected_send_token();
                retired_label
                    .push(dreamvm_process::ResidentOwnedSendPayload::from_owned_message(label));
                task.interp.retain_resident_code_mutation_retirement(
                    dreamvm_interp::ResidentCodeMutationRetirement::SendPayload(retired_label),
                );
                if let Some(event) = seq_trace.take() {
                    let crate::task::PendingResidentSeqTraceSend::Ready(event) = event else {
                        unreachable!()
                    };
                    retired_event.push((event, Vec::new()));
                    task.interp.retain_resident_code_mutation_retirement(
                        dreamvm_interp::ResidentCodeMutationRetirement::SendDelivery(retired_event),
                    );
                }
            }
            return Ok(false);
        }
        let budget = task.interp.resident_detach_work_allowance();
        let step = resident
            .process_mut()
            .with_resident_send_source_detach_mut(request, |session| {
                heap_scope.advance_selected_owned_send_preparation_with_budget(
                    lease,
                    session
                        .native_owned_preparation_mut()
                        .expect("native paid child remains installed"),
                    budget,
                )
            })
            .expect("native source remains installed");
        task.interp.charge_resident_detach_work(step.work_performed);
        let result = match step.result {
            Ok(ProcessOwnedTermCohortDetachProgress::Pending) => return Ok(false),
            Ok(ProcessOwnedTermCohortDetachProgress::Ready) => {
                let finish = resident
                    .process_mut()
                    .with_resident_send_source_detach_mut(request, |session| {
                        heap_scope.finish_selected_owned_send_preparation(
                            lease,
                            session
                                .native_owned_preparation_mut()
                                .expect("native paid child remains installed"),
                        )
                    })
                    .expect("native source remains installed");
                task.interp
                    .charge_resident_detach_work(finish.work_performed);
                finish.result
            }
            Err(error) => Err(error),
        };
        let child = resident
            .process_mut()
            .with_resident_send_source_detach_mut(request, |session| {
                session.take_native_owned_preparation()
            })
            .expect("native source remains installed")
            .expect("native child remains installed");
        match result {
            Ok((roles, replacement)) => {
                delivery.restore_selected_send_roles(roles);
                observation.push(replacement);
                task.interp.retain_resident_code_mutation_retirement(
                    dreamvm_interp::ResidentCodeMutationRetirement::DetachCancellation(
                        child.into_cancellation(),
                    ),
                );
                Ok(true)
            }
            Err(error) => {
                let (roles, previous, cancellation) = child.into_retry();
                delivery.restore_selected_send_roles(roles);
                observation.push(previous.expect("reprice retains the original observation"));
                task.interp.retain_resident_code_mutation_retirement(
                    dreamvm_interp::ResidentCodeMutationRetirement::DetachCancellation(
                        cancellation,
                    ),
                );
                Err(error)
            }
        }
    }

    fn recover_selected_owned_send_preparation(
        task: &mut crate::Task,
        request: &dreamvm_interp::SelectedSendRequest,
        delivery: &mut dreamvm_process::PreparedResidentSignalDelivery,
        observation: &mut Vec<dreamvm_gc::ProcessSelectedSendCopyObservation>,
    ) {
        let preparation = task
            .interp
            .take_selected_owned_send_preparation(request)
            .expect("the failed selected preparation remains installed");
        let (roles, previous, cancellation) = preparation.into_retry();
        delivery.restore_selected_send_roles(roles);
        observation.push(previous.expect("the selected preparation retains its old observation"));
        task.interp.retain_resident_code_mutation_retirement(
            dreamvm_interp::ResidentCodeMutationRetirement::DetachCancellation(cancellation),
        );
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "publication consumes its exact completion, trace owners and payload in one terminal"
    )]
    fn finish_prepared_selected_send(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        port_table: &mut dreamvm_port::PortTable,
        mut admission: Option<PreparedSelectedSendAdmission>,
        mut completion: crate::task::PendingResidentSendCompletion,
        mut ordinary: crate::task::PreparedResidentSendTraces,
        mut seq_trace: Option<crate::task::PendingResidentSeqTraceSend>,
        mut payload: crate::task::PendingResidentSendPayload,
    ) -> RunningResidentSendSettlement {
        use crate::task::PendingResidentSendPayload;
        use dreamvm_interp::SelectedSendFailure as Failure;

        if matches!(
            &completion,
            crate::task::PendingResidentSendCompletion::NativeRequest { .. }
        ) && let PendingResidentSendPayload::Ready(delivery, _) = &mut payload
            && (delivery.prepare_owner_local_message_storage().is_err()
                || self
                    .context
                    .prepare_message_pending_monitor(delivery)
                    .is_err())
        {
            return RunningResidentSendSettlement::Retry(
                crate::task::PendingResidentSend::Prepared {
                    admission,
                    completion,
                    ordinary,
                    seq_trace,
                    payload,
                },
            );
        }

        match self.vm_registries {
            Some(_) => (),
            None => {
                if let Some(request) = completion.native_source_detach() {
                    if self
                        .retire_unpublished_taskful_native_source(task, request)
                        .is_err()
                    {
                        return RunningResidentSendSettlement::Retry(
                            crate::task::PendingResidentSend::Prepared {
                                admission,
                                completion,
                                ordinary,
                                seq_trace,
                                payload,
                            },
                        );
                    }
                    completion.take_native_source_detach();
                }
                let failure = self.abort_selected_send_completion(
                    task,
                    &mut completion,
                    Failure::ProgramGeneration,
                );
                task.pending_resident_materialization.set(Some(
                    crate::task::PendingResidentMaterialization::Send(
                        crate::task::PendingResidentSend::Prepared {
                            admission,
                            completion,
                            ordinary,
                            seq_trace,
                            payload,
                        },
                    ),
                ));
                return RunningResidentSendSettlement::Fatal(failure);
            }
        };

        if let crate::task::PendingResidentSendCompletion::Beam(request) = &completion
            && let Err(failure) = task.interp.validate_selected_send_completion(request)
        {
            let failure = self.abort_selected_send_completion(task, &mut completion, failure);
            task.pending_resident_materialization.set(Some(
                crate::task::PendingResidentMaterialization::Send(
                    crate::task::PendingResidentSend::Prepared {
                        admission,
                        completion,
                        ordinary,
                        seq_trace,
                        payload,
                    },
                ),
            ));
            return RunningResidentSendSettlement::Fatal(failure);
        }
        if let crate::task::PendingResidentSendCompletion::RuntimeDebugger(request) = &completion
            && let Err(failure) = task.interp.runtime_debugger_send_target(request)
        {
            let failure = self.abort_selected_send_completion(task, &mut completion, failure);
            task.pending_resident_materialization.set(Some(
                crate::task::PendingResidentMaterialization::Send(
                    crate::task::PendingResidentSend::Prepared {
                        admission,
                        completion,
                        ordinary,
                        seq_trace,
                        payload,
                    },
                ),
            ));
            return RunningResidentSendSettlement::Fatal(failure);
        }
        let beam_completion = match &completion {
            crate::task::PendingResidentSendCompletion::Beam(request) => {
                let terms = dreamvm_process::ProcessTermContext::new(heap_scope);
                match task.interp.prepare_selected_send_completion(
                    request,
                    &terms,
                    self.context.state.atom_table(),
                ) {
                    Ok(result) => Some(result),
                    Err(failure) => {
                        let failure =
                            self.abort_selected_send_completion(task, &mut completion, failure);
                        task.pending_resident_materialization.set(Some(
                            crate::task::PendingResidentMaterialization::Send(
                                crate::task::PendingResidentSend::Prepared {
                                    admission,
                                    completion,
                                    ordinary,
                                    seq_trace,
                                    payload,
                                },
                            ),
                        ));
                        return RunningResidentSendSettlement::Fatal(failure);
                    }
                }
            }
            _ => None,
        };
        let debugger_completion = match &completion {
            crate::task::PendingResidentSendCompletion::RuntimeDebugger(request) => {
                let terms = dreamvm_process::ProcessTermContext::new(heap_scope);
                match task.interp.prepare_runtime_debugger_send_completion(
                    request,
                    true,
                    &terms,
                    self.context.state.atom_table(),
                ) {
                    Ok(result) => Some(result),
                    Err(failure) => {
                        let failure =
                            self.abort_selected_send_completion(task, &mut completion, failure);
                        task.pending_resident_materialization.set(Some(
                            crate::task::PendingResidentMaterialization::Send(
                                crate::task::PendingResidentSend::Prepared {
                                    admission,
                                    completion,
                                    ordinary,
                                    seq_trace,
                                    payload,
                                },
                            ),
                        ));
                        return RunningResidentSendSettlement::Fatal(failure);
                    }
                }
            }
            _ => None,
        };
        let payload = match payload {
            PendingResidentSendPayload::Port {
                port,
                home,
                operation,
                policy,
                command_data,
                return_message,
            } => {
                let crate::task::PendingResidentSendCompletion::Beam(request) = completion else {
                    drop((command_data, return_message, ordinary, seq_trace));
                    return RunningResidentSendSettlement::Fatal(Failure::StaleRequest);
                };
                return self.finish_prepared_selected_port_send(
                    task,
                    heap_scope,
                    port_table,
                    request,
                    ordinary,
                    seq_trace,
                    port,
                    home,
                    operation,
                    policy,
                    command_data,
                    return_message,
                    beam_completion.expect("one selected port send retains its BEAM result"),
                );
            }
            payload => payload,
        };
        use crate::task::PendingResidentOrdinarySendTrace as Trace;
        let needs_callback_loan = ordinary.iter().any(|entry| {
            matches!(
                entry,
                Trace::PreparedModuleEvent(_) | Trace::CallbackReady(_)
            )
        });
        let mut local_containment = None;
        if admission.is_none() {
            let containment = match self.prepare_running_process_bif_postpublication_containment() {
                Ok(containment) => containment,
                Err(_) => {
                    return RunningResidentSendSettlement::Retry(
                        crate::task::PendingResidentSend::Prepared {
                            admission,
                            completion,
                            ordinary,
                            seq_trace,
                            payload,
                        },
                    );
                }
            };
            if needs_callback_loan
                || completion.native_source_detach().is_some()
                || matches!(payload, PendingResidentSendPayload::ChannelAlias { .. })
                || (seq_trace.is_some()
                    && matches!(
                        (&completion, &payload),
                        (
                            crate::task::PendingResidentSendCompletion::Beam(_),
                            PendingResidentSendPayload::Ready(..)
                                | PendingResidentSendPayload::SelfReady(..)
                        )
                    ))
            {
                match PreparedSelectedSendAdmission::try_new(containment) {
                    Ok(prepared) => admission = Some(prepared),
                    Err(containment) => {
                        drop(containment);
                        return RunningResidentSendSettlement::Retry(
                            crate::task::PendingResidentSend::Prepared {
                                admission,
                                completion,
                                ordinary,
                                seq_trace,
                                payload,
                            },
                        );
                    }
                }
            } else {
                local_containment = Some(containment);
            }
        }
        if completion.native_source_detach().is_some()
            && admission
                .as_mut()
                .expect("taskful native send retains its admission")
                .reserve_native_source_retirement()
                .is_err()
        {
            return RunningResidentSendSettlement::Retry(
                crate::task::PendingResidentSend::Prepared {
                    admission,
                    completion,
                    ordinary,
                    seq_trace,
                    payload,
                },
            );
        }
        if !admission
            .as_ref()
            .is_some_and(|prepared| prepared.native_prepublication_complete)
        {
            match self.commit_selected_native_fiber_send_prepublication(task, &mut completion) {
                SelectedNativeFiberPrepublication::Continue => {
                    if let Some(prepared) = admission.as_mut() {
                        prepared.native_prepublication_complete = true;
                    }
                }
                SelectedNativeFiberPrepublication::Retry => {
                    return RunningResidentSendSettlement::Retry(
                        crate::task::PendingResidentSend::Prepared {
                            admission,
                            completion,
                            ordinary,
                            seq_trace,
                            payload,
                        },
                    );
                }
                SelectedNativeFiberPrepublication::Fatal(failure) => {
                    if let Some(request) = completion.native_source_detach() {
                        self.retire_admitted_taskful_native_source(
                            task,
                            request,
                            admission
                                .as_mut()
                                .expect("native retirement is preadmitted"),
                            &mut completion,
                        );
                    }
                    let failure =
                        self.abort_selected_send_completion(task, &mut completion, failure);
                    task.pending_resident_materialization.set(Some(
                        crate::task::PendingResidentMaterialization::Send(
                            crate::task::PendingResidentSend::Prepared {
                                admission,
                                completion,
                                ordinary,
                                seq_trace,
                                payload,
                            },
                        ),
                    ));
                    return RunningResidentSendSettlement::Fatal(failure);
                }
            }
        }
        if needs_callback_loan {
            if ordinary
                .iter()
                .take_while(|entry| {
                    !matches!(
                        entry,
                        Trace::RoutedPort(_)
                            | Trace::PreparedModuleEvent(_)
                            | Trace::CallbackReady(_)
                    )
                })
                .any(|entry| matches!(entry, Trace::Ready(_)))
                && !Self::begin_request_send_publication(task, &completion)
            {
                return RunningResidentSendSettlement::Retry(
                    crate::task::PendingResidentSend::Prepared {
                        admission,
                        completion,
                        ordinary,
                        seq_trace,
                        payload,
                    },
                );
            }
            if let Err(incident) =
                Self::commit_selected_send_prefix_before_callback(&mut self.context, &mut ordinary)
            {
                task.interp.retain_resident_code_mutation_retirement(
                    dreamvm_interp::ResidentCodeMutationRetirement::Incident(incident),
                );
                if let Some(request) = completion.native_source_detach() {
                    self.retire_admitted_taskful_native_source(
                        task,
                        request,
                        admission
                            .as_mut()
                            .expect("native retirement is preadmitted"),
                        &mut completion,
                    );
                }
                let failure = self.abort_selected_send_completion(
                    task,
                    &mut completion,
                    Failure::Publication,
                );
                task.pending_resident_materialization.set(Some(
                    crate::task::PendingResidentMaterialization::Send(
                        crate::task::PendingResidentSend::Prepared {
                            admission,
                            completion,
                            ordinary,
                            seq_trace,
                            payload,
                        },
                    ),
                ));
                return RunningResidentSendSettlement::Fatal(failure);
            }
            return RunningResidentSendSettlement::Retry(
                crate::task::PendingResidentSend::Prepared {
                    admission,
                    completion,
                    ordinary,
                    seq_trace,
                    payload,
                },
            );
        }

        if let PendingResidentSendPayload::ChannelAlias {
            reservation,
            payload: source,
        } = payload
        {
            return RunningResidentSendSettlement::Retry(
                crate::task::PendingResidentSend::Prepared {
                    admission,
                    completion,
                    ordinary,
                    seq_trace,
                    payload: PendingResidentSendPayload::ChannelReplyReady {
                        reservation,
                        payload: source,
                    },
                },
            );
        }
        let mut retained_admission = admission.take();
        let mut postpublication_containment = retained_admission
            .as_mut()
            .map(PreparedSelectedSendAdmission::take_containment)
            .or(local_containment)
            .expect("the exact local or retained containment precedes publication");

        let mut payload = payload;
        if matches!(payload, PendingResidentSendPayload::DeadSource(_)) {
            let mut retired = Vec::new();
            if retired.try_reserve_exact(1).is_err() {
                return RunningResidentSendSettlement::Retry(
                    crate::task::PendingResidentSend::Prepared {
                        admission: PreparedSelectedSendAdmission::retain_for_retry(
                            retained_admission,
                            postpublication_containment,
                        ),
                        completion,
                        ordinary,
                        seq_trace,
                        payload,
                    },
                );
            }
            let PendingResidentSendPayload::DeadSource(source) =
                std::mem::replace(&mut payload, PendingResidentSendPayload::Dropped)
            else {
                unreachable!("the dead destination retains its source");
            };
            retired.push(source);
            task.interp.retain_resident_code_mutation_retirement(
                dreamvm_interp::ResidentCodeMutationRetirement::SendPayload(retired),
            );
        }
        let pending_monitor = if let PendingResidentSendPayload::Ready(delivery, _) = &mut payload {
            match self.context.prepare_message_pending_monitor(delivery) {
                Ok(reference) => reference,
                Err(()) => {
                    return RunningResidentSendSettlement::Retry(
                        crate::task::PendingResidentSend::Prepared {
                            admission: PreparedSelectedSendAdmission::retain_for_retry(
                                retained_admission,
                                postpublication_containment,
                            ),
                            completion,
                            ordinary,
                            seq_trace,
                            payload,
                        },
                    );
                }
            }
        } else {
            None
        };
        if !Self::begin_request_send_publication(task, &completion) {
            return RunningResidentSendSettlement::Retry(
                crate::task::PendingResidentSend::Prepared {
                    admission: PreparedSelectedSendAdmission::retain_for_retry(
                        retained_admission,
                        postpublication_containment,
                    ),
                    completion,
                    ordinary,
                    seq_trace,
                    payload,
                },
            );
        }
        let self_shared = match (&completion, &payload) {
            (
                crate::task::PendingResidentSendCompletion::Beam(request),
                PendingResidentSendPayload::Ready(delivery, _),
            ) => {
                delivery.destination_pid() == &self.process().pid
                    && !delivery.selected_send_has_token()
                    && !task
                        .interp
                        .selected_owned_send_preparation_installed(request)
                        .unwrap_or(true)
                    && task
                        .interp
                        .selected_send_deferred_token_current(request)
                        .ok()
                        .flatten()
                        .is_none()
                    && !task
                        .interp
                        .selected_send_copy_acceptance(request)
                        .ok()
                        .flatten()
                        .is_some_and(|(_, token)| token)
                    && !self.process().effective_message_queue_data_off_heap()
                    && task
                        .interp
                        .selected_send_is_unprioritized_self(request, &self.process().pid)
                        .unwrap_or(false)
            }
            (
                crate::task::PendingResidentSendCompletion::Beam(request),
                PendingResidentSendPayload::SelfReady(deliveries),
            ) => {
                deliveries.len() == 1
                    && deliveries[0].0.destination_pid() == &self.process().pid
                    && !deliveries[0].0.selected_send_has_token()
                    && !task
                        .interp
                        .selected_owned_send_preparation_installed(request)
                        .unwrap_or(true)
                    && task
                        .interp
                        .selected_send_deferred_token_current(request)
                        .ok()
                        .flatten()
                        .is_none()
                    && !task
                        .interp
                        .selected_send_copy_acceptance(request)
                        .ok()
                        .flatten()
                        .is_some_and(|(_, token)| token)
                    && !self.process().effective_message_queue_data_off_heap()
                    && task
                        .interp
                        .selected_send_is_unprioritized_self(request, &self.process().pid)
                        .unwrap_or(false)
            }
            _ => false,
        };
        // Reserve the exact unused delivery's postlease seat before any trace
        // or message publishes. Refusal keeps the source and admitted seat.
        let mut self_delivery_retirement =
            match std::mem::replace(&mut payload, PendingResidentSendPayload::Dropped) {
                PendingResidentSendPayload::SelfReady(deliveries) => deliveries,
                other => {
                    payload = other;
                    Vec::new()
                }
            };
        if self_shared && self_delivery_retirement.is_empty() {
            if self_delivery_retirement.try_reserve_exact(1).is_err() {
                return RunningResidentSendSettlement::Retry(
                    crate::task::PendingResidentSend::Prepared {
                        admission: PreparedSelectedSendAdmission::retain_for_retry(
                            retained_admission,
                            postpublication_containment,
                        ),
                        completion,
                        ordinary,
                        seq_trace,
                        payload,
                    },
                );
            }
            let PendingResidentSendPayload::Ready(delivery, copy_observation) =
                std::mem::replace(&mut payload, PendingResidentSendPayload::Dropped)
            else {
                unreachable!("self sharing retains the prepared delivery");
            };
            self_delivery_retirement.push((delivery, copy_observation));
        }
        if !self_shared && !self_delivery_retirement.is_empty() {
            let (delivery, observation) = self_delivery_retirement
                .pop()
                .expect("one prepared self delivery");
            payload = PendingResidentSendPayload::Ready(delivery, observation);
        }
        let local_target = match (&completion, &payload) {
            (
                crate::task::PendingResidentSendCompletion::Beam(_),
                PendingResidentSendPayload::Ready(delivery, _),
            ) => Some(delivery.destination_pid().clone()),
            (
                crate::task::PendingResidentSendCompletion::Beam(_),
                PendingResidentSendPayload::Dropped,
            ) if self_shared => Some(self_delivery_retirement[0].0.destination_pid().clone()),
            _ => None,
        };
        if let (Some(target), crate::task::PendingResidentSendCompletion::Beam(request)) =
            (&local_target, &completion)
        {
            if task
                .interp
                .reserve_selected_send_retirement(request)
                .is_err()
            {
                if self_shared {
                    payload = PendingResidentSendPayload::SelfReady(self_delivery_retirement);
                }

                return RunningResidentSendSettlement::Retry(
                    crate::task::PendingResidentSend::Prepared {
                        admission: PreparedSelectedSendAdmission::retain_for_retry(
                            retained_admission,
                            postpublication_containment,
                        ),
                        completion,
                        ordinary,
                        seq_trace,
                        payload,
                    },
                );
            }
            if let Err(incident) =
                self.commit_prepared_selected_send_traces(std::mem::take(&mut ordinary), None)
            {
                if self_shared {
                    task.interp.retain_resident_code_mutation_retirement(
                        dreamvm_interp::ResidentCodeMutationRetirement::SendDelivery(
                            self_delivery_retirement,
                        ),
                    );
                }
                crate::host_attachment::retire_panic_contained(incident);
                let failure = self.abort_selected_send_completion(
                    task,
                    &mut completion,
                    Failure::Publication,
                );
                return RunningResidentSendSettlement::Fatal(failure);
            }
            if task.interp.mark_selected_send_saved_call(request) {
                self.process_mut()
                    .push_saved_call(dreamvm_process::SavedCallEvent::Send);
            }
            if task
                .interp
                .selected_send_copy_acceptance(request)
                .expect("selected lookup state")
                .is_none()
            {
                let receipt = match self
                    .context
                    .state
                    .pid_directory_handle()
                    .prepare_send_copy_acceptance(target)
                {
                    Ok(Some(receipt)) => receipt,
                    Ok(None) => {
                        let mut retirement = task.interp.take_selected_send_retirement(request);
                        if self_shared {
                            retirement.extend(self_delivery_retirement);
                        } else {
                            let PendingResidentSendPayload::Ready(delivery, observation) = payload
                            else {
                                unreachable!("local lookup retains the prepared delivery");
                            };
                            retirement.push((delivery, observation));
                        }
                        if let Some(event) = seq_trace.take() {
                            let crate::task::PendingResidentSeqTraceSend::Ready(delivery) = event
                            else {
                                unreachable!("sequential event was prepared before lookup");
                            };
                            retirement.push((delivery, Vec::new()));
                        }
                        task.interp.retain_resident_code_mutation_retirement(
                            dreamvm_interp::ResidentCodeMutationRetirement::SendDelivery(
                                retirement,
                            ),
                        );
                        task.interp.settle_selected_send_copy(request, 0);
                        let crate::task::PendingResidentSendCompletion::Beam(request) = completion
                        else {
                            unreachable!("the local send retains its completion");
                        };
                        return self.finish_selected_beam_send_after_publication(
                            task,
                            heap_scope,
                            request,
                            beam_completion.expect("the send retains its result"),
                            postpublication_containment,
                        );
                    }
                    Err(_) => {
                        if self_shared {
                            payload =
                                PendingResidentSendPayload::SelfReady(self_delivery_retirement);
                        }

                        return RunningResidentSendSettlement::Retry(
                            crate::task::PendingResidentSend::Prepared {
                                admission: PreparedSelectedSendAdmission::retain_for_retry(
                                    retained_admission,
                                    postpublication_containment,
                                ),
                                completion,
                                ordinary: Default::default(),
                                seq_trace,
                                payload,
                            },
                        );
                    }
                };
                let token_accepted = task
                    .interp
                    .take_selected_send_deferred_token(request)
                    .expect("selected rooted token")
                    .is_some_and(|token| {
                        self.process_mut()
                            .commit_resident_seq_trace_for_bounded_send(token)
                    });
                task.interp
                    .install_selected_send_copy_acceptance(request, receipt, token_accepted);
                if token_accepted
                    && let Err(incident) = self
                        .commit_prepared_selected_send_traces(Default::default(), seq_trace.take())
                {
                    retain_first_panic(
                        Err(incident),
                        &mut postpublication_containment.terminal.holder_drop_panic,
                    );
                }
            }
        } else if let Some(request) = completion.native_source_detach() {
            if let Err(incident) =
                self.commit_prepared_selected_send_traces(std::mem::take(&mut ordinary), None)
            {
                retain_first_panic(
                    Err(incident),
                    &mut postpublication_containment.terminal.holder_drop_panic,
                );
                self.retire_taskful_native_send_before_delivery(
                    task,
                    request,
                    retained_admission
                        .as_mut()
                        .expect("native retirement is preadmitted"),
                    &mut completion,
                    &mut payload,
                    &mut seq_trace,
                );
                #[cfg(feature = "test-observability")]
                crate::effect_counters::record_native_copy_receipt(0);
                return self.finish_selected_beam_send_postpublication(
                    task,
                    heap_scope,
                    postpublication_containment,
                );
            }
            #[cfg(feature = "test-observability")]
            if crate::effect_counters::take_native_lookup_pause(false) {
                return RunningResidentSendSettlement::Retry(
                    crate::task::PendingResidentSend::Prepared {
                        admission: PreparedSelectedSendAdmission::retain_for_retry(
                            retained_admission,
                            postpublication_containment,
                        ),
                        completion,
                        ordinary: Default::default(),
                        seq_trace,
                        payload,
                    },
                );
            }
            let previous = self
                .process_mut()
                .with_resident_send_source_detach_mut(request, |session| {
                    session.native_send_acceptance().map(|(_, token)| token)
                })
                .expect("the native send retains its Process source");
            let token_accepted = if let Some(token) = previous {
                Some(token)
            } else {
                let PendingResidentSendPayload::Ready(delivery, _) = &payload else {
                    unreachable!("taskful local send retains its delivery");
                };
                match self
                    .context
                    .state
                    .pid_directory_handle()
                    .prepare_send_copy_acceptance(delivery.destination_pid())
                {
                    Ok(Some(receipt)) => Some(
                        self.process_mut()
                            .accept_native_send_copy(request, receipt)
                            .expect("the native source remains installed"),
                    ),
                    Ok(None) => None,
                    Err(_) => {
                        return RunningResidentSendSettlement::Retry(
                            crate::task::PendingResidentSend::Prepared {
                                admission: PreparedSelectedSendAdmission::retain_for_retry(
                                    retained_admission,
                                    postpublication_containment,
                                ),
                                completion,
                                ordinary: Default::default(),
                                seq_trace,
                                payload,
                            },
                        );
                    }
                }
            };
            if let Some(token_accepted) = token_accepted {
                if token_accepted
                    && let Err(incident) = self
                        .commit_prepared_selected_send_traces(Default::default(), seq_trace.take())
                {
                    retain_first_panic(
                        Err(incident),
                        &mut postpublication_containment.terminal.holder_drop_panic,
                    );
                }
                #[cfg(feature = "test-observability")]
                if crate::effect_counters::take_native_lookup_pause(true) {
                    return RunningResidentSendSettlement::Retry(
                        crate::task::PendingResidentSend::Prepared {
                            admission: PreparedSelectedSendAdmission::retain_for_retry(
                                retained_admission,
                                postpublication_containment,
                            ),
                            completion,
                            ordinary: Default::default(),
                            seq_trace,
                            payload,
                        },
                    );
                }
            } else {
                self.retire_taskful_native_send_before_delivery(
                    task,
                    request,
                    retained_admission
                        .as_mut()
                        .expect("native retirement is preadmitted"),
                    &mut completion,
                    &mut payload,
                    &mut seq_trace,
                );
            }
        } else if let Err(incident) =
            self.commit_prepared_selected_send_traces(ordinary, seq_trace.take())
        {
            if self_shared {
                task.interp.retain_resident_code_mutation_retirement(
                    dreamvm_interp::ResidentCodeMutationRetirement::SendDelivery(
                        self_delivery_retirement,
                    ),
                );
            }
            crate::host_attachment::retire_panic_contained(incident);
            let failure =
                self.abort_selected_send_completion(task, &mut completion, Failure::Publication);
            return RunningResidentSendSettlement::Fatal(failure);
        }
        let mut self_share_needs_service = false;
        if self_shared {
            let crate::task::PendingResidentSendCompletion::Beam(request) = &completion else {
                unreachable!("self sharing retains the original BEAM request");
            };
            let message = match task.interp.selected_send_message_word(request) {
                Ok(message) => message,
                Err(failure) => {
                    task.interp.retain_resident_code_mutation_retirement(
                        dreamvm_interp::ResidentCodeMutationRetirement::SendDelivery(
                            self_delivery_retirement,
                        ),
                    );
                    return RunningResidentSendSettlement::Fatal(failure);
                }
            };
            let sender = self.process().pid.clone();
            let mut copy_debit = None;
            let published = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                crate::process_kernel::send::try_dispatcher_self_send(
                    &mut self.context,
                    heap_scope,
                    &sender,
                    message,
                    false,
                    self.vm_registries,
                    &mut copy_debit,
                )
            }));
            let published = match published {
                Ok(result) => result,
                Err(incident) => {
                    retain_first_panic(
                        Err(incident),
                        &mut postpublication_containment.terminal.holder_drop_panic,
                    );
                    if copy_debit.is_none() {
                        task.interp.retain_resident_code_mutation_retirement(
                            dreamvm_interp::ResidentCodeMutationRetirement::SendDelivery(
                                self_delivery_retirement,
                            ),
                        );
                        return self.finish_selected_beam_send_postpublication(
                            task,
                            heap_scope,
                            postpublication_containment,
                        );
                    }
                    dreamvm_process::FittingOwnerLocalEffectResult::PublishedStop
                }
            };
            if matches!(
                published,
                dreamvm_process::FittingOwnerLocalEffectResult::Miss
            ) {
                // The original pending prefix or receive-trace holder must
                // make progress before the same rooted send retries.
                let _ = self.context.prepare_general_service(&sender);
                payload = PendingResidentSendPayload::SelfReady(self_delivery_retirement);

                return RunningResidentSendSettlement::Retry(
                    crate::task::PendingResidentSend::Prepared {
                        admission: PreparedSelectedSendAdmission::retain_for_retry(
                            retained_admission,
                            postpublication_containment,
                        ),
                        completion,
                        ordinary: Default::default(),
                        seq_trace: None,
                        payload,
                    },
                );
            }
            self_share_needs_service = matches!(
                published,
                dreamvm_process::FittingOwnerLocalEffectResult::PublishedStop
            );
            task.interp.settle_selected_send_copy(
                request,
                copy_debit.expect("a published self send has a receipt"),
            );
            task.interp.retain_resident_code_mutation_retirement(
                dreamvm_interp::ResidentCodeMutationRetirement::SendDelivery(
                    self_delivery_retirement,
                ),
            );
        }
        let mut remote_fiber_receipt = None;
        match payload {
            PendingResidentSendPayload::Ready(mut delivery, mut copy_observation) => {
                if let Some(request) = completion.native_source_detach() {
                    let token_accepted = self
                        .process_mut()
                        .with_resident_send_source_detach_mut(request, |session| {
                            session.native_send_acceptance().map(|(_, token)| token)
                        })
                        .expect("native source remains installed")
                        .expect("native lookup precedes publication");
                    let stale = !token_accepted && delivery.selected_send_has_token();
                    let preparing = self
                        .process_mut()
                        .with_resident_send_source_detach_mut(request, |session| {
                            session.native_owned_preparation_mut().is_some()
                        })
                        .expect("native source remains installed");
                    if stale
                        || preparing
                        || copy_observation
                            .first()
                            .and_then(|value| value.paid_copy_words())
                            .is_none()
                    {
                        let result = self.advance_taskful_native_send_reprice(
                            task,
                            heap_scope,
                            request,
                            &mut delivery,
                            &mut copy_observation,
                            &mut seq_trace,
                            stale,
                        );
                        if let Err(error) = result
                            && !crate::root_inventory::cohort_detach_allocation_failure(&error)
                        {
                            self.retire_admitted_taskful_native_source(
                                task,
                                request,
                                retained_admission
                                    .as_mut()
                                    .expect("native retirement is preadmitted"),
                                &mut completion,
                            );
                            let failure = self.abort_selected_send_completion(
                                task,
                                &mut completion,
                                Failure::Detach,
                            );
                            let pending = crate::task::PendingResidentSend::Prepared {
                                admission: PreparedSelectedSendAdmission::retain_for_retry(
                                    retained_admission,
                                    postpublication_containment,
                                ),
                                completion,
                                ordinary: Default::default(),
                                seq_trace,
                                payload: PendingResidentSendPayload::Ready(
                                    delivery,
                                    copy_observation,
                                ),
                            };
                            task.pending_resident_materialization.set(Some(
                                crate::task::PendingResidentMaterialization::Send(pending),
                            ));
                            return RunningResidentSendSettlement::Fatal(failure);
                        }
                        return RunningResidentSendSettlement::Retry(
                            crate::task::PendingResidentSend::Prepared {
                                admission: PreparedSelectedSendAdmission::retain_for_retry(
                                    retained_admission,
                                    postpublication_containment,
                                ),
                                completion,
                                ordinary: Default::default(),
                                seq_trace,
                                payload: PendingResidentSendPayload::Ready(
                                    delivery,
                                    copy_observation,
                                ),
                            },
                        );
                    }
                    let observation = &mut copy_observation[0];
                    let (mut words, label) = observation
                        .paid_copy_words()
                        .expect("all paid native roles are ready");
                    let (alias, priority) = delivery.selected_send_copy_shape();
                    let alias = alias.cloned();
                    if (alias.is_some() || priority) && token_accepted {
                        words = words
                            .saturating_add(7)
                            .saturating_add(label.expect("accepted token has paid label"));
                    }
                    let mut accepted = None;
                    let mut claim_failure = None;
                    let committed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        self.context.commit_selected_message_with_pending_monitor(
                            delivery,
                            pending_monitor,
                            alias.is_some() || priority,
                            || match observation.try_admit_literal_areas() {
                                Ok(claims) => Some(claims),
                                Err(error) => {
                                    claim_failure = Some(error);
                                    None
                                }
                            },
                            &mut accepted,
                        )
                    }))
                    .and_then(|result| result);
                    let debit = if let Some(mode) = accepted {
                        if let Err(incident) = committed {
                            retain_first_panic(
                                Err(incident),
                                &mut postpublication_containment.terminal.holder_drop_panic,
                            );
                        }
                        task.interp.retain_resident_code_mutation_retirement(
                            dreamvm_interp::ResidentCodeMutationRetirement::SendObservation(
                                copy_observation,
                            ),
                        );
                        crate::process_kernel::send::selected_message_copy_debit(
                            words,
                            alias.as_ref(),
                            priority,
                            mode == dreamvm_process::InboxMessageDataMode::OffHeap,
                            true,
                        )
                    } else {
                        let delivery = match committed {
                            Ok(Err(delivery)) => delivery,
                            Ok(Ok(_)) => unreachable!("accepted delivery records its mode"),
                            Err(incident) => {
                                retain_first_panic(
                                    Err(incident),
                                    &mut postpublication_containment.terminal.holder_drop_panic,
                                );
                                self.retire_admitted_taskful_native_source(
                                    task,
                                    request,
                                    retained_admission
                                        .as_mut()
                                        .expect("native retirement is preadmitted"),
                                    &mut completion,
                                );
                                task.interp.retain_resident_code_mutation_retirement(
                                    dreamvm_interp::ResidentCodeMutationRetirement::SendObservation(
                                        copy_observation,
                                    ),
                                );
                                return self.finish_selected_beam_send_postpublication(
                                    task,
                                    heap_scope,
                                    postpublication_containment,
                                );
                            }
                        };
                        if matches!(
                            claim_failure,
                            Some(
                                dreamvm_term::SelectedSendLiteralAdmissionFailure::CounterOverflow
                            )
                        ) {
                            self.retire_admitted_taskful_native_source(
                                task,
                                request,
                                retained_admission
                                    .as_mut()
                                    .expect("native retirement is preadmitted"),
                                &mut completion,
                            );
                            let failure = self.abort_selected_send_completion(
                                task,
                                &mut completion,
                                Failure::Detach,
                            );
                            let pending = crate::task::PendingResidentSend::Prepared {
                                admission: PreparedSelectedSendAdmission::retain_for_retry(
                                    retained_admission,
                                    postpublication_containment,
                                ),
                                completion,
                                ordinary: Default::default(),
                                seq_trace,
                                payload: PendingResidentSendPayload::Ready(
                                    delivery,
                                    copy_observation,
                                ),
                            };
                            task.pending_resident_materialization.set(Some(
                                crate::task::PendingResidentMaterialization::Send(pending),
                            ));
                            return RunningResidentSendSettlement::Fatal(failure);
                        }
                        if self
                            .context
                            .monitor_target_is_live(delivery.destination_pid())
                            || claim_failure.is_some()
                        {
                            return RunningResidentSendSettlement::Retry(
                                crate::task::PendingResidentSend::Prepared {
                                    admission: PreparedSelectedSendAdmission::retain_for_retry(
                                        retained_admission,
                                        postpublication_containment,
                                    ),
                                    completion,
                                    ordinary: Default::default(),
                                    seq_trace,
                                    payload: PendingResidentSendPayload::Ready(
                                        delivery,
                                        copy_observation,
                                    ),
                                },
                            );
                        }
                        let off_heap = self
                            .process_mut()
                            .with_resident_send_source_detach_mut(request, |session| {
                                session
                                    .native_send_acceptance()
                                    .map(|(receipt, _)| receipt.effective_off_heap())
                            })
                            .expect("native source remains installed")
                            .expect("the closed send retains its accepted cell");
                        let qualified = match observation.try_admit_literal_areas() {
                            Ok(_claims) => {
                                Ok(crate::process_kernel::send::selected_message_copy_debit(
                                    words,
                                    alias.as_ref(),
                                    priority,
                                    off_heap,
                                    true,
                                ))
                            }
                            Err(error) => Err(error),
                        };
                        let debit = match qualified {
                            Ok(debit) => debit,
                            Err(
                                dreamvm_term::SelectedSendLiteralAdmissionFailure::NeedsReprice,
                            ) => {
                                return RunningResidentSendSettlement::Retry(
                                    crate::task::PendingResidentSend::Prepared {
                                        admission: PreparedSelectedSendAdmission::retain_for_retry(
                                            retained_admission,
                                            postpublication_containment,
                                        ),
                                        completion,
                                        ordinary: Default::default(),
                                        seq_trace,
                                        payload: PendingResidentSendPayload::Ready(
                                            delivery,
                                            copy_observation,
                                        ),
                                    },
                                );
                            }
                            Err(_) => {
                                self.retire_admitted_taskful_native_source(
                                    task,
                                    request,
                                    retained_admission
                                        .as_mut()
                                        .expect("native retirement is preadmitted"),
                                    &mut completion,
                                );
                                let failure = self.abort_selected_send_completion(
                                    task,
                                    &mut completion,
                                    Failure::Detach,
                                );
                                let pending = crate::task::PendingResidentSend::Prepared {
                                    admission: PreparedSelectedSendAdmission::retain_for_retry(
                                        retained_admission,
                                        postpublication_containment,
                                    ),
                                    completion,
                                    ordinary: Default::default(),
                                    seq_trace,
                                    payload: PendingResidentSendPayload::Ready(
                                        delivery,
                                        copy_observation,
                                    ),
                                };
                                task.pending_resident_materialization.set(Some(
                                    crate::task::PendingResidentMaterialization::Send(pending),
                                ));
                                return RunningResidentSendSettlement::Fatal(failure);
                            }
                        };
                        let admitted = retained_admission
                            .as_mut()
                            .expect("native delivery retirement is preadmitted");
                        admitted
                            .native_delivery_retirement
                            .push((delivery, copy_observation));
                        let retired = std::mem::take(&mut admitted.native_delivery_retirement);
                        task.interp.retain_resident_code_mutation_retirement(
                            dreamvm_interp::ResidentCodeMutationRetirement::SendDelivery(retired),
                        );
                        debit
                    };
                    self.process_mut()
                        .with_resident_send_source_detach_mut(request, |session| {
                            session.settle_native_copy_once()
                        })
                        .expect("native source remains installed");
                    task.interp.charge_reductions(debit);
                    let session = self
                        .process_mut()
                        .take_resident_send_source_detach(request)
                        .expect("native source remains installed");
                    let admitted = retained_admission
                        .as_mut()
                        .expect("native retirement is preadmitted");
                    admitted
                        .native_source_retirement
                        .push(session.into_retirement());
                    let retired = std::mem::take(&mut admitted.native_source_retirement);
                    task.interp.retain_resident_code_mutation_retirement(
                        dreamvm_interp::ResidentCodeMutationRetirement::SendSource(retired),
                    );
                    completion.take_native_source_detach();
                    #[cfg(feature = "test-observability")]
                    crate::effect_counters::record_native_copy_receipt(debit);
                } else if let crate::task::PendingResidentSendCompletion::Beam(request) =
                    &completion
                    && (!copy_observation.is_empty()
                        || task
                            .interp
                            .selected_owned_send_preparation_installed(request)
                            .expect("the selected preparation seat remains installed"))
                {
                    let stale_token = !task
                        .interp
                        .selected_send_copy_acceptance(request)
                        .expect("selected lookup state")
                        .expect("the local copy has an accepted lookup")
                        .1
                        && delivery.selected_send_has_token();
                    let preparing = task
                        .interp
                        .selected_owned_send_preparation_installed(request)
                        .expect("the selected preparation seat remains installed");
                    if stale_token || preparing || copy_observation[0].paid_copy_words().is_none() {
                        let result = self.advance_selected_owned_send_preparation(
                            task,
                            heap_scope,
                            request,
                            &mut delivery,
                            &mut copy_observation,
                            &mut seq_trace,
                            stale_token,
                        );
                        if let Err(error) = result
                            && !crate::root_inventory::cohort_detach_allocation_failure(&error)
                        {
                            let mut retirement = task.interp.take_selected_send_retirement(request);
                            retirement.push((delivery, copy_observation));
                            if let Some(event) = seq_trace.take() {
                                let crate::task::PendingResidentSeqTraceSend::Ready(event) = event
                                else {
                                    unreachable!("the sequential event is prepared before lookup");
                                };
                                retirement.push((event, Vec::new()));
                            }
                            task.interp.retain_resident_code_mutation_retirement(
                                dreamvm_interp::ResidentCodeMutationRetirement::SendDelivery(
                                    retirement,
                                ),
                            );
                            let failure = self.abort_selected_send_completion(
                                task,
                                &mut completion,
                                Failure::Detach,
                            );
                            return RunningResidentSendSettlement::Fatal(failure);
                        }

                        return RunningResidentSendSettlement::Retry(
                            crate::task::PendingResidentSend::Prepared {
                                admission: PreparedSelectedSendAdmission::retain_for_retry(
                                    retained_admission,
                                    postpublication_containment,
                                ),
                                completion,
                                ordinary: Default::default(),
                                seq_trace,
                                payload: PendingResidentSendPayload::Ready(
                                    delivery,
                                    copy_observation,
                                ),
                            },
                        );
                    }
                    let observation = &mut copy_observation[0];
                    let Some(words) = observation.role_words(0) else {
                        return RunningResidentSendSettlement::Retry(
                            crate::task::PendingResidentSend::Prepared {
                                admission: PreparedSelectedSendAdmission::retain_for_retry(
                                    retained_admission,
                                    postpublication_containment,
                                ),
                                completion,
                                ordinary: Default::default(),
                                seq_trace: None,
                                payload: PendingResidentSendPayload::Ready(
                                    delivery,
                                    copy_observation,
                                ),
                            },
                        );
                    };
                    let (alias, priority) = task
                        .interp
                        .selected_send_copy_shape(request)
                        .expect("the selected send retains its original target");
                    let token_accepted = task
                        .interp
                        .selected_send_copy_acceptance(request)
                        .expect("selected lookup state")
                        .expect("the local copy has an accepted lookup")
                        .1;
                    let words = if (alias.is_some() || priority)
                        && token_accepted
                        && observation.role_purpose(1)
                            == Some(dreamvm_term::SelectedSendCopyRole::Ordinary)
                    {
                        // The alternate signal copies the five-element token
                        // tuple and its info-tuple slot as well as the label.
                        let Some(label_words) = observation.role_words(1) else {
                            return RunningResidentSendSettlement::Retry(
                                crate::task::PendingResidentSend::Prepared {
                                    admission: PreparedSelectedSendAdmission::retain_for_retry(
                                        retained_admission,
                                        postpublication_containment,
                                    ),
                                    completion,
                                    ordinary: Default::default(),
                                    seq_trace: None,
                                    payload: PendingResidentSendPayload::Ready(
                                        delivery,
                                        copy_observation,
                                    ),
                                },
                            );
                        };
                        words.saturating_add(7).saturating_add(label_words)
                    } else {
                        words
                    };
                    let mut accepted = None;
                    let mut claim_failure = None;
                    let committed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        self.context.commit_selected_message_with_pending_monitor(
                            delivery,
                            pending_monitor,
                            alias.is_some() || priority,
                            || match observation.try_admit_literal_areas() {
                                Ok(claims) => Some(claims),
                                Err(failure) => {
                                    claim_failure = Some(failure);
                                    None
                                }
                            },
                            &mut accepted,
                        )
                    }))
                    .and_then(|result| result);
                    if let Some(mode) = accepted {
                        let debit = crate::process_kernel::send::selected_message_copy_debit(
                            words,
                            alias.as_ref(),
                            priority,
                            mode == dreamvm_process::InboxMessageDataMode::OffHeap,
                            true,
                        );
                        task.interp.settle_selected_send_copy(request, debit);
                    }
                    match committed {
                        Ok(Err(delivery)) => {
                            if matches!(claim_failure, Some(dreamvm_term::SelectedSendLiteralAdmissionFailure::CounterOverflow)) {
                                let mut retirement = task.interp.take_selected_send_retirement(request);
                                retirement.push((delivery, copy_observation));
                                task.interp.retain_resident_code_mutation_retirement(
                                    dreamvm_interp::ResidentCodeMutationRetirement::SendDelivery(retirement),
                                );
                                let failure = self.abort_selected_send_completion(task, &mut completion, Failure::Detach);
                                return RunningResidentSendSettlement::Fatal(failure);
                            }
                            let dead = !self
                                .context
                                .monitor_target_is_live(delivery.destination_pid());
                            if !dead {
                                // The exact source and receipt survive a refusal.

                                return RunningResidentSendSettlement::Retry(
                                    crate::task::PendingResidentSend::Prepared {
                                        admission: PreparedSelectedSendAdmission::retain_for_retry(
                                            retained_admission,
                                            postpublication_containment,
                                        ),
                                        completion,
                                        ordinary: Default::default(),
                                        seq_trace: None,
                                        payload: PendingResidentSendPayload::Ready(
                                            delivery,
                                            copy_observation,
                                        ),
                                    },
                                );
                            }
                            let off_heap = task
                                .interp
                                .selected_send_copy_acceptance(request)
                                .expect("selected lookup state")
                                .expect("the closed copy retains its accepted cell")
                                .0
                                .effective_off_heap();
                            let qualified = match observation.try_admit_literal_areas() {
                                Ok(_claims) => {
                                    let debit =
                                        crate::process_kernel::send::selected_message_copy_debit(
                                            words,
                                            alias.as_ref(),
                                            priority,
                                            off_heap,
                                            true,
                                        );
                                    task.interp.settle_selected_send_copy(request, debit);
                                    Ok(())
                                }
                                Err(error) => Err(error),
                            };
                            if matches!(
                                qualified,
                                Err(
                                    dreamvm_term::SelectedSendLiteralAdmissionFailure::NeedsReprice
                                )
                            ) {
                                return RunningResidentSendSettlement::Retry(
                                    crate::task::PendingResidentSend::Prepared {
                                        admission: PreparedSelectedSendAdmission::retain_for_retry(
                                            retained_admission,
                                            postpublication_containment,
                                        ),
                                        completion,
                                        ordinary: Default::default(),
                                        seq_trace: None,
                                        payload: PendingResidentSendPayload::Ready(
                                            delivery,
                                            copy_observation,
                                        ),
                                    },
                                );
                            }
                            let mut retirement = task.interp.take_selected_send_retirement(request);
                            retirement.push((delivery, copy_observation));
                            task.interp.retain_resident_code_mutation_retirement(
                                dreamvm_interp::ResidentCodeMutationRetirement::SendDelivery(
                                    retirement,
                                ),
                            );
                            if qualified.is_err() {
                                let failure = self.abort_selected_send_completion(
                                    task,
                                    &mut completion,
                                    Failure::Detach,
                                );
                                return RunningResidentSendSettlement::Fatal(failure);
                            }
                        }
                        Ok(Ok(_)) => {
                            assert!(
                                accepted.is_some(),
                                "an accepted local send retains its mode receipt"
                            );
                            task.interp.retain_resident_code_mutation_retirement(
                                dreamvm_interp::ResidentCodeMutationRetirement::SendObservation(
                                    copy_observation,
                                ),
                            );
                        }
                        Err(incident) => {
                            task.interp.retain_resident_code_mutation_retirement(
                                dreamvm_interp::ResidentCodeMutationRetirement::SendObservation(
                                    copy_observation,
                                ),
                            );
                            retain_first_panic(
                                Err(incident),
                                &mut postpublication_containment.terminal.holder_drop_panic,
                            );
                            if accepted.is_some() {
                                let crate::task::PendingResidentSendCompletion::Beam(request) =
                                    completion
                                else {
                                    unreachable!(
                                        "an accepted selected send retains its BEAM completion"
                                    );
                                };
                                return self.finish_selected_beam_send_after_publication(
                                    task,
                                    heap_scope,
                                    request,
                                    beam_completion.expect("the send retains its result"),
                                    postpublication_containment,
                                );
                            }
                            let failure = self.abort_selected_send_completion(
                                task,
                                &mut completion,
                                Failure::Publication,
                            );
                            return RunningResidentSendSettlement::Fatal(failure);
                        }
                    }
                } else {
                    let committed = self
                        .context
                        .commit_message_with_pending_monitor(delivery, pending_monitor);
                    if let Ok(Err(delivery)) = committed {
                        return RunningResidentSendSettlement::Retry(
                            crate::task::PendingResidentSend::Prepared {
                                admission: PreparedSelectedSendAdmission::retain_for_retry(
                                    retained_admission,
                                    postpublication_containment,
                                ),
                                completion,
                                ordinary: Default::default(),
                                seq_trace: None,
                                payload: PendingResidentSendPayload::Ready(
                                    delivery,
                                    copy_observation,
                                ),
                            },
                        );
                    }
                    if let Err(incident) = committed {
                        crate::host_attachment::retire_panic_contained(incident);
                        let failure = self.abort_selected_send_completion(
                            task,
                            &mut completion,
                            Failure::Publication,
                        );
                        return RunningResidentSendSettlement::Fatal(failure);
                    }
                }
            }
            PendingResidentSendPayload::ChannelAlias { .. }
            | PendingResidentSendPayload::ChannelReplyReady { .. } => {
                unreachable!("channel reply settles on the original postloan send")
            }
            PendingResidentSendPayload::Remote {
                mut admission,
                payload,
            } => {
                if matches!(
                    &completion,
                    crate::task::PendingResidentSendCompletion::NativeFiber(
                        crate::task::PendingNativeFiberSendContinuation::EffectDone,
                        _
                    )
                ) {
                    let receipt = self.context.state.mint_ref();
                    admission.retain_native_fiber_send_receipt(
                        receipt.clone(),
                        self.schedule_directory_generation(),
                    );
                    remote_fiber_receipt = Some(receipt);
                }
                self.context
                    .state
                    .commit_owned_dist_send(admission, payload);
            }
            PendingResidentSendPayload::Dropped => {
                #[cfg(feature = "test-observability")]
                if matches!(
                    completion,
                    crate::task::PendingResidentSendCompletion::NativeFiber(..)
                        | crate::task::PendingResidentSendCompletion::NativeRequest { .. }
                        | crate::task::PendingResidentSendCompletion::MailboxAwait(..)
                ) {
                    crate::effect_counters::record_native_copy_receipt(0);
                }
                if !self_shared
                    && let crate::task::PendingResidentSendCompletion::Beam(request) = &completion
                {
                    // No destination accepted a local payload. This is an
                    // explicit zero receipt, not a missing publication result.
                    task.interp.settle_selected_send_copy(request, 0);
                }
            }
            PendingResidentSendPayload::SelfReady(..)
            | PendingResidentSendPayload::DeadSource(_)
            | PendingResidentSendPayload::DeferredCallerAlias { .. }
            | PendingResidentSendPayload::LocalMessage { .. }
            | PendingResidentSendPayload::AliasSignal { .. }
            | PendingResidentSendPayload::Port { .. } => {
                unreachable!("the selected local payload prepares before publication")
            }
        }
        if postpublication_containment
            .terminal
            .holder_drop_panic
            .is_some()
            && matches!(
                completion,
                crate::task::PendingResidentSendCompletion::NativeFiber(..)
                    | crate::task::PendingResidentSendCompletion::NativeRequest { .. }
                    | crate::task::PendingResidentSendCompletion::MailboxAwait(..)
            )
        {
            return self.finish_selected_beam_send_postpublication(
                task,
                heap_scope,
                postpublication_containment,
            );
        }
        match completion {
            crate::task::PendingResidentSendCompletion::Beam(request) => {
                let badarg = task
                    .interp
                    .selected_send_requires_badarg(&request)
                    .expect("a prepared BEAM send retains its exact holder");
                if badarg {
                    task.interp.complete_selected_send_badarg(request);
                } else {
                    if task.interp.mark_selected_send_saved_call(&request) {
                        self.process_mut()
                            .push_saved_call(dreamvm_process::SavedCallEvent::Send);
                    }
                    task.interp.complete_selected_send(
                        request,
                        beam_completion.expect("a prepared BEAM send retains its completion word"),
                    );
                }
                if postpublication_containment
                    .terminal
                    .holder_drop_panic
                    .is_some()
                {
                    return self.finish_selected_beam_send_postpublication(
                        task,
                        heap_scope,
                        postpublication_containment,
                    );
                }
                if !self.has_current_resident_action() {
                    drop(postpublication_containment);
                    return RunningResidentSendSettlement::Installed(if self_share_needs_service {
                        crate::task::PendingResidentSendOutcome::BeamYield
                    } else {
                        crate::task::PendingResidentSendOutcome::BeamContinue
                    });
                }
                match self.drain_current_selected_staging(task, heap_scope) {
                    ActiveSelectedStagingDrain::Drained {
                        preclose_panic: None,
                    } => {
                        drop(postpublication_containment);
                        RunningResidentSendSettlement::Installed(
                            crate::task::PendingResidentSendOutcome::BeamContinue,
                        )
                    }
                    ActiveSelectedStagingDrain::Parked { preclose_panic } => {
                        if let Some(incident) = preclose_panic {
                            crate::host_attachment::retire_panic_contained(incident);
                        }
                        drop(postpublication_containment);
                        RunningResidentSendSettlement::Installed(
                            crate::task::PendingResidentSendOutcome::BeamYield,
                        )
                    }
                    ActiveSelectedStagingDrain::Drained {
                        preclose_panic: Some(incident),
                    } => {
                        crate::host_attachment::retire_panic_contained(incident);
                        drop(postpublication_containment);
                        RunningResidentSendSettlement::Installed(
                            crate::task::PendingResidentSendOutcome::BeamYield,
                        )
                    }
                    ActiveSelectedStagingDrain::Fatal(mut fatal) => {
                        if let Err(incident) =
                            commit_contained_staged_failures(&mut self.context, &mut fatal)
                        {
                            crate::host_attachment::retire_panic_contained(incident);
                        }
                        let completion = crate::run_loop::PendingActiveBeamCompletion::new(
                            self.process().pid.clone(),
                            OwnedTerm::portable_small(0)
                                .expect("zero belongs to the portable small domain"),
                            crate::run_loop::PostBeamSlotEffect::None,
                        );
                        self.contain_running_process_bif_postpublication(
                            task,
                            heap_scope,
                            postpublication_containment,
                            completion,
                        );
                        RunningResidentSendSettlement::Installed(
                            crate::task::PendingResidentSendOutcome::BeamYield,
                        )
                    }
                }
            }
            crate::task::PendingResidentSendCompletion::RuntimeDebugger(request) => {
                drop(postpublication_containment);
                task.interp.complete_runtime_debugger_send(
                    request,
                    debugger_completion
                        .expect("one prepared debugger send retains its result word"),
                );
                RunningResidentSendSettlement::Installed(
                    crate::task::PendingResidentSendOutcome::RuntimeDebuggerContinue,
                )
            }
            crate::task::PendingResidentSendCompletion::NativeFiber(..) => {
                drop(postpublication_containment);
                if let Some(receipt) = remote_fiber_receipt {
                    return RunningResidentSendSettlement::Installed(
                        crate::task::PendingResidentSendOutcome::NativeFiber(
                            crate::task::PendingNativeFiberSendSuccess::DistPending { receipt },
                        ),
                    );
                }
                RunningResidentSendSettlement::Installed(
                    crate::task::PendingResidentSendOutcome::NativeFiber(
                        crate::task::PendingNativeFiberSendSuccess::EffectDone,
                    ),
                )
            }
            crate::task::PendingResidentSendCompletion::MailboxAwait(completion, _) => {
                drop(postpublication_containment);
                debug_assert!(completion.generation.is_some());
                RunningResidentSendSettlement::Installed(
                    crate::task::PendingResidentSendOutcome::MailboxAwaitStarted,
                )
            }
            crate::task::PendingResidentSendCompletion::RustHost(..) => {
                drop(postpublication_containment);
                RunningResidentSendSettlement::Installed(
                    crate::task::PendingResidentSendOutcome::RustHostComplete,
                )
            }
            crate::task::PendingResidentSendCompletion::NativeRequest { reference, .. } => {
                drop(postpublication_containment);
                RunningResidentSendSettlement::Installed(
                    crate::task::PendingResidentSendOutcome::NativeRequestComplete { reference },
                )
            }
            mut rustler @ crate::task::PendingResidentSendCompletion::RustlerNif { .. } => {
                drop(postpublication_containment);
                let completed = rustler.complete_rustler_nif();
                debug_assert!(completed);
                RunningResidentSendSettlement::Installed(
                    crate::task::PendingResidentSendOutcome::RustlerNifComplete,
                )
            }
            crate::task::PendingResidentSendCompletion::NifInit {
                mut request,
                code_server: _,
            } => {
                drop(postpublication_containment);
                RunningResidentSendSettlement::Installed(
                    crate::task::PendingResidentSendOutcome::NifInitContinue(
                        request
                            .take()
                            .expect("one completed NIF-init send retains its continuation"),
                    ),
                )
            }
            crate::task::PendingResidentSendCompletion::InetControl(pending) => {
                drop(postpublication_containment);
                RunningResidentSendSettlement::Installed(
                    crate::task::PendingResidentSendOutcome::InetControl(pending),
                )
            }
        }
    }

    fn rollback_nif_init_send_completion(
        interp: &mut dreamvm_interp::ProcessImpl,
        completion: &mut crate::task::PendingResidentSendCompletion,
    ) {
        let Some((request, code_server)) = completion.take_nif_init() else {
            return;
        };
        let Ok((attempt, _receipt)) = interp.abort_resident_nif_init(&request) else {
            return;
        };
        Self::finalize_running_resident_nif_init(interp, &code_server, attempt, None);
    }

    fn abort_pending_nif_init_send(
        &mut self,
        task: &mut crate::Task,
        pending: &mut crate::task::PendingResidentSend,
        failure: dreamvm_interp::SelectedSendFailure,
    ) -> dreamvm_interp::SelectedSendFailure {
        let completion = match pending {
            crate::task::PendingResidentSend::NativeUnprepared { completion, .. }
            | crate::task::PendingResidentSend::NativePreparing { completion, .. }
            | crate::task::PendingResidentSend::Prepared { completion, .. } => completion,
            crate::task::PendingResidentSend::SourcesPrepared { preflight, .. }
            | crate::task::PendingResidentSend::NativeDetaching { preflight }
            | crate::task::PendingResidentSend::NativePaidProgress { preflight, .. } => {
                &mut preflight.completion
            }
            crate::task::PendingResidentSend::ClassicDatagram(_)
            | crate::task::PendingResidentSend::BeamUnprepared { .. }
            | crate::task::PendingResidentSend::BeamPreparing { .. }
            | crate::task::PendingResidentSend::RuntimeDebuggerUnprepared { .. }
            | crate::task::PendingResidentSend::RuntimeDebuggerPreparing { .. } => return failure,
        };
        Self::rollback_nif_init_send_completion(&mut task.interp, completion);
        failure
    }

    fn abort_selected_send_completion(
        &mut self,
        task: &mut crate::Task,
        completion: &mut crate::task::PendingResidentSendCompletion,
        failure: dreamvm_interp::SelectedSendFailure,
    ) -> dreamvm_interp::SelectedSendFailure {
        self.abort_selected_send_completion_on_interp(&mut task.interp, completion, failure)
    }

    fn abort_selected_send_completion_on_interp(
        &mut self,
        interp: &mut dreamvm_interp::ProcessImpl,
        completion: &mut crate::task::PendingResidentSendCompletion,
        failure: dreamvm_interp::SelectedSendFailure,
    ) -> dreamvm_interp::SelectedSendFailure {
        // Cancellation may allocate its original inbox rewrite, but failure
        // leaves the entire send continuation untouched for the caller's
        // existing fatal materialization owner. Nothing has been withdrawn.
        let cleanup_refs = match &*completion {
            crate::task::PendingResidentSendCompletion::MailboxAwait(completion, _) => {
                Some(std::slice::from_ref(&completion.monitor_ref))
            }
            _ => None,
        };
        if let Some(cleanup_refs) = cleanup_refs {
            let flush =
                match self.prepare_running_deferred_monitor_flush_on_interp(interp, cleanup_refs) {
                    Ok(prepared) => prepared,
                    Err(()) => return dreamvm_interp::SelectedSendFailure::Publication,
                };
            self.commit_running_deferred_monitor_flush_on_interp(interp, flush);
        }
        match completion {
            crate::task::PendingResidentSendCompletion::Beam(request) => {
                interp.abort_selected_send(request).err().unwrap_or(failure)
            }
            crate::task::PendingResidentSendCompletion::RuntimeDebugger(request) => interp
                .abort_runtime_debugger_send(request)
                .err()
                .unwrap_or(failure),
            crate::task::PendingResidentSendCompletion::NativeFiber(..) => failure,
            crate::task::PendingResidentSendCompletion::MailboxAwait(completion, _) => {
                self.abort_selected_mailbox_await_send(interp, completion);
                failure
            }
            crate::task::PendingResidentSendCompletion::NativeRequest { .. }
            | crate::task::PendingResidentSendCompletion::RustHost(..)
            | crate::task::PendingResidentSendCompletion::InetControl(_) => failure,
            crate::task::PendingResidentSendCompletion::RustlerNif { .. } => {
                completion.reject_rustler_nif();
                failure
            }
            crate::task::PendingResidentSendCompletion::NifInit { .. } => {
                Self::rollback_nif_init_send_completion(interp, completion);
                failure
            }
        }
    }

    fn settle_running_classic_datagram_send_badarg(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        mut pending: crate::classic_datagram::PendingResidentClassicDatagramSend,
    ) -> RunningResidentSendSettlement {
        let request = pending
            .request
            .as_ref()
            .expect("original failed Port command retains its request");
        match self.prepare_running_selected_send_badarg_qualified(
            task,
            heap_scope,
            request,
            Some(&pending.port),
        ) {
            Ok(true) => {}
            Ok(false) => {
                return RunningResidentSendSettlement::Retry(
                    crate::task::PendingResidentSend::ClassicDatagram(pending),
                );
            }
            Err(failure) => {
                task.pending_resident_materialization.set(Some(
                    crate::task::PendingResidentMaterialization::Send(
                        crate::task::PendingResidentSend::ClassicDatagram(pending),
                    ),
                ));
                return RunningResidentSendSettlement::Fatal(failure);
            }
        }
        let containment = match self.prepare_running_process_bif_postpublication_containment() {
            Ok(containment) => containment,
            Err(_) => {
                return RunningResidentSendSettlement::Retry(
                    crate::task::PendingResidentSend::ClassicDatagram(pending),
                );
            }
        };
        let ordinary = std::mem::take(&mut pending.ordinary);
        let seq_trace = pending.seq_trace.take();
        if let Err(incident) = self.commit_prepared_selected_send_traces(ordinary, seq_trace) {
            crate::host_attachment::retire_panic_contained(incident);
            task.pending_resident_materialization.set(Some(
                crate::task::PendingResidentMaterialization::Send(
                    crate::task::PendingResidentSend::ClassicDatagram(pending),
                ),
            ));
            return RunningResidentSendSettlement::Fatal(
                dreamvm_interp::SelectedSendFailure::Publication,
            );
        }
        let request = pending
            .request
            .take()
            .expect("one original failed send terminal");
        task.interp.complete_selected_send_badarg(request);
        task.pending_resident_materialization.set(Some(
            crate::task::PendingResidentMaterialization::Send(
                crate::task::PendingResidentSend::ClassicDatagram(pending),
            ),
        ));
        let outcome = self.finish_selected_beam_send_postpublication(task, heap_scope, containment);
        if matches!(task.pending_resident_materialization.as_ref(), Some(crate::task::PendingResidentMaterialization::Send(crate::task::PendingResidentSend::ClassicDatagram(pending))) if pending.request.is_none())
        {
            let Some(crate::task::PendingResidentMaterialization::Send(pending)) =
                task.pending_resident_materialization.take()
            else {
                unreachable!("qualified error retains its original source seat");
            };
            match outcome {
                RunningResidentSendSettlement::Installed(
                    crate::task::PendingResidentSendOutcome::BeamContinue
                    | crate::task::PendingResidentSendOutcome::BeamYield,
                ) => RunningResidentSendSettlement::Retry(pending),
                _ => {
                    unreachable!("original BEAM postpublication join settles its installed sender")
                }
            }
        } else {
            outcome
        }
    }

    fn settle_running_classic_datagram_send(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        mut pending: crate::classic_datagram::PendingResidentClassicDatagramSend,
    ) -> RunningResidentSendSettlement {
        if pending.published.is_some() {
            return RunningResidentSendSettlement::Retry(
                crate::task::PendingResidentSend::ClassicDatagram(pending),
            );
        }
        use crate::classic_datagram::ClassicDatagramPreparationProgress as Progress;
        use dreamvm_etf::{
            SelectedEtfDecodeEffect as Effect, SelectedEtfDecodeEffectResolution as Resolution,
        };
        if pending.preparation.as_ref().is_some_and(Result::is_err) {
            return self.settle_running_classic_datagram_send_badarg(task, heap_scope, pending);
        }
        let prepared = pending
            .preparation
            .as_mut()
            .expect("one original UDP preparation")
            .as_mut()
            .expect("qualified successful callback preparation");
        let progress = prepared.advance(task.interp.fcalls.max(0) as usize);
        let work = match &progress {
            Progress::Pending { work_charged }
            | Progress::Effect { work_charged }
            | Progress::Ready { work_charged }
            | Progress::Retry { work_charged } => *work_charged,
        };
        task.interp
            .charge_reductions(u32::try_from(work).unwrap_or(u32::MAX));
        match progress {
            Progress::Effect { .. } => {
                let resolution = match prepared.effect().expect("one original decode effect") {
                    Effect::Atom { atom, .. } => {
                        if self
                            .context
                            .state
                            .atom_table()
                            .intern(atom.as_str())
                            .is_err()
                        {
                            return RunningResidentSendSettlement::Retry(
                                crate::task::PendingResidentSend::ClassicDatagram(pending),
                            );
                        }
                        Resolution::Accepted
                    }
                    Effect::Export {
                        module,
                        function,
                        arity,
                        ..
                    } => {
                        if let Some(exports) = self.context.state.export_lookup() {
                            exports.stage_etf_export_entries(&[(
                                module.clone(),
                                function.clone(),
                                *arity,
                            )]);
                        }
                        Resolution::Accepted
                    }
                    // Driver external tags retain reference identity, without
                    // creating a native NIF payload recovery publication.
                    Effect::RecoverMagic { .. } => Resolution::Recovered(None),
                };
                prepared.resolve_effect(resolution);
                return RunningResidentSendSettlement::Retry(
                    crate::task::PendingResidentSend::ClassicDatagram(pending),
                );
            }
            Progress::Pending { .. } | Progress::Retry { .. } => {
                return RunningResidentSendSettlement::Retry(
                    crate::task::PendingResidentSend::ClassicDatagram(pending),
                );
            }
            Progress::Ready { .. } => {}
        }
        if prepared.prepare_payload().is_err() {
            return RunningResidentSendSettlement::Retry(
                crate::task::PendingResidentSend::ClassicDatagram(pending),
            );
        }
        let activity = match prepared
            .activity_source()
            .expect("canonical UDP has its original profile source")
            .reserve()
        {
            Ok(activity) => activity,
            Err(()) => {
                return RunningResidentSendSettlement::Retry(
                    crate::task::PendingResidentSend::ClassicDatagram(pending),
                );
            }
        };
        let notice = if let Some(tag) = prepared.caller_tag() {
            match pending.deliveries.prepare_inet_reply_notice(
                self.process().pid.clone(),
                pending.port.clone(),
                std::sync::Arc::clone(tag),
            ) {
                Ok(notice) => Some(notice),
                Err((_failure, _same_tag)) => {
                    return RunningResidentSendSettlement::Retry(
                        crate::task::PendingResidentSend::ClassicDatagram(pending),
                    );
                }
            }
        } else {
            None
        };
        let request = pending
            .request
            .as_ref()
            .expect("original bang send remains installed");
        let terms = dreamvm_process::ProcessTermContext::new(heap_scope);
        let result = match task.interp.prepare_selected_send_completion(
            request,
            &terms,
            self.context.state.atom_table(),
        ) {
            Ok(result) => result,
            Err(failure) => {
                task.pending_resident_materialization.set(Some(
                    crate::task::PendingResidentMaterialization::Send(
                        crate::task::PendingResidentSend::ClassicDatagram(pending),
                    ),
                ));
                return RunningResidentSendSettlement::Fatal(failure);
            }
        };
        let containment = match self.prepare_running_process_bif_postpublication_containment() {
            Ok(containment) => containment,
            Err(_) => {
                return RunningResidentSendSettlement::Retry(
                    crate::task::PendingResidentSend::ClassicDatagram(pending),
                );
            }
        };
        let preparation = pending
            .preparation
            .take()
            .expect("one original bang callback source")
            .expect("qualified successful callback source");
        let callback = crate::classic_datagram::prepare_classic_datagram_callback(
            preparation,
            notice,
            activity,
            &pending.runtime,
            pending.home.clone(),
            pending.port.clone(),
        );
        let ordinary = std::mem::take(&mut pending.ordinary);
        let seq_trace = pending.seq_trace.take();
        pending.prepared_callback = Some(callback);
        if let Err(incident) = self.commit_prepared_selected_send_traces(ordinary, seq_trace) {
            // Prepared callback remains dormant until this exact accepted
            // sender terminal. Trace failure must cancel its latch.
            crate::host_attachment::retire_panic_contained(incident);
            task.pending_resident_materialization.set(Some(
                crate::task::PendingResidentMaterialization::Send(
                    crate::task::PendingResidentSend::ClassicDatagram(pending),
                ),
            ));
            return RunningResidentSendSettlement::Fatal(
                dreamvm_interp::SelectedSendFailure::Publication,
            );
        }
        let request = pending
            .request
            .take()
            .expect("one original selected send completion");
        self.process_mut()
            .push_saved_call(dreamvm_process::SavedCallEvent::Send);
        task.interp.complete_selected_send(request, result);
        pending.published = pending.prepared_callback.take();
        task.pending_resident_materialization.set(Some(
            crate::task::PendingResidentMaterialization::Send(
                crate::task::PendingResidentSend::ClassicDatagram(pending),
            ),
        ));
        let outcome = self.finish_selected_beam_send_postpublication(task, heap_scope, containment);
        // Containment may have withdrawn the exact accepted callback into
        // the terminal's existing offlease retirement seat. Preserve that
        // outcome and never replace another purpose installed by staging.
        if matches!(task.pending_resident_materialization.as_ref(), Some(crate::task::PendingResidentMaterialization::Send(crate::task::PendingResidentSend::ClassicDatagram(pending))) if pending.request.is_none() && pending.published.is_some())
        {
            let Some(crate::task::PendingResidentMaterialization::Send(pending)) =
                task.pending_resident_materialization.take()
            else {
                unreachable!("qualified callback retains its original Send purpose");
            };
            match outcome {
                RunningResidentSendSettlement::Installed(
                    crate::task::PendingResidentSendOutcome::BeamContinue
                    | crate::task::PendingResidentSendOutcome::BeamYield,
                ) => RunningResidentSendSettlement::Retry(pending),
                _ => unreachable!(
                    "the shared BEAM postpublication join settles only its installed sender"
                ),
            }
        } else {
            outcome
        }
    }
}
