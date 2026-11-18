//! Direct port calls, port homes, classic port birth and datagrams on the active slot.

use crate::process_kernel::*;

#[cfg(feature = "beam")]
impl<'scope> ActiveBeamKernelResidentScope<'scope> {
    pub(crate) fn classic_datagram_home(&self) -> Option<&dreamvm_node_substrate::HostOpSender> {
        self.classic_datagram_home
            .as_ref()
            .map(LazyHostOpSender::get)
    }

    pub(crate) fn prepare_emulator_report_message(
        &self,
        recipe: dreamvm_nif::EncodeRecipe,
    ) -> Result<dreamvm_process::ResidentStagedMessage, ()> {
        prepare_emulator_report_message(self.context.state, recipe)
    }

    /// Advance one selected `inet:controlling_process/2` transaction.
    ///
    /// Each call inspects at most one mailbox candidate. Matching messages
    /// publish RECEIVE before committing their exact removal, then enter the
    /// common selected send transaction with the same paused source, ack, and
    /// final trap. An empty scan publishes the rootless target grant unless a
    /// queued TCP closed notification was forwarded during the scan, in which
    /// case the old owner finishes passively after the complete matching
    /// prefix has been forwarded.
    pub(crate) fn drive_running_selected_inet_control(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        port_table: &dreamvm_port::PortTable,
        mut pending: crate::task::PendingResidentInetControl,
    ) -> RunningResidentInetControlSettlement {
        use crate::task::{
            PendingResidentInetControlForward, PendingResidentReceiveTrace, PendingResidentSend,
        };
        use dreamvm_interp::SelectedSendFailure as Failure;
        use dreamvm_process::ResidentInetControlMailboxPreparation as Preparation;

        if self.process().has_pending_fatal_exit() {
            return RunningResidentInetControlSettlement::SignalFirst(pending);
        }
        if pending.forward.is_none() {
            let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
            let root_plan = RootCountPlan::running(
                self.process(),
                &task.interp,
                x_extent,
                y_extent,
                task.parked_apply_task(),
            );
            let identity_domain = self.identity_domain().clone();
            let term_context = dreamvm_process::ProcessTermContext::new(heap_scope);
            let source = pending.source.as_ref();
            let mut detach_retirement = None;
            let prepared = self.with_running_root_inventory(
                task,
                x_extent,
                y_extent,
                root_plan,
                |term_lease, inventory| {
                    inventory.prepare_next_exact_resident_inet_control_message(
                        &term_context,
                        term_lease,
                        source,
                        &identity_domain,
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
            let prepared = match prepared {
                Ok(step) => {
                    let _physical_work_performed = step.work_performed;
                    step.result
                }
                Err(_) => return RunningResidentInetControlSettlement::Fatal(Failure::Detach),
            };
            match prepared {
                Ok(Preparation::Empty) => {
                    if pending.saw_tcp_closed {
                        self.install_running_inet_control_final_wait(pending.final_trap);
                        let result = pending.source.finish_passive(
                            dreamvm_resources::inet_control::SelectedInetControlResult::Ok,
                        );
                        pending.ack.complete(result);
                        return RunningResidentInetControlSettlement::Wait;
                    }
                    let route = match self
                        .context
                        .state
                        .prepare_resident_delivery_route(&pending.new_owner)
                    {
                        Ok(Some(route)) => route,
                        Ok(None) => {
                            self.install_running_inet_control_final_wait(pending.final_trap);
                            drop(
                                dreamvm_resources::inet_control::SelectedInetControlGrant::new(
                                    pending.source,
                                    pending.ack,
                                ),
                            );
                            return RunningResidentInetControlSettlement::Wait;
                        }
                        Err(()) => {
                            return RunningResidentInetControlSettlement::Retry(pending);
                        }
                    };
                    let owner_link = match pending.source.canonical_port() {
                        Some(port) => match port_table.prepare_classic_owner_link_transfer(
                            port,
                            pending.source.old_owner(),
                            &pending.new_owner,
                        ) {
                            Ok(transfer) => Some(transfer),
                            Err(dreamvm_port::PortIdentityError::Storage) => {
                                return RunningResidentInetControlSettlement::Retry(pending);
                            }
                            Err(_) => {
                                self.install_running_inet_control_final_wait(pending.final_trap);
                                let result = pending.source.finish_passive(
                                    dreamvm_resources::inet_control::SelectedInetControlResult::Error(
                                        dreamvm_resources::inet_control::SelectedInetControlError::Einval,
                                    ),
                                );
                                pending.ack.complete(result);
                                return RunningResidentInetControlSettlement::Wait;
                            }
                        },
                        None => None,
                    };
                    let grant = dreamvm_resources::inet_control::SelectedInetControlGrant::new(
                        pending.source,
                        pending.ack,
                    )
                    .with_owner_link(owner_link);
                    let delivery = match route.prepare_inet_control_owner_grant(grant) {
                        Ok(delivery) => delivery,
                        Err((_route, grant)) => {
                            let (source, ack) = grant.into_parts();
                            pending.source = source;
                            pending.ack = ack;
                            return RunningResidentInetControlSettlement::Retry(pending);
                        }
                    };
                    if let Err(incident) = {
                        self.install_running_inet_control_final_wait(pending.final_trap);
                        dreamvm_process::commit_prepared_resident_signal_delivery(
                            &mut self.context,
                            delivery,
                        )
                    } {
                        crate::host_attachment::retire_panic_contained(incident);
                    }
                    return RunningResidentInetControlSettlement::Wait;
                }
                Ok(Preparation::Advanced) => {
                    return RunningResidentInetControlSettlement::Retry(pending);
                }
                Ok(Preparation::Forward {
                    removal,
                    message,
                    trace,
                    saw_tcp_closed,
                }) => {
                    let trace = trace.and_then(|(event_message, token)| {
                        let vm = self
                            .vm_registries
                            .expect("an active selected inet transfer retains exact VM registries");
                        dreamvm_bif_erlang::seq_trace::prepare_selected_receive_event(
                            vm,
                            &self.process().pid,
                            event_message,
                            token,
                        )
                        .map(|(tracer, recipe)| PendingResidentReceiveTrace::new(tracer, recipe))
                    });
                    pending.forward = Some(PendingResidentInetControlForward {
                        removal,
                        message,
                        trace,
                    });
                    pending.saw_tcp_closed |= saw_tcp_closed;
                }
                Err(
                    dreamvm_process::ResidentInetControlMailboxPreparationFailure::ColdState(_)
                    | dreamvm_process::ResidentInetControlMailboxPreparationFailure::Detach(_),
                ) => return RunningResidentInetControlSettlement::Retry(pending),
                Err(
                    dreamvm_process::ResidentInetControlMailboxPreparationFailure::Candidate(_)
                    | dreamvm_process::ResidentInetControlMailboxPreparationFailure::Term(_)
                    | dreamvm_process::ResidentInetControlMailboxPreparationFailure::Projection(_),
                ) => {
                    return RunningResidentInetControlSettlement::Fatal(Failure::Detach);
                }
            }
        }

        let mut forward = pending
            .forward
            .take()
            .expect("one prepared inet forward retains its exact source");
        if let Some(trace) = forward.trace.take() {
            let (tracer, recipe) = trace.into_parts();
            match self.context.state.prepare_resident_delivery_route(&tracer) {
                Ok(Some(route)) => {
                    let delivery = match route.prepare_seq_trace_receive(recipe) {
                        Ok(delivery) => delivery,
                        Err(failure) => {
                            forward.trace = Some(PendingResidentReceiveTrace::new(
                                tracer,
                                failure.into_recipe(),
                            ));
                            pending.forward = Some(forward);
                            return RunningResidentInetControlSettlement::Retry(pending);
                        }
                    };
                    if let Err(incident) = dreamvm_process::commit_prepared_resident_signal_delivery(
                        &mut self.context,
                        delivery,
                    ) {
                        crate::host_attachment::retire_panic_contained(incident);
                        return RunningResidentInetControlSettlement::Fatal(Failure::Publication);
                    }
                }
                Ok(None) => {
                    drop(PendingResidentReceiveTrace::new(tracer, recipe));
                }
                Err(()) => {
                    forward.trace = Some(PendingResidentReceiveTrace::new(tracer, recipe));
                    pending.forward = Some(forward);
                    return RunningResidentInetControlSettlement::Retry(pending);
                }
            }
        }

        self.with_resident_ops(heap_scope, |residents| {
            residents.commit_exact_current_inet_control_forward(forward.removal);
        });
        let target = pending.new_owner.clone();
        RunningResidentInetControlSettlement::Send(PendingResidentSend::inet_control_owned(
            target,
            forward.message,
            pending,
        ))
    }

    /// Restore the exact final inet wait while the old-owner lease is active.
    ///
    /// This write is allocation-free and precedes every action that can settle
    /// the acknowledgement or publish/drop the target grant. The caller's
    /// task still retains the running root inventory, so no later seat lookup
    /// can reject after the provider owner became externally visible.
    pub(crate) fn install_running_inet_control_final_wait(
        &mut self,
        future: dreamvm_process::TrapFuture,
    ) {
        assert!(
            self.process().pending_trap.is_none(),
            "one running inet transfer owns one displaced final wait"
        );
        self.process_mut().pending_trap = Some(future);
        self.process_mut().status = ProcessStatus::TrapWaiting;
    }

    /// Detach, decode, invoke, and build one selected `port_control/3`
    /// transaction under the running slot's single root inventory.
    #[allow(
        clippy::too_many_arguments,
        reason = "the caller heap, port lease and decoded control operands retain independent scoped authority"
    )]
    fn build_running_selected_port_control<'table>(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        request: &dreamvm_interp::ResidentPortSettlementRequest,
        port_table: &'table mut dreamvm_port::PortTable,
        port: dreamvm_term::Port,
        operation: u32,
        data_argument: usize,
    ) -> Result<RunningSelectedPortControlBuild<'table>, dreamvm_interp::ResidentStatelessBifFailure>
    {
        use dreamvm_gc::ProcessRegionTermBuildPreparationFailure as PreparationFailure;
        use dreamvm_interp::ResidentStatelessBifFailure;
        use dreamvm_port::{ResidentPortCallError, ResidentPortControlError};

        let atom_table = self.context.state.arc_atom_table();
        let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
        let root_plan = RootCountPlan::running(
            self.process(),
            &task.interp,
            x_extent,
            y_extent,
            task.parked_apply_task(),
        );
        let source = task
            .interp
            .prepare_direct_port_argument_detach(request, data_argument)?;
        let mut detach_retirement = None;
        let built = self.with_running_root_inventory(
            task,
            x_extent,
            y_extent,
            root_plan,
            |term_lease, inventory| {
                let source = source.detach(heap_scope, term_lease, &mut detach_retirement)?;
                let decoded = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    dreamvm_port::decode_owned_port_iodata(source)
                }));
                let data = match decoded {
                    Ok(Ok(data)) => data,
                    Ok(Err(
                        ResidentPortCallError::NoProc
                        | ResidentPortCallError::Badarg
                        | ResidentPortCallError::Notsup,
                    )) => {
                        return Err(ResidentStatelessBifFailure::Dispatch);
                    }
                    Ok(Err(ResidentPortCallError::SystemLimit)) => {
                        return Err(ResidentStatelessBifFailure::TerminalInstall);
                    }
                    Err(payload) => {
                        crate::host_attachment::retire_panic_contained(payload);
                        return Err(ResidentStatelessBifFailure::TerminalInstall);
                    }
                };
                let (output, control_effect, binary_reply) =
                    if operation == u32::from(b'p') || operation == u32::from(b'f') {
                        let control = port_table
                            .prepare_tracer_control(&port, operation)
                            .map_err(|failure| match failure {
                                ResidentPortControlError::Badarg => {
                                    ResidentStatelessBifFailure::Dispatch
                                }
                                ResidentPortControlError::SystemLimit => {
                                    ResidentStatelessBifFailure::TerminalInstall
                                }
                            })?
                            .ok_or(ResidentStatelessBifFailure::Dispatch)?;
                        let mut reply = Vec::new();
                        reply
                            .try_reserve_exact(control.reply_bytes().len())
                            .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                        reply.extend_from_slice(control.reply_bytes());
                        {
                            let binary = control.binary_reply();
                            (
                                reply,
                                RunningSelectedPortControlEffect::Tracer(control),
                                binary,
                            )
                        }
                    } else {
                        let mut control = port_table
                            .prepare_inet_driver_control(&port, operation, &data)
                            .map_err(|failure| match failure {
                                ResidentPortControlError::Badarg => {
                                    ResidentStatelessBifFailure::Dispatch
                                }
                                ResidentPortControlError::SystemLimit => {
                                    ResidentStatelessBifFailure::TerminalInstall
                                }
                            })?
                            .ok_or(ResidentStatelessBifFailure::Dispatch)?;
                        let reply = control.take_reply();
                        (
                            reply,
                            RunningSelectedPortControlEffect::Inet(control),
                            false,
                        )
                    };
                // inet_drv leaves PORT_CONTROL_FLAG_BINARY clear, so its
                // private `prim_inet:ctl_cmd/3` protocol consumes a byte list.
                // trace_ip_drv sets that flag and keeps the binary shape.
                let plan = PreparedTermBuildPlan::build(0, move |builder, roots| {
                    if !roots.is_empty() {
                        return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                    }
                    let value = if binary_reply {
                        builder.binary(OwnedBinaryBytes::from_vec(output))?
                    } else {
                        let mut list = builder.nil()?;
                        for byte in output.iter().rev() {
                            let head = builder.signed_integer(i64::from(*byte))?;
                            list = builder.cons(head, list)?;
                        }
                        list
                    };
                    builder.select_result(value)
                })
                .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;

                let mut retained_zero_roots = None;
                let prepared = heap_scope.prepare_term_build_with_pins(
                    term_lease,
                    plan,
                    Vec::new(),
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
                    Err(PreparationFailure::Inventory(_)) => {
                        return Err(ResidentStatelessBifFailure::RootInventory);
                    }
                    Err(
                        PreparationFailure::TermDomain(_)
                        | PreparationFailure::Pins(_)
                        | PreparationFailure::Plan(_)
                        | PreparationFailure::RootScratchAllocationFailure
                        | PreparationFailure::EncodeFenced,
                    ) => return Err(ResidentStatelessBifFailure::TerminalInstall),
                };
                let retained_zero_roots = retained_zero_roots
                    .expect("selected port control admits its one running inventory");
                let commit = prepared
                    .build()
                    .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                let (built, _objects, _words, retirement_incident) = commit.into_parts();
                drop(retained_zero_roots);
                Ok(RunningSelectedPortControlBuild {
                    result: RunningResidentStatelessBuild {
                        built,
                        retirement_incident,
                    },
                    control_effect,
                })
            },
        );
        if let Some(cancellation) = detach_retirement.take() {
            task.interp.retain_resident_code_mutation_retirement(
                dreamvm_interp::ResidentCodeMutationRetirement::DetachCancellation(cancellation),
            );
        }
        built.map_err(|_| ResidentStatelessBifFailure::RootInventory)?
    }

    /// Build a private inet control reply that requires no host effect.
    fn build_running_selected_inet_control_reply(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        reply: SelectedInetControlReply,
    ) -> Result<RunningResidentStatelessBuild, dreamvm_interp::ResidentStatelessBifFailure> {
        use dreamvm_interp::ResidentStatelessBifFailure;

        let plan = PreparedTermBuildPlan::build(0, move |builder, roots| {
            if !roots.is_empty() {
                return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
            }
            let mut list = builder.nil()?;
            for byte in reply.as_bytes().iter().rev() {
                let head = builder.small(i64::from(*byte))?;
                list = builder.cons(head, list)?;
            }
            builder.select_result(list)
        })
        .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
        self.build_running_resident_stateless_term(task, heap_scope, plan, Vec::new())
    }

    /// Detach and decode one selected port command after the lexical resident
    /// read has ended, while retaining the running process's sole inventory.
    fn decode_running_selected_port_command(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        request: &dreamvm_interp::ResidentPortSettlementRequest,
        data_argument: usize,
        options_argument: Option<usize>,
    ) -> Result<
        (Vec<u8>, dreamvm_port::ResidentPortCommandPolicy),
        dreamvm_interp::ResidentStatelessBifFailure,
    > {
        use dreamvm_interp::ResidentStatelessBifFailure;
        use dreamvm_port::ResidentPortCallError;

        let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
        let root_plan = RootCountPlan::running(
            self.process(),
            &task.interp,
            x_extent,
            y_extent,
            task.parked_apply_task(),
        );
        let data_source = task
            .interp
            .prepare_direct_port_argument_detach(request, data_argument)?;
        let options_source = options_argument
            .map(|argument| {
                task.interp
                    .prepare_direct_port_argument_detach(request, argument)
            })
            .transpose()?;
        let mut detach_retirement = None;
        let decoded = self.with_running_root_inventory(
            task,
            x_extent,
            y_extent,
            root_plan,
            |term_lease, _inventory| {
                let data_source =
                    data_source.detach(heap_scope, term_lease, &mut detach_retirement)?;
                let options_source = options_source
                    .map(|source| source.detach(heap_scope, term_lease, &mut detach_retirement))
                    .transpose()?;

                let decode = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let data = dreamvm_port::decode_owned_port_iodata(data_source)?;
                    let policy = match options_source {
                        Some(source) => dreamvm_port::decode_owned_port_command_policy(source)?,
                        None => dreamvm_port::ResidentPortCommandPolicy::default(),
                    };
                    Ok::<_, ResidentPortCallError>((data, policy))
                }));
                match decode {
                    Ok(Ok(decoded)) => Ok(decoded),
                    Ok(Err(
                        ResidentPortCallError::NoProc
                        | ResidentPortCallError::Badarg
                        | ResidentPortCallError::Notsup,
                    )) => Err(ResidentStatelessBifFailure::Dispatch),
                    Ok(Err(ResidentPortCallError::SystemLimit)) => {
                        Err(ResidentStatelessBifFailure::TerminalInstall)
                    }
                    Err(payload) => {
                        crate::host_attachment::retire_panic_contained(payload);
                        Err(ResidentStatelessBifFailure::TerminalInstall)
                    }
                }
            },
        );
        if let Some(cancellation) = detach_retirement.take() {
            task.interp.retain_resident_code_mutation_retirement(
                dreamvm_interp::ResidentCodeMutationRetirement::DetachCancellation(cancellation),
            );
        }
        decoded.map_err(|_| ResidentStatelessBifFailure::RootInventory)?
    }

    /// Decode one private port-command argument under the running inventory.
    /// A valid source with invalid content stays distinct from installation
    /// refusal, so the caller can return OTP's raw sentinel atom in order.
    fn decode_running_selected_port_argument<T>(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        request: &dreamvm_interp::ResidentPortSettlementRequest,
        argument: usize,
        decode: impl FnOnce(dreamvm_term::OwnedTerm) -> Result<T, dreamvm_port::ResidentPortCallError>,
    ) -> Result<
        Result<T, dreamvm_port::ResidentPortCallError>,
        dreamvm_interp::ResidentStatelessBifFailure,
    > {
        use dreamvm_interp::ResidentStatelessBifFailure;
        use dreamvm_port::ResidentPortCallError;

        let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
        let root_plan = RootCountPlan::running(
            self.process(),
            &task.interp,
            x_extent,
            y_extent,
            task.parked_apply_task(),
        );
        let source = task
            .interp
            .prepare_direct_port_argument_detach(request, argument)?;
        let mut detach_retirement = None;
        let decoded = self.with_running_root_inventory(
            task,
            x_extent,
            y_extent,
            root_plan,
            |term_lease, _inventory| {
                let source = source.detach(heap_scope, term_lease, &mut detach_retirement)?;
                match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| decode(source))) {
                    Ok(Err(ResidentPortCallError::SystemLimit)) => {
                        Err(ResidentStatelessBifFailure::TerminalInstall)
                    }
                    Ok(result) => Ok(result),
                    Err(payload) => {
                        crate::host_attachment::retire_panic_contained(payload);
                        Err(ResidentStatelessBifFailure::TerminalInstall)
                    }
                }
            },
        );
        if let Some(cancellation) = detach_retirement.take() {
            task.interp.retain_resident_code_mutation_retirement(
                dreamvm_interp::ResidentCodeMutationRetirement::DetachCancellation(cancellation),
            );
        }
        decoded.map_err(|_| ResidentStatelessBifFailure::RootInventory)?
    }

    fn finish_running_selected_port_error(
        &self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        pending_request: &mut PendingSelectedPortRequest,
        reason: &'static str,
    ) -> Result<RunningSelectedPortSettlement, dreamvm_interp::ResidentStatelessBifFailure> {
        let atom = self
            .context
            .state
            .atom_table()
            .intern(reason)
            .map_err(|_| dreamvm_interp::ResidentStatelessBifFailure::TerminalInstall)?;
        finish_running_selected_port_atom(task, heap_scope, pending_request, &atom)
    }

    /// Assemble a launch map into the same VM's immutable cache ownership.
    pub(crate) fn build_config_fd_launch_map(
        &self,
        task: &mut crate::Task,
        owned: &mut Option<Vec<OwnedTerm>>,
        plan: &mut Option<PreparedTermBuildPlan>,
    ) -> Result<(OwnedTerm, bool), dreamvm_interp::ResidentStatelessBifFailure> {
        use dreamvm_gc::{
            ProcessRecoverableOwnedTermBuildFailure as Build,
            ProcessRegionOwnedTermTermBuildPreparationFailure as Preparation,
        };
        use dreamvm_interp::ResidentStatelessBifFailure as Failure;
        let lease = self.context.state.term_domain_lease();
        let mut heap =
            dreamvm_gc::ProcessHeap::new_in_term_domain(lease).map_err(
                |failure| match failure {
                    dreamvm_term::RegionSetOwnerBuildRejection::AllocationFailure => {
                        Failure::HolderAllocation
                    }
                    _ => Failure::TerminalInstall,
                },
            )?;
        let atoms = self.context.state.arc_atom_table();
        let mut detach_retirement = None;
        let built = heap.with_term_scope(|mut scope| {
            let installer = scope.prepare_guarded_owned_term_term_build(lease, owned, plan,
                |atom: erly_symbols::Atom| atoms.intern(atom.as_str()),
                |_| Ok::<_, core::convert::Infallible>(dreamvm_gc::Rootset::with_capacity(0)))
                .map_err(|failure| match failure {
                    Preparation::RootScratchAllocationFailure => Failure::HolderAllocation,
                    Preparation::Build(dreamvm_term::OwnedTermTermBuildPreparationRejection::OwnedTerm(
                        dreamvm_term::OwnedTermImportBatchPreparationRejection::Storage))
                    | Preparation::Build(dreamvm_term::OwnedTermTermBuildPreparationRejection::Plan(
                        dreamvm_term::TermBuildPlanPreparationRejection::Allocation)) => Failure::HolderAllocation,
                    _ => Failure::TerminalInstall,
                })?;
            match installer.build_owned(&mut detach_retirement) {
                Ok((value, _, _, retired)) => Ok((value, retired)),
                Err(Build::Install { owned: retained, plan: recipe, failure }) => {
                    *owned = Some(retained);
                    *plan = Some(recipe);
                    Err(if !failure.retirement_incident && matches!(failure.rejection,
                        dreamvm_term::RegionSetFragmentInstallRejection::AllocationFailure
                        | dreamvm_term::RegionSetFragmentInstallRejection::Capacity
                        | dreamvm_term::RegionSetFragmentInstallRejection::YoungBinaryVHeapAccountingOverflow) {
                        Failure::HolderAllocation
                    } else { Failure::TerminalInstall })
                }
                Err(Build::Detach { .. } | Build::Publication { .. }) => Err(Failure::TerminalInstall),
            }
        });
        if let Some(cancellation) = detach_retirement.take() {
            task.interp.retain_resident_code_mutation_retirement(
                dreamvm_interp::ResidentCodeMutationRetirement::DetachCancellation(cancellation),
            );
        }
        built
    }

    #[cfg(feature = "beam")]
    pub(crate) fn settle_running_primitive_port_connect(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        table: &mut dreamvm_port::PortTable,
        mut pending: crate::primitive_port_connect::PendingResidentPrimitivePortConnect,
    ) -> RunningResidentMaterialization<
        crate::primitive_port_connect::PendingResidentPrimitivePortConnect,
        dreamvm_interp::ResidentStatelessBifFailure,
    > {
        use crate::primitive_port_connect::{
            PrimitiveConnectCall as Call, PrimitiveConnectPhase as Phase,
        };
        use dreamvm_interp::ResidentStatelessBifFailure as Failure;
        let outcome = (|| -> Result<(), Failure> {
            let Phase::Completed(outcome) = &pending.phase else {
                return Ok(());
            };
            if let Call::Bang {
                request,
                containment,
                ..
            } = &mut pending.call
            {
                let original = request.as_ref().ok_or(Failure::StaleRequest)?;
                let terms = dreamvm_process::ProcessTermContext::new(heap_scope);
                let result = task
                    .interp
                    .prepare_selected_send_completion(
                        original,
                        &terms,
                        self.context.state.atom_table(),
                    )
                    .map_err(|_| Failure::StaleRequest)?;
                if outcome.accepted {
                    let prepared = pending.prepared.as_mut().ok_or(Failure::StaleRequest)?;
                    prepared.finish_target_outcome(outcome);
                    let _ = prepared.finish_target_publication(table);
                }
                let original = request.take().expect("same original bang completion");
                let containment = containment.take().expect("same original bang containment");
                match self.finish_selected_beam_send_after_publication(
                    task,
                    heap_scope,
                    original,
                    result,
                    containment,
                ) {
                    RunningResidentSendSettlement::Installed(_) => {}
                    RunningResidentSendSettlement::Fatal(_) => return Err(Failure::Dispatch),
                    RunningResidentSendSettlement::Retry(_)
                    | RunningResidentSendSettlement::PrimitivePortConnect(_)
                    | RunningResidentSendSettlement::PortHome(_) => {
                        unreachable!("one accepted bang terminal does not prepare another send")
                    }
                }
                let Phase::Completed(mut outcome) =
                    std::mem::replace(&mut pending.phase, Phase::Running)
                else {
                    unreachable!("same completed bang outcome");
                };
                pending.phase = Phase::Published(outcome.incident.take());
                return Ok(());
            }
            let Call::Bif(Some(request)) = &pending.call else {
                return Err(Failure::Dispatch);
            };
            if outcome.accepted {
                let atom = self
                    .context
                    .state
                    .atom_table()
                    .intern("true")
                    .map_err(|_| Failure::TerminalInstall)?;
                let word = task
                    .interp
                    .prepare_direct_port_atom_return(heap_scope, &atom)?;
                pending
                    .prepared
                    .as_mut()
                    .ok_or(Failure::StaleRequest)?
                    .finish_target_outcome(outcome);
                let Call::Bif(request) = &mut pending.call else {
                    unreachable!("qualified BIF request");
                };
                let original = request.take().expect("same original request");
                let armed = match task.interp.arm_direct_port_call(original) {
                    Ok(armed) => armed,
                    Err((error, original)) => {
                        *request = Some(original);
                        return Err(error);
                    }
                };
                // The token is borrowed here and retires only after this lease.
                let _ = pending
                    .prepared
                    .as_mut()
                    .expect("original accepted token")
                    .finish_target_publication(table);
                task.interp.finish_direct_port_return_word(armed, word);
            } else {
                let (module, function, arity) =
                    task.interp.direct_port_exception_origin(request)?;
                let mut selected = Vec::new();
                selected
                    .try_reserve_exact(arity)
                    .map_err(|_| Failure::TerminalInstall)?;
                for index in 0..arity {
                    selected.push(
                        task.interp
                            .prepare_direct_port_argument_pin(request, index)?
                            .pin(heap_scope)?,
                    );
                }
                let (exception, incident) = self.build_running_selected_exception(
                    task,
                    heap_scope,
                    dreamvm_bif_traits::ExceptionSpec::Badarg,
                    None,
                    selected,
                    module,
                    function,
                    arity,
                    false,
                    false,
                )?;
                let Call::Bif(request) = &mut pending.call else {
                    unreachable!("qualified BIF request");
                };
                let original = request.take().expect("original refused request");
                let armed = match task.interp.arm_direct_port_call(original) {
                    Ok(armed) => armed,
                    Err((error, original)) => {
                        *request = Some(original);
                        report_running_resident_stateless_build_retirement(
                            incident,
                            "primitive-port-connect",
                        );
                        return Err(error);
                    }
                };
                task.interp.finish_direct_port_exception(armed, exception);
                report_running_resident_stateless_build_retirement(
                    incident,
                    "primitive-port-connect",
                );
            }
            let Phase::Completed(mut outcome) =
                std::mem::replace(&mut pending.phase, Phase::Running)
            else {
                unreachable!("same completed outcome");
            };
            pending.phase = Phase::Published(outcome.incident.take());
            Ok(())
        })();
        match outcome {
            Ok(()) | Err(Failure::RootInventory | Failure::TerminalInstall) => {
                RunningResidentMaterialization::Retry(pending)
            }
            Err(failure) => {
                task.pending_resident_materialization.set(Some(
                    crate::task::PendingResidentMaterialization::PrimitivePortConnect(pending),
                ));
                RunningResidentMaterialization::Fatal(failure)
            }
        }
    }

    /// Publish one retained classic failure using its original call frame.
    /// Error atoms are values; raised failures retain the selected rich frame.
    fn settle_running_bang_port_home(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        table: &mut dreamvm_port::PortTable,
        mut pending: crate::port_home_operation::PendingResidentPortHome,
    ) -> RunningResidentMaterialization<
        crate::port_home_operation::PendingResidentPortHome,
        dreamvm_interp::ResidentStatelessBifFailure,
    > {
        use crate::port_home_operation::PortHomePhase as Phase;
        use dreamvm_interp::ResidentStatelessBifFailure as Failure;
        use dreamvm_node_substrate::selected_port_home::SelectedPortHomeResult as ResultSource;
        use dreamvm_port::{ResidentPortSettlementPlan as Plan, SelectedPortWriteOutcome as Write};
        use dreamvm_resources::native_trap::SelectedTrapAdmission as Admission;
        let Phase::Completed(completion) = &mut pending.phase else {
            return RunningResidentMaterialization::Retry(pending);
        };
        if completion.incident.is_some() {
            return RunningResidentMaterialization::Retry(pending);
        }
        let bang = pending.bang.as_mut().expect("one original bang caller");
        let original = bang.request.as_ref().expect("one original bang request");
        if matches!(completion.result, ResultSource::BusySend(_)) {
            use dreamvm_node_substrate::selected_port_home::SelectedPortSendBusyWait as Wait;
            let resume = match task.interp.selected_busy_port_send_resume(original) {
                Ok(resume) => resume,
                Err(_) => {
                    task.pending_resident_materialization.set(Some(
                        crate::task::PendingResidentMaterialization::PortHome(pending),
                    ));
                    return RunningResidentMaterialization::Fatal(Failure::StaleRequest);
                }
            };
            let observation =
                match table.prepare_port_busy_suspend(&self.process().pid, &pending.port) {
                    Ok(observation) => observation,
                    Err(_) => return RunningResidentMaterialization::Retry(pending),
                };
            let ResultSource::BusySend(wait) =
                std::mem::replace(&mut completion.result, ResultSource::IncidentOnly)
            else {
                unreachable!("the original busy disposition was qualified")
            };
            let future: dreamvm_error::TrapFuture = match wait {
                Wait::Drain(drain) => Box::pin(async move {
                    drain.await;
                    dreamvm_error::TrapCompletion::Resume(Box::new(BusyPortSendResume(resume)))
                }),
                Wait::Resume(future) => future,
            };
            if let Err(future) = self.install_pending_direct_process_bif_trap(&task.pid, future) {
                completion.result = ResultSource::BusySend(Wait::Resume(future));
                return RunningResidentMaterialization::Retry(pending);
            }
            task.interp.park_selected_busy_port_send(original);
            let process = self.process_mut();
            process.busy_port_wait = Some(dreamvm_error::BusyPortWait::Send(resume));
            process.synchronous_port_call = false;
            observation.commit();
            let _ = bang.request.take();
            let containment = bang
                .containment
                .take()
                .expect("same busy-attempt containment");
            let outcome =
                self.finish_selected_beam_send_postpublication(task, heap_scope, containment);
            if matches!(outcome, RunningResidentSendSettlement::Fatal(_)) {
                task.pending_resident_materialization.set(Some(
                    crate::task::PendingResidentMaterialization::PortHome(pending),
                ));
                return RunningResidentMaterialization::Fatal(Failure::Dispatch);
            }
            return RunningResidentMaterialization::Retry(pending);
        }
        // Preserve the original admission decision, rather than interpreting
        // the eventual return word as proof that a send was accepted.
        let busy = matches!(&completion.result,
            ResultSource::Call(Ok(source)) if matches!(source.plan(), Plan::Bool(false)));
        // Preparing the original message result leaves its caller roots intact.
        let result = {
            let terms = dreamvm_process::ProcessTermContext::new(heap_scope);
            let result = if busy {
                task.interp.prepare_selected_send_atom_completion(
                    original,
                    &terms,
                    self.context.state.atom_table(),
                    "nosuspend",
                )
            } else {
                task.interp.prepare_selected_send_completion(
                    original,
                    &terms,
                    self.context.state.atom_table(),
                )
            };
            match result {
                Ok(result) => result,
                Err(_) => return RunningResidentMaterialization::Retry(pending),
            }
        };
        let writer = match &mut completion.result {
            ResultSource::Call(Ok(source))
                if matches!(
                    source.plan(),
                    Plan::Write {
                        outcome: Write::Command(Admission::Trap(_))
                            | Write::Return(Admission::Trap(_)),
                        ..
                    }
                ) =>
            {
                Some(source)
            }
            _ => None,
        };
        let trapped = if let Some(source) = writer {
            let (outcome, suspended, return_role) =
                source.take_write().expect("same accepted writer");
            let future = match outcome {
                Write::Command(Admission::Trap(completion)) => {
                    // This is the existing lexical send return recipe. The
                    // accepted host completion is awaited exactly once.
                    let return_message = bang.sources[1].clone();
                    Box::pin(async move {
                        let _completion = completion.await;
                        let recipe = match return_message {
                            Some(message) => dreamvm_error::resume::return_owned(message),
                            None => dreamvm_error::resume::return_build(|builder| {
                                let value = builder.atom(erly_symbols::Atom::known("ok"))?;
                                builder.select_result(value)
                            }),
                        };
                        dreamvm_error::TrapCompletion::Resume(recipe)
                    }) as dreamvm_error::TrapFuture
                }
                Write::Return(Admission::Trap(future)) => future,
                _ => unreachable!("qualified accepted writer retains its trap"),
            };
            if let Err(future) = self.install_pending_direct_process_bif_trap(&task.pid, future) {
                // The transformed return recipe is now the same sole writer
                // source. Retrying installation never wraps or polls it again.
                source.restore_write(
                    Write::Return(Admission::Trap(future)),
                    suspended,
                    return_role,
                );
                return RunningResidentMaterialization::Retry(pending);
            }
            true
        } else {
            false
        };
        let original = bang.request.take().expect("same original bang terminal");
        let containment = bang
            .containment
            .take()
            .expect("same original trace containment");
        let settlement = if trapped {
            self.process_mut()
                .push_saved_call(dreamvm_process::SavedCallEvent::Send);
            task.interp.complete_selected_send_trap(original);
            self.finish_selected_beam_send_postpublication(task, heap_scope, containment)
        } else if busy {
            task.interp.complete_selected_send(original, result);
            self.finish_selected_beam_send_postpublication(task, heap_scope, containment)
        } else {
            self.finish_selected_beam_send_after_publication(
                task,
                heap_scope,
                original,
                result,
                containment,
            )
        };
        if matches!(settlement, RunningResidentSendSettlement::Fatal(_)) {
            task.pending_resident_materialization.set(Some(
                crate::task::PendingResidentMaterialization::PortHome(pending),
            ));
            return RunningResidentMaterialization::Fatal(Failure::Dispatch);
        }
        // Completed input and immutable return sources leave only postlease.
        RunningResidentMaterialization::Retry(pending)
    }

    pub(crate) fn settle_running_port_home(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        table: &mut dreamvm_port::PortTable,
        mut pending: crate::port_home_operation::PendingResidentPortHome,
    ) -> RunningResidentMaterialization<
        crate::port_home_operation::PendingResidentPortHome,
        dreamvm_interp::ResidentStatelessBifFailure,
    > {
        use crate::port_home_operation::PortHomePhase as Phase;
        use dreamvm_interp::ResidentStatelessBifFailure as Failure;
        use dreamvm_node_substrate::selected_port_home::SelectedPortHomeResult as ResultSource;
        use dreamvm_port::{
            ResidentPortBuildPlan as Build, ResidentPortSettlementPlan as Plan,
            SelectedPortWriteOutcome as Write,
        };
        use dreamvm_resources::native_trap::SelectedTrapAdmission as Admission;
        if pending.link_trace.is_some() {
            return RunningResidentMaterialization::Retry(pending);
        }
        if !pending.validates(&task.interp) {
            task.pending_resident_materialization.set(Some(
                crate::task::PendingResidentMaterialization::PortHome(pending),
            ));
            return RunningResidentMaterialization::Fatal(Failure::StaleRequest);
        }
        if pending.bang.is_some() {
            return self.settle_running_bang_port_home(task, heap_scope, table, pending);
        }
        let Phase::Completed(completion) = &pending.phase else {
            return RunningResidentMaterialization::Retry(pending);
        };
        if completion.incident.is_some() {
            return RunningResidentMaterialization::Retry(pending);
        }
        if matches!(completion.result, ResultSource::BusyCommand { .. }) {
            use dreamvm_node_substrate::selected_port_home::{
                SelectedPortCommandExecution, SelectedPortHomeCall, SelectedPortHomeRequest,
                SelectedPortSendBusyWait as Wait,
            };
            let request = pending
                .request
                .as_ref()
                .expect("same original command frame");
            let resume = dreamvm_error::BusyPortCommandResumeRequest::new(request.resume_ip());
            let observation =
                match table.prepare_port_busy_suspend(&self.process().pid, &pending.port) {
                    Ok(observation) => observation,
                    Err(_) => return RunningResidentMaterialization::Retry(pending),
                };
            let Phase::Completed(completion) = &mut pending.phase else {
                unreachable!("same completed busy source");
            };
            let ResultSource::BusyCommand { wait, call } =
                std::mem::replace(&mut completion.result, ResultSource::IncidentOnly)
            else {
                unreachable!("same qualified command");
            };
            let future: dreamvm_error::TrapFuture = match wait {
                Wait::Drain(drain) => Box::pin(async move {
                    drain.await;
                    dreamvm_error::TrapCompletion::Resume(Box::new(BusyPortCommandResume(resume)))
                }),
                Wait::Resume(future) => future,
            };
            if let Err(future) = self.install_pending_direct_process_bif_trap(&task.pid, future) {
                completion.result = ResultSource::BusyCommand {
                    wait: Wait::Resume(future),
                    call,
                };
                return RunningResidentMaterialization::Retry(pending);
            }
            let completion = dreamvm_node_substrate::ResidentHostEffects::bind(
                self.classic_datagram_home()
                    .expect("original command caller ingress")
                    .clone(),
                self.process().pid.clone(),
                self.schedule_directory_generation(),
            );
            assert!(matches!(*call, SelectedPortHomeCall::CommandSource { .. }));
            pending.phase = Phase::BusyCommand(SelectedPortHomeRequest {
                command_execution: SelectedPortCommandExecution::Queued,
                port: pending.port.clone(),
                resume_ip: resume.resume_ip(),
                call: *call,
                completion: completion.into(),
            });
            let process = self.process_mut();
            process.busy_port_wait = Some(dreamvm_error::BusyPortWait::Command(resume));
            process.synchronous_port_call = false;
            observation.commit();
            return RunningResidentMaterialization::Retry(pending);
        }
        enum Terminal {
            Word(dreamvm_term::ExecutionWord),
            Build(RunningResidentStatelessBuild),
            Exception(dreamvm_error::ResidentException, bool),
            Trap,
        }
        let mut missing_link_exit = None;
        let outcome = (|| -> Result<(Terminal, bool), Failure> {
            let request = pending.request.as_ref().ok_or(Failure::StaleRequest)?;
            let atom_table = self.context.state.atom_table();
            let fixed_atom = |task: &mut crate::Task,
                              scope: &mut dreamvm_gc::ProcessTermScope<'_>,
                              atom: &str| {
                let atom = atom_table
                    .intern(atom)
                    .map_err(|_| Failure::TerminalInstall)?;
                task.interp
                    .prepare_direct_port_atom_return(scope, &atom)
                    .map(Terminal::Word)
            };
            if matches!(
                &completion.result,
                ResultSource::Call(Err(dreamvm_port::ResidentPortCallError::NoProc))
            ) && (self.process().flags.trap_exit
                || pending
                    .link
                    .as_ref()
                    .is_some_and(|link| link.live_at_admission))
            {
                // A live-at-admission Port operation replies true even if the
                // target later closes (OTP io.c:port_sig_link). Its original
                // linked EXIT may already have folded before this Home reply.
                // Home close publishes its link cohort before the next callback;
                // slot signal service folds accepted arrivals before this purpose.
                if pending.link.as_ref().is_some_and(|link| link.exit_consumed) {
                    return Ok((fixed_atom(task, heap_scope, "true")?, false));
                }
                let caller = self.process().pid.clone();
                let reason = OwnedTerm::portable_atom(erly_symbols::Atom::known("noproc"));
                missing_link_exit = match self.context.state.prepare_resident_port_exit(
                    &caller,
                    &caller,
                    &pending.port,
                    dreamvm_process::PreparedResidentPortExitReason::Abnormal(&reason),
                ) {
                    dreamvm_process::PreparedResidentPortExit::Ready(delivery) => Some(delivery),
                    dreamvm_process::PreparedResidentPortExit::Retry => {
                        return Err(Failure::TerminalInstall);
                    }
                    dreamvm_process::PreparedResidentPortExit::Missing => {
                        return Err(Failure::StaleRequest);
                    }
                };
                return Ok((fixed_atom(task, heap_scope, "true")?, false));
            }
            let failure = match &completion.result {
                ResultSource::Call(Err(error)) => Some(match error {
                    dreamvm_port::ResidentPortCallError::NoProc => {
                        dreamvm_bif_traits::ExceptionSpec::ErrorName("noproc")
                    }
                    dreamvm_port::ResidentPortCallError::Badarg => {
                        dreamvm_bif_traits::ExceptionSpec::Badarg
                    }
                    dreamvm_port::ResidentPortCallError::Notsup => {
                        dreamvm_bif_traits::ExceptionSpec::ErrorName("notsup")
                    }
                    dreamvm_port::ResidentPortCallError::SystemLimit => {
                        dreamvm_bif_traits::ExceptionSpec::SystemLimit
                    }
                }),
                ResultSource::Call(Ok(source))
                    if matches!(
                        source.plan(),
                        Plan::Write {
                            outcome: Write::Command(Admission::Immediate(
                                dreamvm_port::PortWriteCompletion::Error
                            )),
                            ..
                        }
                    ) =>
                {
                    Some(dreamvm_bif_traits::ExceptionSpec::Badarg)
                }
                ResultSource::Control {
                    result: Err(error), ..
                } => Some(match error {
                    dreamvm_port::ResidentPortControlError::Badarg => {
                        dreamvm_bif_traits::ExceptionSpec::Badarg
                    }
                    dreamvm_port::ResidentPortControlError::SystemLimit => {
                        dreamvm_bif_traits::ExceptionSpec::SystemLimit
                    }
                }),
                _ => None,
            };
            if let Some(spec) = failure {
                let (module, function, arity) =
                    task.interp.direct_port_exception_origin(request)?;
                // erl_bif_port.c returns these private callback sentinels.
                // The loaded erlang wrapper owns their public exceptions.
                if module.as_str() == "erts_internal"
                    && matches!(
                        function.as_str(),
                        "port_command"
                            | "port_connect"
                            | "port_close"
                            | "port_control"
                            | "port_info"
                    )
                {
                    let sentinel = match spec {
                        dreamvm_bif_traits::ExceptionSpec::Badarg => Some("badarg"),
                        dreamvm_bif_traits::ExceptionSpec::ErrorName("notsup") => Some("notsup"),
                        _ => None,
                    };
                    if let Some(sentinel) = sentinel {
                        return Ok((fixed_atom(task, heap_scope, sentinel)?, false));
                    }
                }
                let mut selected = Vec::new();
                selected
                    .try_reserve_exact(arity)
                    .map_err(|_| Failure::TerminalInstall)?;
                for index in 0..arity {
                    selected.push(
                        task.interp
                            .prepare_direct_port_argument_pin(request, index)?
                            .pin(heap_scope)?,
                    );
                }
                let (exception, incident) = self.build_running_selected_exception(
                    task, heap_scope, spec, None, selected, module, function, arity, false, false,
                )?;
                return Ok((Terminal::Exception(exception, incident), false));
            }
            let mut charge_info = false;
            let terminal = match &completion.result {
                ResultSource::Demonitor {
                    options,
                    was_active,
                    ..
                } => fixed_atom(
                    task,
                    heap_scope,
                    if !options.info || *was_active {
                        "true"
                    } else {
                        "false"
                    },
                )?,
                ResultSource::Control {
                    result: Ok(bytes),
                    binary_reply,
                } => {
                    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
                        let value = if *binary_reply {
                            let mut copy = Vec::new();
                            copy.try_reserve_exact(bytes.len())
                                .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                            copy.extend_from_slice(bytes);
                            builder.binary(OwnedBinaryBytes::from_vec(copy))?
                        } else {
                            let mut list = builder.nil()?;
                            for byte in bytes.iter().rev() {
                                let head = builder.small(i64::from(*byte))?;
                                list = builder.cons(head, list)?;
                            }
                            list
                        };
                        builder.select_result(value)
                    })
                    .map_err(|_| Failure::TerminalInstall)?;
                    Terminal::Build(self.build_running_resident_stateless_term(
                        task,
                        heap_scope,
                        plan,
                        Vec::new(),
                    )?)
                }
                ResultSource::Call(Ok(source)) => match source.plan() {
                    Plan::Bool(value) => {
                        fixed_atom(task, heap_scope, if *value { "true" } else { "false" })?
                    }
                    Plan::Atom(atom) => fixed_atom(task, heap_scope, atom.as_str())?,
                    Plan::Argument(index) => Terminal::Word(
                        task.interp
                            .prepare_direct_port_argument_return(request, usize::from(*index))?,
                    ),
                    Plan::Port(port) => {
                        let plan = PreparedTermBuildPlan::build(0, |builder, _| {
                            let value = builder.port(port.clone())?;
                            builder.select_result(value)
                        })
                        .map_err(|_| Failure::TerminalInstall)?;
                        Terminal::Build(self.build_running_resident_stateless_term(
                            task,
                            heap_scope,
                            plan,
                            Vec::new(),
                        )?)
                    }
                    Plan::Ref(reference) => {
                        let plan = PreparedTermBuildPlan::build(0, |builder, _| {
                            let value = builder.reference(reference.clone())?;
                            builder.select_result(value)
                        })
                        .map_err(|_| Failure::TerminalInstall)?;
                        Terminal::Build(self.build_running_resident_stateless_term(
                            task,
                            heap_scope,
                            plan,
                            Vec::new(),
                        )?)
                    }
                    Plan::Build(Build::Ports(ports)) => {
                        let plan = PreparedTermBuildPlan::build(0, |builder, _| {
                            let mut list = builder.nil()?;
                            for port in ports.iter().rev() {
                                let port = builder.port(port.clone())?;
                                list = builder.cons(port, list)?;
                            }
                            builder.select_result(list)
                        })
                        .map_err(|_| Failure::TerminalInstall)?;
                        Terminal::Build(self.build_running_resident_stateless_term(
                            task,
                            heap_scope,
                            plan,
                            Vec::new(),
                        )?)
                    }
                    Plan::Build(Build::Info {
                        snapshot,
                        item,
                        registered_name,
                        monitored_by,
                    }) => {
                        charge_info = snapshot.is_some();
                        let plan = selected_port_info_term_plan(
                            snapshot.as_ref(),
                            *item,
                            registered_name.as_ref(),
                            monitored_by,
                        )?;
                        Terminal::Build(self.build_running_resident_stateless_term(
                            task,
                            heap_scope,
                            plan,
                            Vec::new(),
                        )?)
                    }
                    Plan::Build(Build::Data(dreamvm_port::SelectedPortDataSnapshot::Undefined)) => {
                        fixed_atom(task, heap_scope, "undefined")?
                    }
                    Plan::Build(Build::Data(dreamvm_port::SelectedPortDataSnapshot::Value(
                        value,
                    ))) => {
                        // The original immutable graph remains in this exact holder.
                        // Failed scratch cannot finalize any of its retained manifests.
                        Terminal::Build(self.build_running_owned_value(
                            task,
                            heap_scope,
                            value.clone(),
                        )?)
                    }
                    Plan::Write {
                        outcome:
                            Write::Command(Admission::Trap(_)) | Write::Return(Admission::Trap(_)),
                        ..
                    } => Terminal::Trap,
                    Plan::Write {
                        outcome: Write::Return(Admission::Immediate(value)),
                        ..
                    } => match value {
                        dreamvm_port::SelectedPortWriteReturn::Atom(atom) => {
                            fixed_atom(task, heap_scope, atom.as_str())?
                        }
                        dreamvm_port::SelectedPortWriteReturn::Owned(value) => Terminal::Build(
                            self.build_running_owned_value(task, heap_scope, value.clone())?,
                        ),
                    },
                    Plan::Write {
                        outcome:
                            Write::Command(Admission::Immediate(
                                dreamvm_port::PortWriteCompletion::Success,
                            )),
                        return_role,
                        ..
                    } => match return_role {
                        dreamvm_port::ResidentPortReturnRole::True => {
                            fixed_atom(task, heap_scope, "true")?
                        }
                        dreamvm_port::ResidentPortReturnRole::False => {
                            fixed_atom(task, heap_scope, "false")?
                        }
                        dreamvm_port::ResidentPortReturnRole::Argument(index) => {
                            Terminal::Word(task.interp.prepare_direct_port_argument_return(
                                request,
                                usize::from(*index),
                            )?)
                        }
                        dreamvm_port::ResidentPortReturnRole::Atom => {
                            return Err(Failure::Dispatch);
                        }
                    },
                    Plan::Write {
                        outcome:
                            Write::Command(Admission::Immediate(
                                dreamvm_port::PortWriteCompletion::Error,
                            )),
                        ..
                    } => return Err(Failure::Dispatch),
                    Plan::Effect(_) => return Err(Failure::Dispatch),
                },
                ResultSource::IncidentOnly
                | ResultSource::BusySend(_)
                | ResultSource::BusyCommand { .. } => {
                    return Err(Failure::Dispatch);
                }
                ResultSource::Call(Err(_)) | ResultSource::Control { result: Err(_), .. } => {
                    unreachable!("failed terminals prepared above")
                }
            };
            Ok((terminal, charge_info))
        })();
        let (terminal, charge_info) = match outcome {
            Ok(prepared) => prepared,
            Err(Failure::RootInventory | Failure::TerminalInstall) => {
                return RunningResidentMaterialization::Retry(pending);
            }
            Err(failure) => {
                task.pending_resident_materialization.set(Some(
                    crate::task::PendingResidentMaterialization::PortHome(pending),
                ));
                return RunningResidentMaterialization::Fatal(failure);
            }
        };
        let demonitor = match &pending.phase {
            Phase::Completed(completion) => match &completion.result {
                ResultSource::Demonitor {
                    reference, options, ..
                } => Some((reference, *options)),
                _ => None,
            },
            _ => None,
        };
        let flush = if let Some((reference, options)) = demonitor
            && options.flush
        {
            match self.prepare_running_deferred_monitor_flush(task, std::slice::from_ref(reference))
            {
                Ok(flush) => Some(flush),
                Err(()) => return RunningResidentMaterialization::Retry(pending),
            }
        } else {
            None
        };
        let request = pending
            .request
            .take()
            .expect("prepared Home terminal retains original request");
        let armed = match task.interp.arm_direct_port_call(request) {
            Ok(armed) => armed,
            Err((failure, request)) => {
                pending.request = Some(request);
                task.pending_resident_materialization.set(Some(
                    crate::task::PendingResidentMaterialization::PortHome(pending),
                ));
                return RunningResidentMaterialization::Fatal(failure);
            }
        };
        if let Some(flush) = flush {
            self.commit_running_deferred_monitor_flush(task, flush);
        }
        if let Some((reference, options)) = demonitor {
            self.process_mut()
                .take_selected_port_monitor_origin(reference);
            if options.flush {
                self.with_resident_ops(heap_scope, |residents| {
                    residents.remove_exact_current_delivered_monitor_down(reference)
                });
            }
        }
        match terminal {
            Terminal::Word(word) => task.interp.finish_direct_port_return_word(armed, word),
            Terminal::Build(build) => {
                task.interp
                    .finish_direct_port_return_build(armed, build.built);
                report_running_resident_stateless_build_retirement(
                    build.retirement_incident,
                    "port-home-return",
                );
            }
            Terminal::Exception(exception, incident) => {
                task.interp.finish_direct_port_exception(armed, exception);
                report_running_resident_stateless_build_retirement(incident, "port-home-error");
            }
            Terminal::Trap => {
                let Phase::Completed(completion) = &mut pending.phase else {
                    unreachable!("one original completion");
                };
                let ResultSource::Call(Ok(source)) = &mut completion.result else {
                    unreachable!("one original writer");
                };
                let (outcome, suspended, return_role) =
                    source.take_write().expect("prepared exact writer");
                let (future, command) = match outcome {
                    Write::Command(Admission::Trap(future)) => (future, true),
                    Write::Return(Admission::Trap(future)) => (future, false),
                    _ => unreachable!("prepared writer owns its original trap"),
                };
                if let Err(future) = self.install_pending_direct_process_bif_trap(&task.pid, future)
                {
                    source.restore_write(
                        if command {
                            Write::Command(Admission::Trap(future))
                        } else {
                            Write::Return(Admission::Trap(future))
                        },
                        suspended,
                        return_role,
                    );
                    pending.request = Some(task.interp.disarm_direct_port_call(armed));
                    return RunningResidentMaterialization::Retry(pending);
                }
                task.interp.finish_direct_port_trap(armed);
            }
        }
        if let Some(delivery) = missing_link_exit {
            match dreamvm_process::commit_prepared_resident_port_exit(&mut self.context, delivery) {
                Ok(commit) if commit.must_drain_self() => {
                    self.context.residents.request_self_signal_drain()
                }
                Ok(_) => {}
                Err(incident) => {
                    crate::host_attachment::retire_panic_contained(incident);
                    report_running_resident_stateless_build_retirement(true, "port-link-noproc");
                }
            }
        }
        if charge_info {
            task.interp.charge_resident_stateless_bif_cost(40);
        }
        // Original completion and sources stay seated until postlease retirement.
        RunningResidentMaterialization::Retry(pending)
    }

    fn settle_running_classic_birth_failure(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        mut pending: crate::task::PendingResidentClassicBirth,
    ) -> RunningResidentMaterialization<
        crate::task::PendingResidentClassicBirth,
        dreamvm_interp::ResidentStatelessBifFailure,
    > {
        use crate::task::PendingResidentClassicBirthPhase as Phase;
        use dreamvm_bif_inet::ClassicBirthFailure;
        use dreamvm_interp::ResidentStatelessBifFailure as Failure;
        let outcome = (|| -> Result<(), Failure> {
            let failure = match &pending.phase {
                Phase::Completed {
                    result: Err(failure),
                    ..
                }
                | Phase::Rejected { failure, .. }
                | Phase::Failure { failure } => failure,
                _ => return Err(Failure::Dispatch),
            };
            let request = pending.request.as_ref().ok_or(Failure::StaleRequest)?;
            let (module, function, arity) = task.interp.direct_port_exception_origin(request)?;
            let (terminal, retirement_incident) = match failure {
                ClassicBirthFailure::Error(atom) => {
                    let atom = atom.clone();
                    let plan = PreparedTermBuildPlan::build(0, move |builder, _| {
                        let tag = builder.atom(erly_symbols::Atom::known("error"))?;
                        let reason = builder.atom(atom)?;
                        let value = builder.tuple(&[tag, reason])?;
                        builder.select_result(value)
                    })
                    .map_err(|_| Failure::TerminalInstall)?;
                    let build = self.build_running_resident_stateless_term(
                        task,
                        heap_scope,
                        plan,
                        Vec::new(),
                    )?;
                    (Ok(build.built), build.retirement_incident)
                }
                ClassicBirthFailure::Raise(spec) => {
                    let mut selected = Vec::new();
                    selected
                        .try_reserve_exact(arity)
                        .map_err(|_| Failure::TerminalInstall)?;
                    for index in 0..arity {
                        selected.push(
                            task.interp
                                .prepare_direct_port_argument_pin(request, index)?
                                .pin(heap_scope)?,
                        );
                    }
                    let (exception, incident) = self.build_running_selected_exception(
                        task, heap_scope, *spec, None, selected, module, function, arity, false,
                        false,
                    )?;
                    (Err(exception), incident)
                }
            };
            let request = pending
                .request
                .take()
                .expect("the original failed call stays retained until its terminal is built");
            let armed = match task.interp.arm_direct_port_call(request) {
                Ok(armed) => armed,
                Err((failure, request)) => {
                    pending.request = Some(request);
                    report_running_resident_stateless_build_retirement(
                        retirement_incident,
                        "classic-birth-failure",
                    );
                    return Err(failure);
                }
            };
            match terminal {
                Ok(built) => task.interp.finish_direct_port_return_build(armed, built),
                Err(exception) => task.interp.finish_direct_port_exception(armed, exception),
            }
            report_running_resident_stateless_build_retirement(
                retirement_incident,
                "classic-birth-failure",
            );
            Ok(())
        })();
        match outcome {
            Ok(()) | Err(Failure::RootInventory | Failure::TerminalInstall) => {
                RunningResidentMaterialization::Retry(pending)
            }
            Err(failure) => {
                task.pending_resident_materialization.set(Some(
                    crate::task::PendingResidentMaterialization::ClassicBirth(pending),
                ));
                RunningResidentMaterialization::Fatal(failure)
            }
        }
    }

    /// Invoke and settle one selected lexical port call while its originating
    /// BEAM slot remains withdrawn.
    ///
    /// The interpreter has already decoded the call and reserved the result
    /// destination. This frame runs the host-only body once, builds any
    /// destination value under the sole running inventory, and publishes the
    /// terminal without replaying the lexical instruction.
    #[allow(
        clippy::too_many_arguments,
        reason = "the caller roots, port owner, runtime handle and profile publication retain distinct authorities"
    )]
    /// Build the original classic result before its allocation-free publication.
    /// Retry retains the same call, pending seat, host result and admission.
    pub(crate) fn settle_running_classic_birth(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        table: &mut dreamvm_port::PortTable,
        mut pending: crate::task::PendingResidentClassicBirth,
    ) -> RunningResidentMaterialization<
        crate::task::PendingResidentClassicBirth,
        dreamvm_interp::ResidentStatelessBifFailure,
    > {
        use crate::task::PendingResidentClassicBirthPhase as Phase;
        use dreamvm_interp::ResidentStatelessBifFailure as Failure;
        if matches!(
            &pending.phase,
            Phase::Completed { result: Err(_), .. }
                | Phase::Rejected { .. }
                | Phase::Failure { .. }
        ) {
            return self.settle_running_classic_birth_failure(task, heap_scope, pending);
        }
        let Phase::Completed {
            admission,
            route,
            result: Ok(prepared),
            ..
        } = &mut pending.phase
        else {
            return RunningResidentMaterialization::Retry(pending);
        };
        if let Err(error) = table.prepare_classic_port_resource(
            admission,
            prepared.resource(),
            route,
            prepared.backend_override(),
            prepared.tcp_runtime(),
        ) {
            if error == dreamvm_port::PortIdentityError::Storage {
                return RunningResidentMaterialization::Retry(pending);
            }
            task.pending_resident_materialization.set(Some(
                crate::task::PendingResidentMaterialization::ClassicBirth(pending),
            ));
            return RunningResidentMaterialization::Fatal(Failure::TerminalInstall);
        }
        let locator = match table.prepared_classic_port_locator(admission) {
            Ok(locator) => locator,
            Err(_) => {
                task.pending_resident_materialization.set(Some(
                    crate::task::PendingResidentMaterialization::ClassicBirth(pending),
                ));
                return RunningResidentMaterialization::Fatal(Failure::TerminalInstall);
            }
        };
        let port = admission.port().clone();
        let plan = PreparedTermBuildPlan::build(0, move |builder, roots| {
            if !roots.is_empty() {
                return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
            }
            let ok = builder.atom(erly_symbols::Atom::known("ok"))?;
            let port = builder.port(port)?;
            let result = builder.tuple(&[ok, port])?;
            builder.select_result(result)
        });
        let plan = match plan {
            Ok(plan) => plan,
            Err(_) => return RunningResidentMaterialization::Retry(pending),
        };
        let built =
            match self.build_running_resident_stateless_term(task, heap_scope, plan, Vec::new()) {
                Ok(built) if !built.retirement_incident => built.built,
                Ok(_) => {
                    task.pending_resident_materialization.set(Some(
                        crate::task::PendingResidentMaterialization::ClassicBirth(pending),
                    ));
                    return RunningResidentMaterialization::Fatal(Failure::TerminalInstall);
                }
                Err(_) => return RunningResidentMaterialization::Retry(pending),
            };
        let mut trace_sessions = self.vm_registries.map(|vm| vm.trace_write());
        let mut trace_birth = None;
        let mut trace_header = None;
        let mut link_header = None;
        if trace_sessions
            .as_ref()
            .is_some_and(|sessions| sessions.has_selected_new_port_trace())
        {
            let identity = dreamvm_trace::registry::SelectedPortTraceIdentity::qualify(
                admission.port(),
                admission.identity_domain(),
            )
            .expect("original classic table VM qualification");
            let birth = match trace_sessions
                .as_mut()
                .expect("original trace guard")
                .prepare_selected_port_trace_birth(identity, admission.identity_domain())
            {
                Ok(birth) => birth,
                Err(_) => {
                    drop(trace_sessions);
                    return RunningResidentMaterialization::Retry(pending);
                }
            };
            if !birth.routes().is_empty() {
                let Some((owner, driver)) = admission.trace_open_metadata() else {
                    pending.trace =
                        Some(PendingSelectedRootlessTrace::port_birth(birth, None, None));
                    drop(trace_sessions);
                    return RunningResidentMaterialization::Retry(pending);
                };
                let driver = erly_symbols::Atom::known(driver);
                match prepare_selected_port_lifecycle_trace(
                    self.context.state,
                    table,
                    admission.port(),
                    birth.routes(),
                    SelectedPortLifecycleTrace::Open {
                        owner,
                        driver: &driver,
                    },
                    self.tracer_scheduler_id,
                    self.host_op_router.map(|router| router.senders.as_slice()),
                ) {
                    Ok(header) => trace_header = Some(header),
                    Err(()) => {
                        pending.trace =
                            Some(PendingSelectedRootlessTrace::port_birth(birth, None, None));
                        drop(trace_sessions);
                        return RunningResidentMaterialization::Retry(pending);
                    }
                }
            }
            if !birth.routes().is_empty() {
                let (owner, _) = admission
                    .trace_open_metadata()
                    .expect("original Open metadata qualified");
                match prepare_selected_port_lifecycle_trace(
                    self.context.state,
                    table,
                    admission.port(),
                    birth.routes(),
                    SelectedPortLifecycleTrace::Process {
                        operation: &erly_symbols::Atom::known("getting_linked"),
                        peer: owner,
                    },
                    self.tracer_scheduler_id,
                    self.host_op_router.map(|router| router.senders.as_slice()),
                ) {
                    Ok(header) => link_header = Some(header),
                    Err(()) => {
                        let mut trace = PendingSelectedRootlessTrace::port_birth(
                            birth,
                            trace_header.take(),
                            None,
                        );
                        trace.cohorts[1] = link_header.take();
                        pending.trace = Some(trace);
                        drop(trace_sessions);
                        return RunningResidentMaterialization::Retry(pending);
                    }
                }
            }
            trace_birth = Some(birth);
        } else {
            drop(trace_sessions.take());
        }
        let birth_head = if [trace_header.as_ref(), link_header.as_ref()]
            .into_iter()
            .flatten()
            .any(|trace| trace.needs_postlease())
        {
            match PreparedSelectedPortBirthHead::prepare(self.port_birth_trace_head.as_deref_mut())
            {
                Ok(head) => Some(head),
                Err(()) => {
                    let mut trace = PendingSelectedRootlessTrace::port_birth(
                        trace_birth.take().expect("original custom birth admission"),
                        None,
                        None,
                    );
                    trace.cohorts[0] = trace_header.take();
                    trace.cohorts[1] = link_header.take();
                    pending.trace = Some(trace);
                    drop(trace_sessions);
                    return RunningResidentMaterialization::Retry(pending);
                }
            }
        } else {
            None
        };
        let request = pending.request.take().expect("one original classic call");
        let armed = match task.interp.arm_direct_port_call(request) {
            Ok(armed) => armed,
            Err((failure, request)) => {
                pending.request = Some(request);
                if let Some(birth) = trace_birth.take() {
                    let mut trace = PendingSelectedRootlessTrace::port_birth(birth, None, None);
                    trace.cohorts[0] = trace_header.take();
                    trace.cohorts[1] = link_header.take();
                    pending.trace = Some(trace);
                }
                drop(trace_sessions);
                task.pending_resident_materialization.set(Some(
                    crate::task::PendingResidentMaterialization::ClassicBirth(pending),
                ));
                return RunningResidentMaterialization::Fatal(failure);
            }
        };
        let mut armed = Some(armed);
        let mut built = Some(built);
        let mut locator = Some(locator);
        let Phase::Completed {
            admission,
            lifecycle,
            route,
            ..
        } = &mut pending.phase
        else {
            unreachable!("original completed source remains retained");
        };
        let port = admission.port().clone();
        let domain = admission.identity_domain().clone();
        let mut trace_incident = None;
        let committed = route
            .with_prepared_classic_locator_publication(&port, &domain, |weak| {
                let publish = || {
                    let committed = match trace_birth.as_mut() {
                        Some(birth) => table.commit_prepared_classic_port_admission_with_trace(
                            admission,
                            trace_sessions.as_mut().expect("same trace guard"),
                            birth,
                        ),
                        None => table.commit_prepared_classic_port_admission(admission),
                    };
                    if committed.is_err() {
                        return false;
                    }
                    weak.commit(locator.take().expect("one staged weak locator"));
                    drop(trace_sessions.take());
                    if [trace_header.as_ref(), link_header.as_ref()]
                        .into_iter()
                        .flatten()
                        .all(|trace| !trace.needs_postlease())
                    {
                        for header in [trace_header.take(), link_header.take()]
                            .into_iter()
                            .flatten()
                        {
                            retain_first_panic(
                                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                    publish_selected_relationship_trace(
                                        &mut self.context,
                                        Some(table),
                                        header,
                                    )
                                }))
                                .and_then(|result| result),
                                &mut trace_incident,
                            );
                        }
                    }
                    task.interp.finish_direct_port_return_build(
                        armed.take().expect("one original armed call"),
                        built.take().expect("one private original result"),
                    );
                    true
                };
                match lifecycle.as_ref() {
                    Some(permit) => permit.with_publication(publish).unwrap_or(false),
                    None => publish(),
                }
            })
            .unwrap_or(false);
        drop(trace_sessions);
        if let Some(birth) = trace_birth {
            let mut trace = PendingSelectedRootlessTrace::port_birth(birth, None, None);
            if committed {
                trace.cohorts[0] = trace_header;
                trace.cohorts[1] = link_header;
                trace.port_trace_phase = SelectedPortBirthTracePhase::Published;
                trace.terminal_incident = trace_incident;
            } else {
                trace.cohorts[0] = trace_header;
                trace.cohorts[1] = link_header;
            }
            if committed && let Some(head) = birth_head {
                head.publish(trace);
            } else {
                pending.trace = Some(trace);
            }
        }
        if !committed {
            pending.request = Some(
                task.interp.disarm_direct_port_call(
                    armed
                        .take()
                        .expect("unpublished call retains original credit"),
                ),
            );
            return RunningResidentMaterialization::Retry(pending);
        }
        let phase = std::mem::replace(&mut pending.phase, Phase::Withdrawn);
        let Phase::Completed {
            admission,
            lifecycle,
            route,
            worker,
            cancellation,
            result: Ok(result),
        } = phase
        else {
            unreachable!("published birth retains the successful original result");
        };
        pending.phase = Phase::Published {
            admission,
            lifecycle,
            route,
            worker,
            cancellation,
            result,
        };
        // The existing postlease purpose performs reader activation and all
        // source retirement before releasing the original lifecycle permit.
        RunningResidentMaterialization::Retry(pending)
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "explicit original source and destination loans preserve the settlement boundary"
    )]
    pub(crate) fn settle_running_direct_port_call(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        port_table: &mut dreamvm_port::PortTable,
        handle: Option<&tokio::runtime::Handle>,
        vm: &dreamvm_bif_erlang::VmRegistries,
        profile_events: &mut crate::PendingSelectedSystemProfiles,
        profile_mfa: Option<dreamvm_bif_erlang::system_profile::SelectedProfileMfa>,
        request: dreamvm_interp::ResidentPortSettlementRequest,
    ) -> Result<RunningSelectedPortSettlement, dreamvm_interp::ResidentStatelessBifFailure> {
        use dreamvm_interp::{ResidentPortCallRecipe, ResidentStatelessBifFailure};
        use dreamvm_port::{
            ResidentPortBuildPlan, ResidentPortCall, ResidentPortCallError,
            ResidentPortSettlementPlan,
        };

        let (request, mut recipe) = request.into_recipe();
        let mut pending_request = PendingSelectedPortRequest::new(request);
        // Host-backed operations require the caller runtime before detaching
        // sources or admitting any lower effect. Table-only recipes do not.
        if matches!(
            &recipe,
            ResidentPortCallRecipe::OpenOwned { .. }
                | ResidentPortCallRecipe::Close { .. }
                | ResidentPortCallRecipe::Exit { .. }
        ) && handle.is_none()
        {
            return Err(ResidentStatelessBifFailure::Dispatch);
        }
        let mut resolved_non_home_command = None;
        if let ResidentPortCallRecipe::CommandOwned {
            target_argument,
            data_argument,
            options_argument,
        } = &recipe
        {
            let target_argument = *target_argument;
            let data_argument = *data_argument;
            let options_argument = *options_argument;
            // erl_bif_port.c validates the complete options list before
            // sig_lookup_port, force support, or the iodata traversal.
            let policy = if task.interp.is_direct_port_nil_argument(
                pending_request.as_ref(),
                heap_scope,
                options_argument,
            )? {
                dreamvm_port::ResidentPortCommandPolicy::default()
            } else {
                match self.decode_running_selected_port_argument(
                    task,
                    heap_scope,
                    pending_request.as_ref(),
                    options_argument,
                    dreamvm_port::decode_owned_port_command_policy,
                )? {
                    Ok(policy) => policy,
                    Err(
                        ResidentPortCallError::NoProc
                        | ResidentPortCallError::Badarg
                        | ResidentPortCallError::Notsup,
                    ) => {
                        return self.finish_running_selected_port_error(
                            task,
                            heap_scope,
                            &mut pending_request,
                            "badopt",
                        );
                    }
                    Err(ResidentPortCallError::SystemLimit) => {
                        return Err(ResidentStatelessBifFailure::TerminalInstall);
                    }
                }
            };
            let target = task.interp.classify_direct_port_target_argument(
                pending_request.as_ref(),
                heap_scope,
                target_argument,
            )?;
            let port = match target {
                Some(dreamvm_interp::ResidentPortTarget::Port(port)) => port,
                Some(dreamvm_interp::ResidentPortTarget::Registered(name)) => {
                    let name = dreamvm_term::AtomIndex::pack(name, 0, 0);
                    let Some(RegName::Port(port)) = self.services.whereis_name(&name) else {
                        return self.finish_running_selected_port_error(
                            task,
                            heap_scope,
                            &mut pending_request,
                            "badarg",
                        );
                    };
                    port
                }
                None => {
                    return self.finish_running_selected_port_error(
                        task,
                        heap_scope,
                        &mut pending_request,
                        "badarg",
                    );
                }
            };
            if let Some(home) = port_table
                .selected_port_home(&port)
                .or_else(|error| match error {
                    dreamvm_port::PortIdentityError::Storage => Err(error),
                    dreamvm_port::PortIdentityError::NonLocalPort
                    | dreamvm_port::PortIdentityError::NonLocalPid
                    | dreamvm_port::PortIdentityError::NonLocalRef => Ok(None),
                })
                .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?
            {
                recipe = ResidentPortCallRecipe::BoundCommand {
                    port,
                    home,
                    data_argument,
                    policy,
                };
            } else {
                resolved_non_home_command = Some((port, policy));
            }
        }
        // Bind the original table home before any source detachment. Local
        // callers use the same owner FIFO as callers on another scheduler.
        let home_target = match &recipe {
            ResidentPortCallRecipe::Close { target }
            | ResidentPortCallRecipe::Connect { target, .. }
            | ResidentPortCallRecipe::Info { target, .. }
            | ResidentPortCallRecipe::GetData { target }
            | ResidentPortCallRecipe::SetData { target, .. }
            | ResidentPortCallRecipe::Monitor { target } => Some(target),
            _ => None,
        };
        let home_port = match home_target {
            Some(dreamvm_interp::ResidentPortTarget::Port(port)) => Some(port.clone()),
            Some(dreamvm_interp::ResidentPortTarget::Registered(name)) => {
                match self.services.whereis_name(name) {
                    Some(RegName::Port(port)) => Some(port),
                    _ => None,
                }
            }
            None => match &recipe {
                ResidentPortCallRecipe::Link { port, .. }
                | ResidentPortCallRecipe::Unlink { port }
                | ResidentPortCallRecipe::Exit { port, .. } => Some(port.clone()),
                _ => None,
            },
        };
        let original_home = match &recipe {
            ResidentPortCallRecipe::Demonitor { reference, .. } => self
                .process()
                .selected_port_monitor_origin(reference)
                .map(|origin| (origin.port, origin.home)),
            ResidentPortCallRecipe::BoundCommand { port, home, .. } => Some((port.clone(), *home)),
            _ => match home_port {
                Some(port) => (if matches!(&recipe, ResidentPortCallRecipe::Info { .. }) {
                    port_table.selected_port_info_home(&port)
                } else {
                    port_table.selected_port_home(&port)
                })
                .or_else(|error| match error {
                    dreamvm_port::PortIdentityError::Storage => Err(error),
                    dreamvm_port::PortIdentityError::NonLocalPort
                    | dreamvm_port::PortIdentityError::NonLocalPid
                    | dreamvm_port::PortIdentityError::NonLocalRef => Ok(None),
                })
                .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?
                .map(|home| (port, home)),
                None => None,
            },
        };
        // Once bound, a source-detach retry retains this exact Port rather
        // than resolving a replacement registered-name target next slot.
        if let Some((port, _)) = &original_home {
            match &mut recipe {
                ResidentPortCallRecipe::Close { target }
                | ResidentPortCallRecipe::Connect { target, .. }
                | ResidentPortCallRecipe::Info { target, .. }
                | ResidentPortCallRecipe::GetData { target }
                | ResidentPortCallRecipe::SetData { target, .. } => {
                    *target = dreamvm_interp::ResidentPortTarget::Port(port.clone());
                }
                _ => {}
            }
        }
        if original_home.is_some() && task.pending_resident_materialization.try_admit().is_err() {
            return Ok(RunningSelectedPortSettlement::Retry {
                request: pending_request.take().restore_recipe(recipe),
            });
        }
        let source_argument = match &recipe {
            ResidentPortCallRecipe::Link { .. } => Some(0),
            ResidentPortCallRecipe::BoundCommand { data_argument, .. } => Some(*data_argument),
            ResidentPortCallRecipe::SetData {
                source_argument, ..
            } => Some(*source_argument),
            ResidentPortCallRecipe::Exit {
                reason_argument, ..
            } => Some(*reason_argument),
            _ => None,
        };
        if let Some(argument) = source_argument {
            use crate::root_inventory::{
                RunningResidentDirectPortDetachFailure as DetachFailure,
                RunningResidentDirectPortDetachOutcome as DetachOutcome,
            };
            // A completed immutable source needs no further source work.
            if !task
                .interp
                .direct_port_source_ready(pending_request.as_ref())?
            {
                let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
                let root_plan = RootCountPlan::running(
                    self.process(),
                    &task.interp,
                    x_extent,
                    y_extent,
                    task.parked_apply_task(),
                );
                let progress = self.with_running_root_inventory(
                    task,
                    x_extent,
                    y_extent,
                    root_plan,
                    |term_lease, inventory| {
                        inventory.advance_resident_direct_port_source_detach(
                            heap_scope,
                            term_lease,
                            pending_request.as_ref(),
                            argument,
                        )
                    },
                );
                let retry = match progress {
                    Ok(Ok(DetachOutcome::Retry)) => true,
                    Ok(Ok(DetachOutcome::SourcesReady)) => false,
                    Ok(Err(DetachFailure::Request(failure))) => {
                        task.interp.cancel_direct_port_source();
                        return Err(failure);
                    }
                    Ok(Err(DetachFailure::Source {
                        failure,
                        retry_safe,
                    })) => {
                        if !retry_safe {
                            let _ = failure;
                            task.interp.cancel_direct_port_source();
                            return Err(ResidentStatelessBifFailure::TerminalInstall);
                        }
                        true
                    }
                    Err(_) => true,
                };
                if retry {
                    return Ok(RunningSelectedPortSettlement::Retry {
                        request: pending_request.take().restore_recipe(recipe),
                    });
                }
            }
        }
        // Reserve caller options before the trace and Home sources can escape.
        if let ResidentPortCallRecipe::Link { port, priority } = &recipe
            && (original_home.is_some()
                || (self.context.state.is_local_node(&port.node_atom())
                    && self.process().flags.trap_exit))
        {
            self.process_mut()
                .try_reserve_selected_port_link_priority(port, *priority)
                .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
        }
        let link_trace = if matches!(&recipe, ResidentPortCallRecipe::Link { .. }) {
            let source = task
                .interp
                .take_direct_port_source(pending_request.as_ref())?
                .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
            let observer = self.process().pid.clone();
            let routes = vm
                .trace
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .selected_proc_routes(&observer)
                .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
            Some(
                prepare_selected_rootless_trace_with_modules(
                    self.context.state,
                    Some(port_table),
                    Some(&observer),
                    &routes,
                    |_, route| {
                        dreamvm_process::ResidentCallTraceRecipe::relationship_event(
                            observer.clone(),
                            dreamvm_process::inbox::ResidentRelationshipTraceOperation::Link,
                            dreamvm_process::inbox::ResidentRelationshipTraceTarget::Owned(
                                source.clone(),
                            ),
                            dreamvm_trace::message::snapshot_timestamp(
                                dreamvm_trace::flags::ts_type(route.flags),
                            ),
                        )
                    },
                    self.tracer_scheduler_id,
                    self.host_op_router.map(|router| router.senders.as_slice()),
                )
                .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?,
            )
        } else {
            None
        };
        let link = link_trace
            .as_ref()
            .map(|_| crate::port_home_operation::PortHomeLinkCaller {
                live_at_admission: original_home.is_some(),
                exit_consumed: false,
            });
        if original_home.is_none()
            && let ResidentPortCallRecipe::Link { port, .. } = &recipe
        {
            use dreamvm_node_substrate::selected_port_home::{
                SelectedPortHomeCompletion, SelectedPortHomeResult,
            };
            let error = if self.context.state.is_local_node(&port.node_atom()) {
                ResidentPortCallError::NoProc
            } else {
                ResidentPortCallError::Badarg
            };
            task.pending_resident_materialization
                .try_admit()
                .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
            if matches!(error, ResidentPortCallError::NoProc) && self.process().flags.trap_exit {
                let ResidentPortCallRecipe::Link { priority, .. } = &recipe else {
                    unreachable!("the missing target retains its original link recipe");
                };
                self.process_mut()
                    .commit_selected_port_link_priority(port.clone(), *priority);
            }
            return Ok(RunningSelectedPortSettlement::PortHome(
                crate::port_home_operation::PendingResidentPortHome {
                    port: port.clone(),
                    home: port_table.original_home(),
                    phase: crate::port_home_operation::PortHomePhase::Completed(
                        SelectedPortHomeCompletion {
                            port: port.clone(),
                            resume_ip: pending_request.as_ref().resume_ip(),
                            result: SelectedPortHomeResult::Call(Err(error)),
                            incident: None,
                        },
                    ),
                    request: Some(pending_request.take()),
                    bang: None,
                    demonitor_ack: None,
                    link_trace,
                    link,
                },
            ));
        }
        if let Some((port, home)) = original_home {
            use dreamvm_node_substrate::selected_port_home::{
                SelectedPortHomeCall, SelectedPortHomeRequest,
            };
            let caller_option = match &recipe {
                ResidentPortCallRecipe::Link { priority, .. } => Some(*priority),
                ResidentPortCallRecipe::Unlink { .. } => Some(false),
                _ => None,
            };
            let call = match recipe {
                ResidentPortCallRecipe::BoundCommand { policy, .. } => {
                    let data = task
                        .interp
                        .take_direct_port_source(pending_request.as_ref())?
                        .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
                    SelectedPortHomeCall::CommandSource {
                        data,
                        policy,
                        return_role: dreamvm_port::ResidentPortReturnRole::True,
                    }
                }
                ResidentPortCallRecipe::Close { .. } => {
                    SelectedPortHomeCall::Call(ResidentPortCall::Close { port: port.clone() })
                }
                ResidentPortCallRecipe::Connect { new_owner, .. } => {
                    SelectedPortHomeCall::Call(ResidentPortCall::Connect {
                        port: port.clone(),
                        new_owner,
                    })
                }
                ResidentPortCallRecipe::Info { item, .. } => match item {
                    Ok(item) => SelectedPortHomeCall::Call(ResidentPortCall::Info {
                        port: port.clone(),
                        item,
                        registered_name: None,
                    }),
                    Err(()) => SelectedPortHomeCall::InfoInvalidItem,
                },
                ResidentPortCallRecipe::GetData { .. } => {
                    SelectedPortHomeCall::Call(ResidentPortCall::GetData { port: port.clone() })
                }
                ResidentPortCallRecipe::SetData { .. } => {
                    let source = task
                        .interp
                        .take_direct_port_source(pending_request.as_ref())?
                        .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
                    SelectedPortHomeCall::Call(ResidentPortCall::SetData {
                        port: port.clone(),
                        source,
                    })
                }
                ResidentPortCallRecipe::Exit { .. } => {
                    let reason = task
                        .interp
                        .take_direct_port_source(pending_request.as_ref())?
                        .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
                    SelectedPortHomeCall::Call(ResidentPortCall::Exit {
                        port: port.clone(),
                        reason,
                    })
                }
                ResidentPortCallRecipe::Monitor { target } => {
                    let reference = self.services.mint_ref();
                    let registered_name = match target {
                        dreamvm_interp::ResidentPortTarget::Registered(name) => {
                            Some(dreamvm_term::AtomIndex::pack(name, 0, 0))
                        }
                        dreamvm_interp::ResidentPortTarget::Port(_) => None,
                    };
                    // The same Task seat is already admitted. Publish the
                    // origin before enqueue so owner-exit cleanup follows the
                    // accepted target registration in the original Home FIFO.
                    self.process_mut()
                        .prepare_port_monitor_origin(reference.clone())
                        .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?
                        .ok_or(ResidentStatelessBifFailure::Dispatch)?
                        .commit(dreamvm_process::PortMonitorOut {
                            home,
                            port: port.clone(),
                            name: registered_name.clone(),
                        });
                    SelectedPortHomeCall::Monitor {
                        reference,
                        registered_name,
                    }
                }
                ResidentPortCallRecipe::Demonitor { reference, options } => {
                    SelectedPortHomeCall::Demonitor { reference, options }
                }
                ResidentPortCallRecipe::Link { .. } => {
                    SelectedPortHomeCall::Call(ResidentPortCall::Link { port: port.clone() })
                }
                ResidentPortCallRecipe::Unlink { .. } => {
                    SelectedPortHomeCall::Call(ResidentPortCall::Unlink { port: port.clone() })
                }
                _ => unreachable!(
                    "only qualified scalar or detached-source recipes bind a Port home"
                ),
            };
            let demonitor_ack = match &call {
                SelectedPortHomeCall::Demonitor { reference, options } => {
                    Some(crate::port_home_operation::PortHomeDemonitorQualifier {
                        generation: self.schedule_directory_generation(),
                        reference: reference.clone(),
                        options: *options,
                    })
                }
                _ => None,
            };
            let completion = dreamvm_node_substrate::ResidentHostEffects::bind(
                self.classic_datagram_home()
                    .expect("production Port calls retain original caller ingress")
                    .clone(),
                self.process().pid.clone(),
                self.schedule_directory_generation(),
            );
            let request = pending_request.take();
            let source = SelectedPortHomeRequest {
                command_execution:
                    dreamvm_node_substrate::selected_port_home::SelectedPortCommandExecution::Queued,
                port: port.clone(),
                resume_ip: request.resume_ip(),
                call,
                completion: completion.into(),
            };
            // All fallible sources and the task seat are prepared. Custom
            // trace callbacks are process-independent; external observations
            // cannot inspect the OTP caller until link_opt releases MAIN after
            // its option write. Author once before any retained-prefix yield
            // so an early EXIT sees the option. The prefix gates target commit.
            if let Some(priority) = caller_option {
                self.process_mut()
                    .commit_selected_port_link_priority(port.clone(), priority);
            }
            return Ok(RunningSelectedPortSettlement::PortHome(
                crate::port_home_operation::PendingResidentPortHome {
                    port,
                    home,
                    request: Some(request),
                    demonitor_ack,
                    link_trace,
                    link,
                    bang: None,
                    phase: crate::port_home_operation::PortHomePhase::Admission(source),
                },
            ));
        }
        let mut info_activity: Option<dreamvm_port::PreparedPortInfoActivity> = None;
        let mut charge_info = false;
        let settlement = match recipe {
            ResidentPortCallRecipe::BoundCommand { .. } => {
                unreachable!("a retained command always enters its originally bound Home")
            }
            recipe @ (dreamvm_interp::ResidentPortCallRecipe::ClassicBirth(_)
            | dreamvm_interp::ResidentPortCallRecipe::ClassicBirthFailure(_)) => {
                if task.pending_resident_materialization.try_admit().is_err() {
                    return Ok(RunningSelectedPortSettlement::Retry {
                        request: pending_request.take().restore_recipe(recipe),
                    });
                }
                use crate::task::PendingResidentClassicBirthPhase as Phase;
                let phase = match recipe {
                    dreamvm_interp::ResidentPortCallRecipe::ClassicBirth(plan) => {
                        Phase::Admission(plan)
                    }
                    dreamvm_interp::ResidentPortCallRecipe::ClassicBirthFailure(failure) => {
                        Phase::Failure { failure }
                    }
                    _ => unreachable!("only original classic recipes enter this arm"),
                };
                return Ok(RunningSelectedPortSettlement::ClassicBirth(
                    crate::task::PendingResidentClassicBirth {
                        request: Some(pending_request.take()),
                        trace: None,
                        phase,
                    },
                ));
            }
            ResidentPortCallRecipe::Immediate(settlement) => settlement,
            ResidentPortCallRecipe::Ready(call) if matches!(&call, ResidentPortCall::Ports) => {
                dreamvm_port::invoke_resident_port_call(call, port_table, handle).map_err(
                    |error| match error {
                        ResidentPortCallError::NoProc
                        | ResidentPortCallError::Badarg
                        | ResidentPortCallError::Notsup => ResidentStatelessBifFailure::Dispatch,
                        ResidentPortCallError::SystemLimit => {
                            ResidentStatelessBifFailure::TerminalInstall
                        }
                    },
                )?
            }
            ResidentPortCallRecipe::OpenOwned {
                name_argument,
                options_argument,
            } => {
                let handle = handle.ok_or(ResidentStatelessBifFailure::Dispatch)?;
                use dreamvm_gc::ProcessRegionTermBuildPreparationFailure as PreparationFailure;

                let atom_table = self.context.state.arc_atom_table();
                let owner = self.process().pid.clone();
                let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
                let root_plan = RootCountPlan::running(
                    self.process(),
                    &task.interp,
                    x_extent,
                    y_extent,
                    task.parked_apply_task(),
                );
                let name = task
                    .interp
                    .prepare_direct_port_argument_detach(pending_request.as_ref(), name_argument)?;
                let options = task.interp.prepare_direct_port_argument_detach(
                    pending_request.as_ref(),
                    options_argument,
                )?;
                let mut detach_retirement = None;
                let terminal = self.with_running_root_inventory(
                    task,
                    x_extent,
                    y_extent,
                    root_plan,
                    |term_lease, inventory| {
                        let options =
                            options.detach(heap_scope, term_lease, &mut detach_retirement)?;
                        let name = name.detach(heap_scope, term_lease, &mut detach_retirement)?;
                        let target =
                            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                dreamvm_port::decode_owned_port_open(name, options)
                            })) {
                                Ok(Ok(target)) => target,
                                Ok(Err(error)) => return Ok(Err(error)),
                                Err(payload) => {
                                    crate::host_attachment::retire_panic_contained(payload);
                                    return Err(ResidentStatelessBifFailure::TerminalInstall);
                                }
                            };
                        let prepared_open =
                            match port_table.prepare_selected_port_open(target, owner) {
                                Ok(prepared) => prepared,
                                Err(error) => return Ok(Err(error)),
                            };
                        let result_port = prepared_open.port().clone();
                        let plan = PreparedTermBuildPlan::build(0, move |builder, roots| {
                            if !roots.is_empty() {
                                return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                            }
                            let value = builder.port(result_port)?;
                            builder.select_result(value)
                        })
                        .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                        let mut retained_zero_roots = None;
                        let prepared = heap_scope.prepare_term_build_with_pins(
                            term_lease,
                            plan,
                            Vec::new(),
                            |atom: erly_symbols::Atom| atom_table.intern(atom.as_str()),
                            |admission| {
                                let inventory = inventory.admit(admission)?;
                                let (roots, zero_roots) =
                                    inventory.into_process_region_install_parts();
                                retained_zero_roots = Some(zero_roots);
                                Ok::<_, crate::root_inventory::RootInventoryAdmissionError>(roots)
                            },
                        );
                        let prepared = match prepared {
                            Ok(prepared) => prepared,
                            Err(PreparationFailure::Inventory(_)) => {
                                return Err(ResidentStatelessBifFailure::RootInventory);
                            }
                            Err(
                                PreparationFailure::TermDomain(_)
                                | PreparationFailure::Pins(_)
                                | PreparationFailure::Plan(_)
                                | PreparationFailure::RootScratchAllocationFailure
                                | PreparationFailure::EncodeFenced,
                            ) => {
                                return Err(ResidentStatelessBifFailure::TerminalInstall);
                            }
                        };
                        let retained_zero_roots = retained_zero_roots
                            .expect("selected port open admits its complete running inventory");
                        let commit = prepared
                            .build()
                            .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                        let (built, _objects, _words, retirement_incident) = commit.into_parts();
                        drop(retained_zero_roots);
                        Ok(Ok((
                            prepared_open,
                            RunningResidentStatelessBuild {
                                built,
                                retirement_incident,
                            },
                        )))
                    },
                );
                if let Some(cancellation) = detach_retirement.take() {
                    task.interp.retain_resident_code_mutation_retirement(
                        dreamvm_interp::ResidentCodeMutationRetirement::DetachCancellation(
                            cancellation,
                        ),
                    );
                }
                let terminal =
                    terminal.map_err(|_| ResidentStatelessBifFailure::RootInventory)??;
                let (mut prepared_open, built) = match terminal {
                    Ok(open) => open,
                    Err(error) => {
                        let reason = error.atom();
                        let atom = atom_table
                            .intern(reason.as_str())
                            .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                        let word = task
                            .interp
                            .prepare_direct_port_atom_return(heap_scope, &atom)?;
                        let request = pending_request.take();
                        let armed = match task.interp.arm_direct_port_call(request) {
                            Ok(armed) => armed,
                            Err((failure, request)) => {
                                if let Err(payload) = request.retire() {
                                    crate::host_attachment::retire_panic_contained(payload);
                                }
                                return Err(failure);
                            }
                        };
                        task.interp.finish_direct_port_return_word(armed, word);
                        return Ok(RunningSelectedPortSettlement::Continue);
                    }
                };
                let domain = prepared_open.table_for_traces().identity_domain().clone();
                let port = prepared_open.port().clone();
                let trace_owner = &self
                    .context
                    .residents
                    .current_process()
                    .expect("an active BEAM scope owns its current process")
                    .pid;
                let mut trace_sessions = Some(vm.trace_write());
                let mut birth = if trace_sessions
                    .as_ref()
                    .expect("original trace guard")
                    .has_selected_new_port_trace()
                {
                    if task.pending_resident_materialization.try_admit().is_err() {
                        drop(trace_sessions);
                        return Ok(RunningSelectedPortSettlement::Retry {
                            request: pending_request.take().restore_recipe(recipe),
                        });
                    }
                    let identity =
                        dreamvm_trace::registry::SelectedPortTraceIdentity::qualify(&port, &domain)
                            .expect("original Port table retains its VM domain");
                    match trace_sessions
                        .as_mut()
                        .expect("original trace guard")
                        .prepare_selected_port_trace_birth(identity, &domain)
                    {
                        Ok(birth) => Some(birth),
                        Err(_) => {
                            drop(trace_sessions);
                            return Ok(RunningSelectedPortSettlement::Retry {
                                request: pending_request.take().restore_recipe(recipe),
                            });
                        }
                    }
                } else {
                    None
                };
                let mut trace = None;
                let mut link_trace = None;
                if let Some(admission) = birth.as_ref() {
                    if !admission.routes().is_empty() {
                        let name = prepared_open.trace_driver_name().as_bytes();
                        let end = name
                            .iter()
                            .position(|byte| *byte == 0)
                            .unwrap_or(name.len())
                            .min(255);
                        let driver = erly_symbols::Atom::from_latin1(&name[..end])
                            .expect("OTP truncates the original Latin1 driver name to an atom");
                        match prepare_selected_port_lifecycle_trace(
                            self.context.state,
                            prepared_open.table_for_traces(),
                            &port,
                            admission.routes(),
                            SelectedPortLifecycleTrace::Open {
                                owner: trace_owner,
                                driver: &driver,
                            },
                            self.tracer_scheduler_id,
                            self.host_op_router.map(|router| router.senders.as_slice()),
                        ) {
                            Ok(prepared) => trace = Some(prepared),
                            Err(()) => {
                                let pending = PendingSelectedRootlessTrace::port_birth(
                                    birth.take().expect("original birth admission"),
                                    None,
                                    Some(pending_request.take().restore_recipe(recipe)),
                                );
                                drop(trace_sessions);
                                return Ok(RunningSelectedPortSettlement::RootlessTrace(pending));
                            }
                        }
                    }
                } else {
                    drop(trace_sessions.take());
                }
                if let Some(admission) = birth.as_ref()
                    && !admission.routes().is_empty()
                {
                    match prepare_selected_port_lifecycle_trace(
                        self.context.state,
                        prepared_open.table_for_traces(),
                        &port,
                        admission.routes(),
                        SelectedPortLifecycleTrace::Process {
                            operation: &erly_symbols::Atom::known("getting_linked"),
                            peer: trace_owner,
                        },
                        self.tracer_scheduler_id,
                        self.host_op_router.map(|router| router.senders.as_slice()),
                    ) {
                        Ok(prepared) => link_trace = Some(prepared),
                        Err(()) => {
                            let mut pending = PendingSelectedRootlessTrace::port_birth(
                                birth.take().expect("original birth admission"),
                                trace.take(),
                                Some(pending_request.take().restore_recipe(recipe)),
                            );
                            pending.cohorts[1] = link_trace.take();
                            drop(trace_sessions);
                            return Ok(RunningSelectedPortSettlement::RootlessTrace(pending));
                        }
                    }
                }
                let scheduling_routes = match birth.as_ref() {
                    Some(admission) => match admission.scheduling_routes() {
                        Ok(routes) => routes,
                        Err(_) => {
                            let mut pending = PendingSelectedRootlessTrace::port_birth(
                                birth.take().expect("original scheduling birth"),
                                trace.take(),
                                Some(pending_request.take().restore_recipe(recipe)),
                            );
                            pending.cohorts[1] = link_trace.take();
                            drop(trace_sessions);
                            report_running_resident_stateless_build_retirement(
                                built.retirement_incident,
                                "direct-port-open-start-admission-refusal",
                            );
                            return Ok(RunningSelectedPortSettlement::RootlessTrace(pending));
                        }
                    },
                    None => Vec::new(),
                };
                if !scheduling_routes.is_empty() || trace.is_some() {
                    let RunningResidentStatelessBuild {
                        built,
                        retirement_incident,
                    } = built;
                    let resume_ip = pending_request.as_ref().resume_ip();
                    let mut start = PendingSelectedPortStart {
                        identity: None,
                        handle: Some(handle.clone()),
                        armed: None,
                        caller: (*trace_owner).clone(),
                        resume_ip,
                        out: None,
                        linked: link_trace.take(),
                        routes: scheduling_routes,
                        error: None,
                        host_panicked: false,
                        incident: None,
                    };
                    let entering =
                        if start.routes.is_empty() {
                            None
                        } else {
                            Some(match prepare_selected_port_lifecycle_trace(
                        self.context.state,
                        prepared_open.table_for_traces(),
                        &port,
                        &start.routes,
                        SelectedPortLifecycleTrace::Schedule {
                            entering: true,
                            location: dreamvm_process::inbox::ResidentPortScheduleWhere::Operation(
                                erly_symbols::Atom::known("open"),
                            ),
                        },
                        self.tracer_scheduler_id,
                        self.host_op_router.map(|router| router.senders.as_slice()),
                    ) {
                        Ok(event) => event,
                        Err(()) => {
                            start.identity = Some(prepared_open.detach());
                            let pending = PendingSelectedRootlessTrace::start_admission_refusal(
                                birth.take().expect("original scheduling birth"),
                                trace.take(),
                                None,
                                pending_request.take().restore_recipe(recipe),
                                start,
                            );
                            drop(trace_sessions);
                            report_running_resident_stateless_build_retirement(
                                retirement_incident,
                                "direct-port-open-start-admission",
                            );
                            return Ok(RunningSelectedPortSettlement::RootlessTrace(pending));
                        }
                    })
                        };
                    start.out = if start.routes.is_empty() {
                        None
                    } else {
                        match prepare_selected_port_lifecycle_trace(
                            self.context.state,
                            prepared_open.table_for_traces(),
                            &port,
                            &start.routes,
                            SelectedPortLifecycleTrace::Schedule {
                                entering: false,
                                location:
                                    dreamvm_process::inbox::ResidentPortScheduleWhere::Operation(
                                        erly_symbols::Atom::known("open"),
                                    ),
                            },
                            self.tracer_scheduler_id,
                            self.host_op_router.map(|router| router.senders.as_slice()),
                        ) {
                            Ok(event) => Some(event),
                            Err(()) => {
                                start.identity = Some(prepared_open.detach());
                                let pending = PendingSelectedRootlessTrace::start_admission_refusal(
                                    birth.take().expect("original scheduling birth"),
                                    trace.take(),
                                    entering,
                                    pending_request.take().restore_recipe(recipe),
                                    start,
                                );
                                drop(trace_sessions);
                                report_running_resident_stateless_build_retirement(
                                    retirement_incident,
                                    "direct-port-open-start-admission",
                                );
                                return Ok(RunningSelectedPortSettlement::RootlessTrace(pending));
                            }
                        }
                    };
                    let mut start_exit = Vec::new();
                    let head =
                        match start_exit
                            .try_reserve_exact(1)
                            .map_err(|_| ())
                            .and_then(|()| {
                                PreparedSelectedPortBirthHead::prepare(
                                    self.port_birth_trace_head.as_deref_mut(),
                                )
                            }) {
                            Ok(head) => head,
                            Err(()) => {
                                start.identity = Some(prepared_open.detach());
                                let pending = PendingSelectedRootlessTrace::start_admission_refusal(
                                    birth.take().expect("original scheduling birth"),
                                    trace.take(),
                                    entering,
                                    pending_request.take().restore_recipe(recipe),
                                    start,
                                );
                                drop(trace_sessions);
                                report_running_resident_stateless_build_retirement(
                                    retirement_incident,
                                    "direct-port-open-start-admission",
                                );
                                return Ok(RunningSelectedPortSettlement::RootlessTrace(pending));
                            }
                        };
                    if let Err((failure, _built)) = task
                        .interp
                        .retain_direct_port_open_result(pending_request.as_ref(), built)
                    {
                        start.identity = Some(prepared_open.detach());
                        let pending = PendingSelectedRootlessTrace::start_admission_refusal(
                            birth.take().expect("original scheduling birth"),
                            trace.take(),
                            entering,
                            pending_request.take().restore_recipe(recipe),
                            start,
                        );
                        task.pending_resident_materialization.set(Some(
                            crate::task::PendingResidentMaterialization::RootlessTrace(pending),
                        ));
                        drop(trace_sessions);
                        report_running_resident_stateless_build_retirement(
                            retirement_incident,
                            "direct-port-open-start-admission",
                        );
                        return Err(failure);
                    }
                    start.armed = match task.interp.arm_direct_port_call(pending_request.take()) {
                        Ok(armed) => Some(armed),
                        Err((failure, request)) => {
                            start.identity = Some(prepared_open.detach());
                            let pending = PendingSelectedRootlessTrace::start_admission_refusal(
                                birth.take().expect("original scheduling birth"),
                                trace.take(),
                                entering,
                                request.restore_recipe(recipe),
                                start,
                            );
                            task.pending_resident_materialization.set(Some(
                                crate::task::PendingResidentMaterialization::RootlessTrace(pending),
                            ));
                            drop(trace_sessions);
                            report_running_resident_stateless_build_retirement(
                                retirement_incident,
                                "direct-port-open-start-admission",
                            );
                            return Err(failure);
                        }
                    };
                    start_exit.push(PreparedPortExitEndpoint {
                        port: port.clone(),
                        receipt: None,
                        admitted_home: Some(prepared_open.table_for_traces().original_home()),
                    });
                    start.identity = Some(prepared_open.detach());
                    let mut pending = PendingSelectedRootlessTrace::port_birth(
                        birth.take().expect("original scheduling birth"),
                        trace.take(),
                        None,
                    );
                    pending.cohorts[1] = entering;
                    pending.port_start = Some(start);
                    pending.port_trace_phase = SelectedPortBirthTracePhase::StartPrefix;
                    // OTP start_trace publishes inheritance before Open/In.
                    // Complete the same admitted publication before releasing
                    // its original guard; callbacks never reuse map credits.
                    trace_sessions
                        .as_mut()
                        .expect("original birth trace guard")
                        .commit_selected_port_trace_birth(
                            pending.port_birth.as_mut().expect("original birth"),
                            &domain,
                        );
                    drop(trace_sessions);
                    report_running_resident_stateless_build_retirement(
                        retirement_incident,
                        "direct-port-open-start-admission",
                    );
                    // Original Home custody begins before the first callback.
                    // Caller cancellation cannot retire the accepted start.
                    head.publish(pending);
                    return Ok(RunningSelectedPortSettlement::RootlessTrace(
                        PendingSelectedRootlessTrace::start_waiter(resume_ip, start_exit),
                    ));
                }
                let birth_head = if [trace.as_ref(), link_trace.as_ref()]
                    .into_iter()
                    .flatten()
                    .any(|trace| trace.needs_postlease())
                {
                    match PreparedSelectedPortBirthHead::prepare(
                        self.port_birth_trace_head.as_deref_mut(),
                    ) {
                        Ok(head) => Some(head),
                        Err(()) => {
                            let mut pending = PendingSelectedRootlessTrace::port_birth(
                                birth.take().expect("original custom birth admission"),
                                None,
                                Some(pending_request.take().restore_recipe(recipe)),
                            );
                            pending.cohorts[0] = trace.take();
                            pending.cohorts[1] = link_trace.take();
                            drop(trace_sessions);
                            return Ok(RunningSelectedPortSettlement::RootlessTrace(pending));
                        }
                    }
                } else {
                    None
                };
                let RunningResidentStatelessBuild {
                    built,
                    retirement_incident,
                } = built;
                let request = pending_request.take();
                let armed = match task.interp.arm_direct_port_call(request) {
                    Ok(armed) => armed,
                    Err((failure, request)) => {
                        if let Some(birth) = birth.take() {
                            let mut pending = PendingSelectedRootlessTrace::port_birth(
                                birth,
                                None,
                                Some(request),
                            );
                            pending.cohorts[0] = trace.take();
                            pending.cohorts[1] = link_trace.take();
                            task.pending_resident_materialization.set(Some(
                                crate::task::PendingResidentMaterialization::RootlessTrace(pending),
                            ));
                        } else if let Err(payload) = request.retire() {
                            crate::host_attachment::retire_panic_contained(payload);
                        }
                        drop(trace_sessions);
                        report_running_resident_stateless_build_retirement(
                            retirement_incident,
                            "direct-port-open-failure",
                        );
                        return Err(failure);
                    }
                };
                let host_result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    prepared_open.prepare_host(handle)
                }));
                let host_result = match host_result {
                    Ok(result) => result,
                    Err(incident) => {
                        let Some(birth) = birth.take() else {
                            std::panic::resume_unwind(incident);
                        };
                        let request = task.interp.disarm_direct_port_call(armed);
                        let mut pending =
                            PendingSelectedRootlessTrace::port_birth(birth, None, Some(request));
                        pending.cohorts[0] = trace.take();
                        pending.cohorts[1] = link_trace.take();
                        pending.terminal_incident = Some(incident);
                        task.pending_resident_materialization.set(Some(
                            crate::task::PendingResidentMaterialization::RootlessTrace(pending),
                        ));
                        drop(trace_sessions);
                        report_running_resident_stateless_build_retirement(
                            retirement_incident,
                            "direct-port-open-host-panic",
                        );
                        return Err(ResidentStatelessBifFailure::TerminalInstall);
                    }
                };
                let prepared_open = match host_result {
                    Ok(prepared) => prepared,
                    Err(error) => {
                        let reason = error.atom();
                        let word = atom_table
                            .intern(reason.as_str())
                            .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)
                            .and_then(|atom| {
                                task.interp
                                    .prepare_direct_port_atom_return(heap_scope, &atom)
                            });
                        let word = match word {
                            Ok(word) => word,
                            Err(failure) => {
                                if let Some(birth) = birth.take() {
                                    let request = task.interp.disarm_direct_port_call(armed);
                                    let mut pending = PendingSelectedRootlessTrace::port_birth(
                                        birth,
                                        None,
                                        Some(request),
                                    );
                                    pending.cohorts[0] = trace.take();
                                    pending.cohorts[1] = link_trace.take();
                                    task.pending_resident_materialization.set(Some(
                                        crate::task::PendingResidentMaterialization::RootlessTrace(
                                            pending,
                                        ),
                                    ));
                                } else if let Err(payload) =
                                    task.interp.abort_direct_port_call(armed)
                                {
                                    crate::host_attachment::retire_panic_contained(payload);
                                }
                                drop(trace_sessions);
                                report_running_resident_stateless_build_retirement(
                                    retirement_incident,
                                    "direct-port-open-error-failure",
                                );
                                return Err(failure);
                            }
                        };
                        task.interp.finish_direct_port_return_word(armed, word);
                        drop(trace_sessions);
                        report_running_resident_stateless_build_retirement(
                            retirement_incident,
                            "direct-port-open-error",
                        );
                        return Ok(match birth {
                            Some(birth) => {
                                let mut pending =
                                    PendingSelectedRootlessTrace::port_birth(birth, None, None);
                                pending.cohorts[0] = trace;
                                pending.cohorts[1] = link_trace;
                                RunningSelectedPortSettlement::RootlessTrace(pending)
                            }
                            None => RunningSelectedPortSettlement::Continue,
                        });
                    }
                };
                if let Some(birth) = birth.as_mut() {
                    prepared_open.commit_with_trace(
                        trace_sessions.as_mut().expect("same admitted trace guard"),
                        birth,
                    );
                } else {
                    prepared_open.commit();
                }
                drop(trace_sessions);
                let mut trace_incident = None;
                if [trace.as_ref(), link_trace.as_ref()]
                    .into_iter()
                    .flatten()
                    .all(|trace| !trace.needs_postlease())
                {
                    for prepared in [trace.take(), link_trace.take()].into_iter().flatten() {
                        retain_first_panic(
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                publish_selected_relationship_trace(
                                    &mut self.context,
                                    Some(port_table),
                                    prepared,
                                )
                            }))
                            .and_then(|result| result),
                            &mut trace_incident,
                        );
                    }
                }
                task.interp.finish_direct_port_return_build(armed, built);
                let settlement = match birth {
                    Some(birth) => {
                        let mut pending =
                            PendingSelectedRootlessTrace::port_birth(birth, trace, None);
                        pending.cohorts[1] = link_trace;
                        pending.port_trace_phase = SelectedPortBirthTracePhase::Published;
                        pending.terminal_incident = trace_incident;
                        if let Some(head) = birth_head {
                            head.publish(pending);
                            RunningSelectedPortSettlement::Continue
                        } else {
                            RunningSelectedPortSettlement::RootlessTrace(pending)
                        }
                    }
                    None => RunningSelectedPortSettlement::Continue,
                };
                report_running_resident_stateless_build_retirement(
                    retirement_incident,
                    "direct-port-open",
                );
                return Ok(settlement);
            }
            ResidentPortCallRecipe::CommandOwned {
                target_argument,
                data_argument,
                options_argument,
            } => {
                let (port, policy) = resolved_non_home_command
                    .expect("non-home command validated options and target before binding");
                if !port_table.is_port_open(&port).unwrap_or(false) {
                    return self.finish_running_selected_port_error(
                        task,
                        heap_scope,
                        &mut pending_request,
                        "badarg",
                    );
                }
                if policy.force {
                    return self.finish_running_selected_port_error(
                        task,
                        heap_scope,
                        &mut pending_request,
                        "notsup",
                    );
                }
                let data = match self.decode_running_selected_port_argument(
                    task,
                    heap_scope,
                    pending_request.as_ref(),
                    data_argument,
                    dreamvm_port::decode_owned_port_iodata,
                )? {
                    Ok(data) => data,
                    Err(
                        ResidentPortCallError::NoProc
                        | ResidentPortCallError::Badarg
                        | ResidentPortCallError::Notsup,
                    ) => {
                        return self.finish_running_selected_port_error(
                            task,
                            heap_scope,
                            &mut pending_request,
                            "badarg",
                        );
                    }
                    Err(ResidentPortCallError::SystemLimit) => {
                        return Err(ResidentStatelessBifFailure::TerminalInstall);
                    }
                };

                if let Some(deliveries) = port_table
                    .classic_datagram_delivery_route(&port)
                    .map_err(|_| ResidentStatelessBifFailure::Dispatch)?
                {
                    if task.pending_resident_materialization.try_admit().is_err() {
                        return Ok(RunningSelectedPortSettlement::Retry {
                            request: pending_request.take().restore_recipe(
                                ResidentPortCallRecipe::CommandOwned {
                                    target_argument,
                                    data_argument,
                                    options_argument,
                                },
                            ),
                        });
                    }
                    let runtime = handle.ok_or(ResidentStatelessBifFailure::Dispatch)?.clone();
                    let command =
                        match port_table.prepare_classic_datagram_command_owned(&port, data) {
                            Ok(command) => command,
                            Err((_failure, _original_data)) => {
                                return self.finish_running_selected_port_error(
                                    task,
                                    heap_scope,
                                    &mut pending_request,
                                    "badarg",
                                );
                            }
                        };
                    return Ok(RunningSelectedPortSettlement::ClassicDatagram(
                        crate::classic_datagram::PendingResidentClassicDatagram {
                            request: Some(pending_request.take()),
                            port,
                            preparation: Some(
                                crate::classic_datagram::ClassicDatagramPreparation::new(
                                    command,
                                    port_table.identity_domain().clone(),
                                ),
                            ),
                            deliveries,
                            home: self
                                .classic_datagram_home()
                                .expect("a production UDP command retains its original Port home")
                                .clone(),
                            runtime,
                            published: None,
                        },
                    ));
                }

                // Both possible synchronous terminals are allocation-complete
                // before the lower table is borrowed. The asynchronous branch
                // already owns its destination-scoped completion recipe.
                let true_atom = self
                    .context
                    .state
                    .arc_atom_table()
                    .intern("true")
                    .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                let false_atom = self
                    .context
                    .state
                    .arc_atom_table()
                    .intern("false")
                    .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                let true_word = task
                    .interp
                    .prepare_direct_port_atom_return(heap_scope, &true_atom)?;
                let false_word = task
                    .interp
                    .prepare_direct_port_atom_return(heap_scope, &false_atom)?;

                let prepared_ram = match port_table.prepare_ram_file_command(&port, &data) {
                    Ok(prepared) => prepared,
                    Err(dreamvm_port::ResidentPortCommandError::Badarg) => {
                        return self.finish_running_selected_port_error(
                            task,
                            heap_scope,
                            &mut pending_request,
                            "badarg",
                        );
                    }
                    Err(dreamvm_port::ResidentPortCommandError::Notsup) => {
                        return self.finish_running_selected_port_error(
                            task,
                            heap_scope,
                            &mut pending_request,
                            "notsup",
                        );
                    }
                    Err(dreamvm_port::ResidentPortCommandError::SystemLimit) => {
                        return Err(ResidentStatelessBifFailure::TerminalInstall);
                    }
                };
                if let Some(prepared) = prepared_ram {
                    let request = pending_request.take();
                    let armed = match task.interp.arm_direct_port_call(request) {
                        Ok(armed) => armed,
                        Err((failure, request)) => {
                            task.interp.retain_resident_code_mutation_retirement(
                                dreamvm_interp::ResidentCodeMutationRetirement::PortSources(
                                    prepared.into_retirement(),
                                ),
                            );
                            if let Err(payload) = request.retire() {
                                crate::host_attachment::retire_panic_contained(payload);
                            }
                            return Err(failure);
                        }
                    };
                    task.interp.finish_direct_port_return_word(armed, true_word);
                    let caller = self.process().pid.clone();
                    let inactive =
                        dreamvm_bif_erlang::system_profile::selected_exclusive_process_event(
                            vm,
                            caller.clone(),
                            false,
                            profile_mfa.clone(),
                        );
                    let mut process_profiled = inactive.is_some();
                    if let Some(event) = inactive {
                        profile_events.push(event);
                    }
                    let (port_profiled, sources) = prepared.commit();
                    task.interp.retain_resident_code_mutation_retirement(
                        dreamvm_interp::ResidentCodeMutationRetirement::PortSources(sources),
                    );
                    let active =
                        dreamvm_bif_erlang::system_profile::selected_exclusive_process_event(
                            vm,
                            caller,
                            true,
                            profile_mfa,
                        );
                    process_profiled |= active.is_some();
                    if let Some(event) = active {
                        profile_events.push(event);
                    }
                    return Ok(if port_profiled || process_profiled {
                        RunningSelectedPortSettlement::ProfiledContinue {
                            resume_ip: task.interp.ip,
                        }
                    } else {
                        RunningSelectedPortSettlement::Continue
                    });
                }

                let prepared_command =
                    match port_table.prepare_port_command_owned(&port, data, policy) {
                        Ok(prepared) => prepared,
                        Err(dreamvm_port::ResidentPortCommandError::Badarg) => {
                            return self.finish_running_selected_port_error(
                                task,
                                heap_scope,
                                &mut pending_request,
                                "badarg",
                            );
                        }
                        Err(dreamvm_port::ResidentPortCommandError::Notsup) => {
                            return self.finish_running_selected_port_error(
                                task,
                                heap_scope,
                                &mut pending_request,
                                "notsup",
                            );
                        }
                        Err(dreamvm_port::ResidentPortCommandError::SystemLimit) => {
                            return Err(ResidentStatelessBifFailure::TerminalInstall);
                        }
                    };
                match prepared_command {
                    dreamvm_port::SelectedPortCommandPreparation::Busy => {
                        let request = pending_request.take();
                        let armed = match task.interp.arm_direct_port_call(request) {
                            Ok(armed) => armed,
                            Err((failure, request)) => {
                                if let Err(payload) = request.retire() {
                                    crate::host_attachment::retire_panic_contained(payload);
                                }
                                return Err(failure);
                            }
                        };
                        task.interp
                            .finish_direct_port_return_word(armed, false_word);
                        return Ok(RunningSelectedPortSettlement::Continue);
                    }
                    dreamvm_port::SelectedPortCommandPreparation::Tracer(prepared) => {
                        let request = pending_request.take();
                        let armed = match task.interp.arm_direct_port_call(request) {
                            Ok(armed) => armed,
                            Err((failure, request)) => {
                                task.interp.retain_resident_code_mutation_retirement(
                                    dreamvm_interp::ResidentCodeMutationRetirement::PortSources(
                                        prepared.into_retirement(),
                                    ),
                                );
                                if let Err(payload) = request.retire() {
                                    crate::host_attachment::retire_panic_contained(payload);
                                }
                                return Err(failure);
                            }
                        };
                        task.interp.finish_direct_port_return_word(armed, true_word);
                        let caller = self.process().pid.clone();
                        let inactive =
                            dreamvm_bif_erlang::system_profile::selected_exclusive_process_event(
                                vm,
                                caller.clone(),
                                false,
                                profile_mfa.clone(),
                            );
                        let mut process_profiled = inactive.is_some();
                        if let Some(event) = inactive {
                            profile_events.push(event);
                        }
                        let (port_profiled, sources) = prepared.commit(port_table);
                        task.interp.retain_resident_code_mutation_retirement(
                            dreamvm_interp::ResidentCodeMutationRetirement::PortSources(sources),
                        );
                        let active =
                            dreamvm_bif_erlang::system_profile::selected_exclusive_process_event(
                                vm,
                                caller,
                                true,
                                profile_mfa,
                            );
                        process_profiled |= active.is_some();
                        if let Some(event) = active {
                            profile_events.push(event);
                        }
                        return Ok(if port_profiled || process_profiled {
                            RunningSelectedPortSettlement::ProfiledContinue {
                                resume_ip: task.interp.ip,
                            }
                        } else {
                            RunningSelectedPortSettlement::Continue
                        });
                    }
                    dreamvm_port::SelectedPortCommandPreparation::Prepared(mut prepared) => {
                        let future = prepared.take_trap();
                        let request = pending_request.take();
                        let armed = match task.interp.arm_direct_port_call(request) {
                            Ok(armed) => armed,
                            Err((failure, request)) => {
                                task.interp.retain_resident_code_mutation_retirement(
                                    dreamvm_interp::ResidentCodeMutationRetirement::PortSources(
                                        prepared.into_retirement(),
                                    ),
                                );
                                if let Err(payload) = request.retire() {
                                    crate::host_attachment::retire_panic_contained(payload);
                                }
                                return Err(failure);
                            }
                        };
                        if !self.install_pending_trap(&task.pid, future) {
                            task.interp.retain_resident_code_mutation_retirement(
                                dreamvm_interp::ResidentCodeMutationRetirement::PortSources(
                                    prepared.into_retirement(),
                                ),
                            );
                            let retired = task.interp.abort_direct_port_call(armed);
                            if let Err(payload) = retired {
                                crate::host_attachment::retire_panic_contained(payload);
                            }
                            return Err(ResidentStatelessBifFailure::TerminalInstall);
                        }
                        task.interp.finish_direct_port_trap(armed);
                        let sources = prepared.commit();
                        task.interp.retain_resident_code_mutation_retirement(
                            dreamvm_interp::ResidentCodeMutationRetirement::PortSources(sources),
                        );
                        return Ok(RunningSelectedPortSettlement::TrapInstalled);
                    }
                }
            }
            ResidentPortCallRecipe::ControlOwned {
                target,
                operation,
                data_argument,
            } => {
                const INET_REQ_BIND_CONTROL: u32 = 0x03f1_a306;
                const INET_REQ_LISTEN_CONTROL: u32 = 0x03f1_a31b;
                let port = match target {
                    dreamvm_interp::ResidentPortTarget::Port(port) => port,
                    dreamvm_interp::ResidentPortTarget::Registered(name) => {
                        let name = dreamvm_term::AtomIndex::pack(name, 0, 0);
                        let Some(RegName::Port(port)) = self.services.whereis_name(&name) else {
                            return self.finish_running_selected_port_error(
                                task,
                                heap_scope,
                                &mut pending_request,
                                "badarg",
                            );
                        };
                        port
                    }
                };
                if let Some(home) = port_table
                    .selected_port_home(&port)
                    .or_else(|error| match error {
                        dreamvm_port::PortIdentityError::Storage => Err(error),
                        dreamvm_port::PortIdentityError::NonLocalPort
                        | dreamvm_port::PortIdentityError::NonLocalPid
                        | dreamvm_port::PortIdentityError::NonLocalRef => Ok(None),
                    })
                    .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?
                {
                    if task.pending_resident_materialization.try_admit().is_err() {
                        return Ok(RunningSelectedPortSettlement::Retry {
                            request: pending_request.take().restore_recipe(
                                ResidentPortCallRecipe::ControlOwned {
                                    target: dreamvm_interp::ResidentPortTarget::Port(port),
                                    operation,
                                    data_argument,
                                },
                            ),
                        });
                    }
                    let (data, _) = match self.decode_running_selected_port_command(
                        task,
                        heap_scope,
                        pending_request.as_ref(),
                        data_argument,
                        None,
                    ) {
                        Ok(decoded) => decoded,
                        Err(ResidentStatelessBifFailure::Dispatch) => {
                            return self.finish_running_selected_port_error(
                                task,
                                heap_scope,
                                &mut pending_request,
                                "badarg",
                            );
                        }
                        Err(failure) => return Err(failure),
                    };
                    let completion = dreamvm_node_substrate::ResidentHostEffects::bind(
                        self.classic_datagram_home()
                            .expect("production Port calls retain original caller ingress")
                            .clone(),
                        self.process().pid.clone(),
                        self.schedule_directory_generation(),
                    );
                    let request = pending_request.take();
                    let source = dreamvm_node_substrate::selected_port_home::SelectedPortHomeRequest {
            command_execution: dreamvm_node_substrate::selected_port_home::SelectedPortCommandExecution::Queued,
                    port: port.clone(), resume_ip: request.resume_ip(),
                    call: dreamvm_node_substrate::selected_port_home::SelectedPortHomeCall::Control { operation, data }, completion: completion.into(),
                };
                    return Ok(RunningSelectedPortSettlement::PortHome(
                        crate::port_home_operation::PendingResidentPortHome {
                            port,
                            home,
                            request: Some(request),
                            link_trace: None,
                            link: None,
                            demonitor_ack: None,
                            bang: None,
                            phase: crate::port_home_operation::PortHomePhase::Admission(source),
                        },
                    ));
                }
                // erl_bif_port.c looks up the live target before decoding
                // control data. A closed canonical Port has no original Home;
                // publish the private badarg sentinel through the same request,
                // rather than treating a semantic refusal as builder failure.
                match port_table.owner_snapshot(&port) {
                    Ok(Some(_)) => {}
                    Ok(None)
                    | Err(
                        dreamvm_port::PortIdentityError::NonLocalPort
                        | dreamvm_port::PortIdentityError::NonLocalPid
                        | dreamvm_port::PortIdentityError::NonLocalRef,
                    ) => {
                        return self.finish_running_selected_port_error(
                            task,
                            heap_scope,
                            &mut pending_request,
                            "badarg",
                        );
                    }
                    Err(dreamvm_port::PortIdentityError::Storage) => {
                        return Err(ResidentStatelessBifFailure::TerminalInstall);
                    }
                }
                const INET_REQ_SUBSCRIBE_CONTROL: u32 = 0x03f1_a318;
                if operation == INET_REQ_SUBSCRIBE_CONTROL {
                    let (data, _) = match self.decode_running_selected_port_command(
                        task,
                        heap_scope,
                        pending_request.as_ref(),
                        data_argument,
                        None,
                    ) {
                        Ok(decoded) => decoded,
                        Err(ResidentStatelessBifFailure::Dispatch) => {
                            return self.finish_running_selected_port_error(
                                task,
                                heap_scope,
                                &mut pending_request,
                                "badarg",
                            );
                        }
                        Err(failure) => return Err(failure),
                    };
                    let caller = self.process().pid.clone();
                    let subscription = port_table
                        .prepare_classic_output_subscriptions(&port, &caller, &data)
                        .map_err(|failure| match failure {
                            dreamvm_port::ResidentPortControlError::Badarg => {
                                ResidentStatelessBifFailure::Dispatch
                            }
                            dreamvm_port::ResidentPortControlError::SystemLimit => {
                                ResidentStatelessBifFailure::TerminalInstall
                            }
                        })?;
                    if let Some(subscription) = subscription {
                        // All response and association capacity precedes trap admission.
                        // Its single future commits quantity once outside resident loans.
                        let mut recipe =
                            Box::new(SelectedInetSubscriptionResumeRecipe { reply: Vec::new() });
                        let future: dreamvm_error::TrapFuture = Box::pin(async move {
                            recipe.reply = subscription.commit();
                            dreamvm_error::TrapCompletion::Resume(recipe)
                        });
                        let request = pending_request.take();
                        let armed = match task.interp.arm_direct_port_call(request) {
                            Ok(armed) => armed,
                            Err((failure, request)) => {
                                if let Err(payload) = request.retire() {
                                    crate::host_attachment::retire_panic_contained(payload);
                                }
                                return Err(failure);
                            }
                        };
                        if !self.install_pending_trap(&caller, future) {
                            if let Err(payload) = task.interp.abort_direct_port_call(armed) {
                                crate::host_attachment::retire_panic_contained(payload);
                            }
                            return Err(ResidentStatelessBifFailure::TerminalInstall);
                        }
                        task.interp.finish_direct_port_trap(armed);
                        return Ok(RunningSelectedPortSettlement::TrapInstalled);
                    }
                }
                if operation == INET_REQ_BIND_CONTROL {
                    let (data, _) = match self.decode_running_selected_port_command(
                        task,
                        heap_scope,
                        pending_request.as_ref(),
                        data_argument,
                        None,
                    ) {
                        Ok(decoded) => decoded,
                        Err(ResidentStatelessBifFailure::Dispatch) => {
                            return self.finish_running_selected_port_error(
                                task,
                                heap_scope,
                                &mut pending_request,
                                "badarg",
                            );
                        }
                        Err(failure) => return Err(failure),
                    };
                    let bind =
                        port_table
                            .prepare_inet_bind_request(&port, &data)
                            .map_err(|failure| match failure {
                                dreamvm_port::ResidentPortControlError::Badarg => {
                                    ResidentStatelessBifFailure::Dispatch
                                }
                                dreamvm_port::ResidentPortControlError::SystemLimit => {
                                    ResidentStatelessBifFailure::TerminalInstall
                                }
                            })?;
                    if let Some(bind) = bind {
                        let activity = port_table
                            .prepare_inet_driver_callback_activity(&port)
                            .map_err(|failure| match failure {
                                dreamvm_port::ResidentPortControlError::Badarg => {
                                    ResidentStatelessBifFailure::Dispatch
                                }
                                dreamvm_port::ResidentPortControlError::SystemLimit => {
                                    ResidentStatelessBifFailure::TerminalInstall
                                }
                            })?
                            .expect("one parsed inet bind retains its live driver");
                        match bind {
                            Err(error) => {
                                let reply = SelectedInetControlReply::Bind(
                                    dreamvm_port::SelectedInetBindReply::from_result(Err(error)),
                                );
                                let RunningResidentStatelessBuild {
                                    built,
                                    retirement_incident,
                                } = self.build_running_selected_inet_control_reply(
                                    task, heap_scope, reply,
                                )?;
                                let request = pending_request.take();
                                let armed = match task.interp.arm_direct_port_call(request) {
                                    Ok(armed) => armed,
                                    Err((failure, request)) => {
                                        if let Err(payload) = request.retire() {
                                            crate::host_attachment::retire_panic_contained(payload);
                                        }
                                        report_running_resident_stateless_build_retirement(
                                            retirement_incident,
                                            "direct-port-bind-parse-failure",
                                        );
                                        return Err(failure);
                                    }
                                };
                                task.interp.finish_direct_port_return_build(armed, built);
                                report_running_resident_stateless_build_retirement(
                                    retirement_incident,
                                    "direct-port-bind-parse",
                                );
                                let caller = self.process().pid.clone();
                                let mut profiled = false;
                                if let Some(event) =
                                    dreamvm_bif_erlang::system_profile::selected_exclusive_process_event(
                                        vm,
                                        caller.clone(),
                                        false,
                                        profile_mfa.clone(),
                                    )
                                {
                                    profile_events.push(event);
                                    profiled = true;
                                }
                                profiled |= activity.start().finish();
                                if let Some(event) =
                                    dreamvm_bif_erlang::system_profile::selected_exclusive_process_event(
                                        vm,
                                        caller,
                                        true,
                                        profile_mfa,
                                    )
                                {
                                    profile_events.push(event);
                                    profiled = true;
                                }
                                return Ok(if profiled {
                                    RunningSelectedPortSettlement::ProfiledContinue {
                                        resume_ip: task.interp.ip,
                                    }
                                } else {
                                    RunningSelectedPortSettlement::Continue
                                });
                            }
                            Ok(bind_request) => {
                                // Install the exact pending trap and consume the lexical
                                // continuation before the sole socket reaches bind(2).
                                // The reply slot and recipe are already owned by that trap;
                                // a destination refusal retries their saved bytes only.
                                let reply_slot = Arc::new(std::sync::Mutex::new(
                                    SelectedInetControlReply::Bind(
                                        dreamvm_port::SelectedInetBindReply::from_result(Err(
                                            dreamvm_bif_inet::InetDriverBindError::BadPort,
                                        )),
                                    ),
                                ));
                                let recipe: Box<dyn dreamvm_error::ResumeRecipe + Send> =
                                    Box::new(SelectedInetControlResumeRecipe {
                                        reply: Arc::clone(&reply_slot),
                                    });
                                let (reply_ready, ready) = tokio::sync::oneshot::channel::<()>();
                                let future: dreamvm_error::TrapFuture = Box::pin(async move {
                                    let _ = ready.await;
                                    dreamvm_error::TrapCompletion::Resume(recipe)
                                });
                                let request = pending_request.take();
                                let armed = match task.interp.arm_direct_port_call(request) {
                                    Ok(armed) => armed,
                                    Err((failure, request)) => {
                                        if let Err(payload) = request.retire() {
                                            crate::host_attachment::retire_panic_contained(payload);
                                        }
                                        return Err(failure);
                                    }
                                };
                                let caller = self.process().pid.clone();
                                if !self.install_pending_trap(&caller, future) {
                                    if let Err(payload) = task.interp.abort_direct_port_call(armed)
                                    {
                                        crate::host_attachment::retire_panic_contained(payload);
                                    }
                                    return Err(ResidentStatelessBifFailure::TerminalInstall);
                                }
                                task.interp.finish_direct_port_trap(armed);
                                let caller = self.process().pid.clone();
                                if let Some(event) =
                                    dreamvm_bif_erlang::system_profile::selected_exclusive_process_event(
                                        vm,
                                        caller.clone(),
                                        false,
                                        profile_mfa.clone(),
                                    )
                                {
                                    profile_events.push(event);
                                }
                                let active_activity = activity.start();
                                let outcome = port_table
                                    .bind_inet_driver_after_admission(&port, &bind_request);
                                let _ = active_activity.finish();
                                if let Some(event) =
                                    dreamvm_bif_erlang::system_profile::selected_exclusive_process_event(
                                        vm,
                                        caller,
                                        true,
                                        profile_mfa,
                                    )
                                {
                                    profile_events.push(event);
                                }
                                let reply = match outcome {
                                    Ok(Some(
                                        dreamvm_bif_inet::InetDriverBindEffectResult::Finished(
                                            result,
                                        ),
                                    )) => SelectedInetControlReply::Bind(
                                        dreamvm_port::SelectedInetBindReply::from_result(result),
                                    ),
                                    Ok(Some(
                                        dreamvm_bif_inet::InetDriverBindEffectResult::Stale,
                                    ))
                                    | Ok(None)
                                    | Err(_) => SelectedInetControlReply::Bind(
                                        dreamvm_port::SelectedInetBindReply::from_result(Err(
                                            dreamvm_bif_inet::InetDriverBindError::BadPort,
                                        )),
                                    ),
                                };
                                *reply_slot
                                    .lock()
                                    .expect("inet control reply lock remains unpoisoned") = reply;
                                let _ = reply_ready.send(());
                                return Ok(RunningSelectedPortSettlement::TrapInstalled);
                            }
                        }
                    }
                }
                if operation == INET_REQ_LISTEN_CONTROL {
                    let (data, _) = match self.decode_running_selected_port_command(
                        task,
                        heap_scope,
                        pending_request.as_ref(),
                        data_argument,
                        None,
                    ) {
                        Ok(decoded) => decoded,
                        Err(ResidentStatelessBifFailure::Dispatch) => {
                            return self.finish_running_selected_port_error(
                                task,
                                heap_scope,
                                &mut pending_request,
                                "badarg",
                            );
                        }
                        Err(failure) => return Err(failure),
                    };
                    let listen = port_table
                        .prepare_inet_listen_request(&port, &data)
                        .map_err(|failure| match failure {
                            dreamvm_port::ResidentPortControlError::Badarg => {
                                ResidentStatelessBifFailure::Dispatch
                            }
                            dreamvm_port::ResidentPortControlError::SystemLimit => {
                                ResidentStatelessBifFailure::TerminalInstall
                            }
                        })?;
                    if let Some(listen) = listen {
                        let activity = port_table
                            .prepare_inet_driver_callback_activity(&port)
                            .map_err(|failure| match failure {
                                dreamvm_port::ResidentPortControlError::Badarg => {
                                    ResidentStatelessBifFailure::Dispatch
                                }
                                dreamvm_port::ResidentPortControlError::SystemLimit => {
                                    ResidentStatelessBifFailure::TerminalInstall
                                }
                            })?
                            .expect("one parsed inet listen retains its live driver");
                        match listen {
                            Err(error) => {
                                let reply = SelectedInetControlReply::listen_result(Err(error));
                                let RunningResidentStatelessBuild {
                                    built,
                                    retirement_incident,
                                } = self.build_running_selected_inet_control_reply(
                                    task, heap_scope, reply,
                                )?;
                                let request = pending_request.take();
                                let armed = match task.interp.arm_direct_port_call(request) {
                                    Ok(armed) => armed,
                                    Err((failure, request)) => {
                                        if let Err(payload) = request.retire() {
                                            crate::host_attachment::retire_panic_contained(payload);
                                        }
                                        report_running_resident_stateless_build_retirement(
                                            retirement_incident,
                                            "direct-port-listen-parse-failure",
                                        );
                                        return Err(failure);
                                    }
                                };
                                task.interp.finish_direct_port_return_build(armed, built);
                                report_running_resident_stateless_build_retirement(
                                    retirement_incident,
                                    "direct-port-listen-parse",
                                );
                                let caller = self.process().pid.clone();
                                let mut profiled = false;
                                if let Some(event) =
                                    dreamvm_bif_erlang::system_profile::selected_exclusive_process_event(
                                        vm,
                                        caller.clone(),
                                        false,
                                        profile_mfa.clone(),
                                    )
                                {
                                    profile_events.push(event);
                                    profiled = true;
                                }
                                profiled |= activity.start().finish();
                                if let Some(event) =
                                    dreamvm_bif_erlang::system_profile::selected_exclusive_process_event(
                                        vm,
                                        caller,
                                        true,
                                        profile_mfa,
                                    )
                                {
                                    profile_events.push(event);
                                    profiled = true;
                                }
                                return Ok(if profiled {
                                    RunningSelectedPortSettlement::ProfiledContinue {
                                        resume_ip: task.interp.ip,
                                    }
                                } else {
                                    RunningSelectedPortSettlement::Continue
                                });
                            }
                            Ok(listen_request) => {
                                let reply_slot = Arc::new(std::sync::Mutex::new(
                                    SelectedInetControlReply::listen_result(Err(
                                        dreamvm_bif_inet::InetDriverListenError::BadPort,
                                    )),
                                ));
                                let recipe: Box<dyn dreamvm_error::ResumeRecipe + Send> =
                                    Box::new(SelectedInetControlResumeRecipe {
                                        reply: Arc::clone(&reply_slot),
                                    });
                                let (reply_ready, ready) = tokio::sync::oneshot::channel::<()>();
                                let future: dreamvm_error::TrapFuture = Box::pin(async move {
                                    let _ = ready.await;
                                    dreamvm_error::TrapCompletion::Resume(recipe)
                                });
                                let request = pending_request.take();
                                let armed = match task.interp.arm_direct_port_call(request) {
                                    Ok(armed) => armed,
                                    Err((failure, request)) => {
                                        if let Err(payload) = request.retire() {
                                            crate::host_attachment::retire_panic_contained(payload);
                                        }
                                        return Err(failure);
                                    }
                                };
                                let caller = self.process().pid.clone();
                                if !self.install_pending_trap(&caller, future) {
                                    if let Err(payload) = task.interp.abort_direct_port_call(armed)
                                    {
                                        crate::host_attachment::retire_panic_contained(payload);
                                    }
                                    return Err(ResidentStatelessBifFailure::TerminalInstall);
                                }
                                task.interp.finish_direct_port_trap(armed);
                                let caller = self.process().pid.clone();
                                if let Some(event) =
                                    dreamvm_bif_erlang::system_profile::selected_exclusive_process_event(
                                        vm,
                                        caller.clone(),
                                        false,
                                        profile_mfa.clone(),
                                    )
                                {
                                    profile_events.push(event);
                                }
                                let active_activity = activity.start();
                                let outcome = port_table
                                    .listen_inet_driver_after_admission(&port, &listen_request);
                                let _ = active_activity.finish();
                                if let Some(event) =
                                    dreamvm_bif_erlang::system_profile::selected_exclusive_process_event(
                                        vm,
                                        caller,
                                        true,
                                        profile_mfa,
                                    )
                                {
                                    profile_events.push(event);
                                }
                                let reply = match outcome {
                                    Ok(Some(
                                        dreamvm_bif_inet::InetDriverListenEffectResult::Finished(
                                            result,
                                        ),
                                    )) => SelectedInetControlReply::listen_result(result),
                                    Ok(Some(
                                        dreamvm_bif_inet::InetDriverListenEffectResult::Stale,
                                    ))
                                    | Ok(None)
                                    | Err(_) => SelectedInetControlReply::listen_result(Err(
                                        dreamvm_bif_inet::InetDriverListenError::BadPort,
                                    )),
                                };
                                *reply_slot
                                    .lock()
                                    .expect("inet control reply lock remains unpoisoned") = reply;
                                let _ = reply_ready.send(());
                                return Ok(RunningSelectedPortSettlement::TrapInstalled);
                            }
                        }
                    }
                }
                let RunningSelectedPortControlBuild {
                    result:
                        RunningResidentStatelessBuild {
                            built,
                            retirement_incident,
                        },
                    control_effect,
                } = match self.build_running_selected_port_control(
                    task,
                    heap_scope,
                    pending_request.as_ref(),
                    port_table,
                    port,
                    operation,
                    data_argument,
                ) {
                    Ok(control) => control,
                    Err(ResidentStatelessBifFailure::Dispatch) => {
                        return self.finish_running_selected_port_error(
                            task,
                            heap_scope,
                            &mut pending_request,
                            "badarg",
                        );
                    }
                    Err(failure) => return Err(failure),
                };
                let request = pending_request.take();
                let armed = match task.interp.arm_direct_port_call(request) {
                    Ok(armed) => armed,
                    Err((failure, request)) => {
                        if let Err(payload) = request.retire() {
                            crate::host_attachment::retire_panic_contained(payload);
                        }
                        report_running_resident_stateless_build_retirement(
                            retirement_incident,
                            "direct-port-control-failure",
                        );
                        return Err(failure);
                    }
                };
                task.interp.finish_direct_port_return_build(armed, built);
                let mut profiled = false;
                let caller = self.process().pid.clone();
                if let Some(event) =
                    dreamvm_bif_erlang::system_profile::selected_exclusive_process_event(
                        vm,
                        caller.clone(),
                        false,
                        profile_mfa.clone(),
                    )
                {
                    profile_events.push(event);
                    profiled = true;
                }
                profiled |= match control_effect {
                    RunningSelectedPortControlEffect::Tracer(control) => control.commit(),
                    RunningSelectedPortControlEffect::Inet(control) => control.commit(),
                };
                if let Some(event) =
                    dreamvm_bif_erlang::system_profile::selected_exclusive_process_event(
                        vm,
                        caller,
                        true,
                        profile_mfa,
                    )
                {
                    profile_events.push(event);
                    profiled = true;
                }
                report_running_resident_stateless_build_retirement(
                    retirement_incident,
                    "direct-port-control",
                );
                return Ok(if profiled {
                    RunningSelectedPortSettlement::ProfiledContinue {
                        resume_ip: task.interp.ip,
                    }
                } else {
                    RunningSelectedPortSettlement::Continue
                });
            }
            ResidentPortCallRecipe::Info { target, item } => {
                let (port, registered_name) = match target {
                    dreamvm_interp::ResidentPortTarget::Port(port) => {
                        let registered_name = self.services.name_of_port(&port);
                        (port, registered_name)
                    }
                    dreamvm_interp::ResidentPortTarget::Registered(name) => {
                        let name = dreamvm_term::AtomIndex::pack(name, 0, 0);
                        let Some(RegName::Port(port)) = self.services.whereis_name(&name) else {
                            return Err(ResidentStatelessBifFailure::Dispatch);
                        };
                        (port, Some(name))
                    }
                };
                info_activity = port_table
                    .prepare_port_info_activity(&port)
                    .map_err(|error| match error {
                        dreamvm_port::PortIdentityError::Storage => {
                            ResidentStatelessBifFailure::TerminalInstall
                        }
                        dreamvm_port::PortIdentityError::NonLocalPid
                        | dreamvm_port::PortIdentityError::NonLocalPort
                        | dreamvm_port::PortIdentityError::NonLocalRef => {
                            ResidentStatelessBifFailure::Dispatch
                        }
                    })?;
                if info_activity.is_none() {
                    ResidentPortSettlementPlan::Atom(erly_symbols::Atom::known("undefined"))
                } else if let Ok(item) = item {
                    charge_info = true;
                    dreamvm_port::invoke_resident_port_call(
                        ResidentPortCall::Info {
                            port,
                            item,
                            registered_name,
                        },
                        port_table,
                        handle,
                    )
                    .map_err(|error| match error {
                        ResidentPortCallError::NoProc
                        | ResidentPortCallError::Badarg
                        | ResidentPortCallError::Notsup => ResidentStatelessBifFailure::Dispatch,
                        ResidentPortCallError::SystemLimit => {
                            ResidentStatelessBifFailure::TerminalInstall
                        }
                    })?
                } else {
                    ResidentPortSettlementPlan::Atom(erly_symbols::Atom::known("badarg"))
                }
            }
            ResidentPortCallRecipe::GetData { target } => {
                let port = match target {
                    dreamvm_interp::ResidentPortTarget::Port(port) => port,
                    dreamvm_interp::ResidentPortTarget::Registered(name) => {
                        let name = dreamvm_term::AtomIndex::pack(name, 0, 0);
                        let Some(RegName::Port(port)) = self.services.whereis_name(&name) else {
                            return Err(ResidentStatelessBifFailure::Dispatch);
                        };
                        port
                    }
                };
                match dreamvm_port::invoke_resident_port_call(
                    ResidentPortCall::GetData { port: port.clone() },
                    port_table,
                    handle,
                ) {
                    Ok(plan) => plan,
                    Err(ResidentPortCallError::NoProc | ResidentPortCallError::Badarg) => {
                        // OTP port_get_data raises badarg for a closed Port;
                        // inet_db:lookup_socket catches that original exception.
                        let prepared = (|| {
                            let request = pending_request.as_ref();
                            let (module, function, arity) =
                                task.interp.direct_port_exception_origin(request)?;
                            let mut selected = Vec::new();
                            selected
                                .try_reserve_exact(arity)
                                .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                            for index in 0..arity {
                                selected.push(
                                    task.interp
                                        .prepare_direct_port_argument_pin(request, index)?
                                        .pin(heap_scope)?,
                                );
                            }
                            let (exception, incident) = self.build_running_selected_exception(
                                task,
                                heap_scope,
                                dreamvm_bif_traits::ExceptionSpec::Badarg,
                                None,
                                selected,
                                module,
                                function,
                                arity,
                                false,
                                false,
                            )?;
                            Ok::<_, ResidentStatelessBifFailure>((exception, incident))
                        })();
                        let (exception, incident) = match prepared {
                            Ok(prepared) => prepared,
                            Err(
                                ResidentStatelessBifFailure::RootInventory
                                | ResidentStatelessBifFailure::TerminalInstall,
                            ) => {
                                return Ok(RunningSelectedPortSettlement::Retry {
                                    request: pending_request.take().restore_recipe(
                                        ResidentPortCallRecipe::GetData {
                                            target: dreamvm_interp::ResidentPortTarget::Port(port),
                                        },
                                    ),
                                });
                            }
                            Err(failure) => return Err(failure),
                        };
                        let request = pending_request.take();
                        let armed = match task.interp.arm_direct_port_call(request) {
                            Ok(armed) => armed,
                            Err((ResidentStatelessBifFailure::TerminalInstall, request)) => {
                                report_running_resident_stateless_build_retirement(
                                    incident,
                                    "direct-port-get-data-error",
                                );
                                return Ok(RunningSelectedPortSettlement::Retry {
                                    request: request.restore_recipe(
                                        ResidentPortCallRecipe::GetData {
                                            target: dreamvm_interp::ResidentPortTarget::Port(port),
                                        },
                                    ),
                                });
                            }
                            Err((failure, request)) => {
                                if let Err(payload) = request.retire() {
                                    crate::host_attachment::retire_panic_contained(payload);
                                }
                                report_running_resident_stateless_build_retirement(
                                    incident,
                                    "direct-port-get-data-error",
                                );
                                return Err(failure);
                            }
                        };
                        task.interp.finish_direct_port_exception(armed, exception);
                        report_running_resident_stateless_build_retirement(
                            incident,
                            "direct-port-get-data-error",
                        );
                        return Ok(RunningSelectedPortSettlement::Continue);
                    }
                    Err(ResidentPortCallError::Notsup) => {
                        return Err(ResidentStatelessBifFailure::Dispatch);
                    }
                    Err(ResidentPortCallError::SystemLimit) => {
                        return Err(ResidentStatelessBifFailure::TerminalInstall);
                    }
                }
            }
            ResidentPortCallRecipe::Close { target } => {
                let port = match target {
                    dreamvm_interp::ResidentPortTarget::Port(port) => port,
                    dreamvm_interp::ResidentPortTarget::Registered(name) => {
                        let name = dreamvm_term::AtomIndex::pack(name, 0, 0);
                        let Some(RegName::Port(port)) = self.services.whereis_name(&name) else {
                            return Err(ResidentStatelessBifFailure::Dispatch);
                        };
                        port
                    }
                };
                let request = pending_request.take();
                return self.settle_running_selected_port_exit_effect(
                    task,
                    heap_scope,
                    port_table,
                    request,
                    port,
                    dreamvm_term::OwnedTerm::portable_atom(erly_symbols::Atom::known("normal")),
                    false,
                );
            }
            ResidentPortCallRecipe::Connect { target, new_owner } => {
                if task.pending_resident_materialization.try_admit().is_err() {
                    return Ok(RunningSelectedPortSettlement::Retry {
                        request: pending_request
                            .take()
                            .restore_recipe(ResidentPortCallRecipe::Connect { target, new_owner }),
                    });
                }
                let port = match target {
                    dreamvm_interp::ResidentPortTarget::Port(port) => port,
                    dreamvm_interp::ResidentPortTarget::Registered(name) => {
                        let name = dreamvm_term::AtomIndex::pack(name, 0, 0);
                        let Some(RegName::Port(port)) = self.services.whereis_name(&name) else {
                            return Err(ResidentStatelessBifFailure::Dispatch);
                        };
                        port
                    }
                };
                let atom = self
                    .context
                    .state
                    .arc_atom_table()
                    .intern("true")
                    .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                let word = task
                    .interp
                    .prepare_direct_port_atom_return(heap_scope, &atom)?;
                let prepared = port_table
                    .prepare_port_connect(&port, new_owner.clone())
                    .map_err(|error| match error {
                        dreamvm_port::PortIdentityError::Storage => {
                            ResidentStatelessBifFailure::TerminalInstall
                        }
                        dreamvm_port::PortIdentityError::NonLocalPid
                        | dreamvm_port::PortIdentityError::NonLocalPort
                        | dreamvm_port::PortIdentityError::NonLocalRef => {
                            ResidentStatelessBifFailure::Dispatch
                        }
                    })?
                    .ok_or(ResidentStatelessBifFailure::Dispatch)?;
                if prepared.requires_target_service() {
                    let runtime = handle.ok_or(ResidentStatelessBifFailure::Dispatch)?.clone();
                    let request = pending_request.take();
                    let resume_ip = request.resume_ip();
                    return Ok(RunningSelectedPortSettlement::PrimitivePortConnect(
                        crate::primitive_port_connect::PendingResidentPrimitivePortConnect::new(
                            crate::primitive_port_connect::PrimitiveConnectCall::Bif(Some(request)),
                            prepared,
                            resume_ip,
                            runtime,
                        ),
                    ));
                }
                // OTP io.c connects a new endpoint only if its target still
                // accepts the link signal. Qualify the original directory after
                // preparation, before publishing the caller or port changes.
                let directory = self.context.state.pid_directory_handle();
                match directory.resolve_route(&new_owner) {
                    Ok(_) => {}
                    Err(dreamvm_process::PidMigrationError::RoutesDisabled)
                        if self.context.state.live_set_handle().contains(&new_owner) => {}
                    Err(
                        dreamvm_process::PidMigrationError::RoutesDisabled
                        | dreamvm_process::PidMigrationError::ForeignPid
                        | dreamvm_process::PidMigrationError::NotLive
                        | dreamvm_process::PidMigrationError::StaleGeneration,
                    ) => {
                        return Err(ResidentStatelessBifFailure::Dispatch);
                    }
                    Err(_) => {
                        return Ok(RunningSelectedPortSettlement::Retry {
                            request: pending_request.take(),
                        });
                    }
                }
                let request = pending_request.take();
                let armed = match task.interp.arm_direct_port_call(request) {
                    Ok(armed) => armed,
                    Err((failure, request)) => {
                        if let Err(payload) = request.retire() {
                            crate::host_attachment::retire_panic_contained(payload);
                        }
                        return Err(failure);
                    }
                };
                let profiled = match prepared.commit(port_table) {
                    Ok(profiled) => profiled,
                    Err(prepared) => {
                        let request = task.interp.disarm_direct_port_call(armed);
                        drop(prepared);
                        return Ok(RunningSelectedPortSettlement::Retry { request });
                    }
                };
                task.interp.finish_direct_port_return_word(armed, word);
                return Ok(if profiled {
                    RunningSelectedPortSettlement::ProfiledContinue {
                        resume_ip: task.interp.ip,
                    }
                } else {
                    RunningSelectedPortSettlement::Continue
                });
            }
            ResidentPortCallRecipe::SetData {
                target,
                source_argument: _,
            } => {
                let port = match target {
                    dreamvm_interp::ResidentPortTarget::Port(port) => port,
                    dreamvm_interp::ResidentPortTarget::Registered(name) => {
                        let name = dreamvm_term::AtomIndex::pack(name, 0, 0);
                        let Some(RegName::Port(port)) = self.services.whereis_name(&name) else {
                            return Err(ResidentStatelessBifFailure::Dispatch);
                        };
                        port
                    }
                };
                let source = task
                    .interp
                    .take_direct_port_source(pending_request.as_ref())?
                    .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
                let atom = self
                    .context
                    .state
                    .arc_atom_table()
                    .intern("true")
                    .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                let word = task
                    .interp
                    .prepare_direct_port_atom_return(heap_scope, &atom)?;
                let mut containment =
                    self.prepare_running_process_bif_postpublication_containment()?;
                let prepared = match port_table.prepare_port_data_owned(&port, source) {
                    Ok(dreamvm_port::SelectedPortDataPreparation::Prepared(prepared)) => prepared,
                    Ok(dreamvm_port::SelectedPortDataPreparation::Missing(source)) => {
                        if let Err(payload) =
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(source)))
                        {
                            crate::host_attachment::retire_panic_contained(payload);
                        }
                        return Err(ResidentStatelessBifFailure::Dispatch);
                    }
                    Err((error, source)) => {
                        if let Err(payload) =
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(source)))
                        {
                            crate::host_attachment::retire_panic_contained(payload);
                        }
                        return Err(match error {
                            dreamvm_port::PortIdentityError::Storage => {
                                ResidentStatelessBifFailure::TerminalInstall
                            }
                            dreamvm_port::PortIdentityError::NonLocalPid
                            | dreamvm_port::PortIdentityError::NonLocalPort
                            | dreamvm_port::PortIdentityError::NonLocalRef => {
                                ResidentStatelessBifFailure::Dispatch
                            }
                        });
                    }
                };
                let request = pending_request.take();
                let armed = match task.interp.arm_direct_port_call(request) {
                    Ok(armed) => armed,
                    Err((failure, request)) => {
                        let source = prepared.into_source();
                        if let Err(payload) =
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(source)))
                        {
                            crate::host_attachment::retire_panic_contained(payload);
                        }
                        if let Err(payload) = request.retire() {
                            crate::host_attachment::retire_panic_contained(payload);
                        }
                        return Err(failure);
                    }
                };
                task.interp.finish_direct_port_return_word(armed, word);
                let retirement = prepared.commit().retire();
                retain_first_panic(retirement, &mut containment.terminal.holder_drop_panic);
                if containment.terminal.holder_drop_panic.is_some() {
                    return Ok(RunningSelectedPortSettlement::PostpublicationIncident(
                        containment,
                    ));
                }
                return Ok(RunningSelectedPortSettlement::Continue);
            }
            ResidentPortCallRecipe::Exit {
                port,
                reason_argument: _,
            } => {
                let reason = task
                    .interp
                    .take_direct_port_source(pending_request.as_ref())?
                    .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
                let atom = self
                    .context
                    .state
                    .arc_atom_table()
                    .intern("true")
                    .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                let word = task
                    .interp
                    .prepare_direct_port_atom_return(heap_scope, &atom)?;
                let mut containment =
                    self.prepare_running_process_bif_postpublication_containment()?;
                let prepared =
                    match dreamvm_port::prepare_port_exit_owned(port.clone(), reason, port_table) {
                        Ok(prepared) => prepared,
                        Err(rejection) => {
                            let (error, source) = rejection.into_parts();
                            if let Err(payload) =
                                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                    drop(source)
                                }))
                            {
                                crate::host_attachment::retire_panic_contained(payload);
                            }
                            return Err(match error {
                                dreamvm_port::PortIdentityError::Storage => {
                                    ResidentStatelessBifFailure::TerminalInstall
                                }
                                dreamvm_port::PortIdentityError::NonLocalPid
                                | dreamvm_port::PortIdentityError::NonLocalPort
                                | dreamvm_port::PortIdentityError::NonLocalRef => {
                                    ResidentStatelessBifFailure::Dispatch
                                }
                            });
                        }
                    };
                let (prepared, delivery) = match prepared {
                    dreamvm_port::SelectedPortExitPreparation::Missing(source) => {
                        let request = pending_request.take();
                        let armed =
                            match task.interp.arm_direct_port_call(request) {
                                Ok(armed) => armed,
                                Err((failure, request)) => {
                                    if let Err(payload) = std::panic::catch_unwind(
                                        std::panic::AssertUnwindSafe(|| drop(source)),
                                    ) {
                                        crate::host_attachment::retire_panic_contained(payload);
                                    }
                                    if let Err(payload) = request.retire() {
                                        crate::host_attachment::retire_panic_contained(payload);
                                    }
                                    return Err(failure);
                                }
                            };
                        task.interp.finish_direct_port_return_word(armed, word);
                        retain_first_panic(
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(source))),
                            &mut containment.terminal.holder_drop_panic,
                        );
                        if containment.terminal.holder_drop_panic.is_some() {
                            return Ok(RunningSelectedPortSettlement::PostpublicationIncident(
                                containment,
                            ));
                        }
                        return Ok(RunningSelectedPortSettlement::Continue);
                    }
                    dreamvm_port::SelectedPortExitPreparation::Live(prepared) => {
                        let caller = self.process().pid.clone();
                        let delivery = self.prepare_selected_port_link_cohort(&prepared, &caller);
                        let delivery =
                            match delivery {
                                Ok(delivery) => delivery,
                                Err(()) => {
                                    if let Err(payload) = std::panic::catch_unwind(
                                        std::panic::AssertUnwindSafe(|| drop(prepared)),
                                    ) {
                                        crate::host_attachment::retire_panic_contained(payload);
                                    }
                                    return Err(ResidentStatelessBifFailure::TerminalInstall);
                                }
                            };
                        (prepared, delivery)
                    }
                };
                let request = pending_request.take();
                let armed = match task.interp.arm_direct_port_call(request) {
                    Ok(armed) => armed,
                    Err((failure, request)) => {
                        if let Err(payload) =
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                for delivery in delivery {
                                    if let Err(payload) = std::panic::catch_unwind(
                                        std::panic::AssertUnwindSafe(|| drop(delivery)),
                                    ) {
                                        crate::host_attachment::retire_panic_contained(payload);
                                    }
                                }
                                drop(prepared);
                            }))
                        {
                            crate::host_attachment::retire_panic_contained(payload);
                        }
                        if let Err(payload) = request.retire() {
                            crate::host_attachment::retire_panic_contained(payload);
                        }
                        return Err(failure);
                    }
                };
                task.interp.finish_direct_port_return_word(armed, word);
                let committed = prepared.commit();
                let profiled = committed.profile_captured();
                let _ = self.services.unregister_port(&port);
                for delivery in delivery {
                    let publication = dreamvm_process::commit_prepared_resident_port_exit(
                        &mut self.context,
                        delivery,
                    );
                    match publication {
                        Ok(commit) if commit.must_drain_self() => {
                            self.context.residents.request_self_signal_drain();
                        }
                        Ok(_) => {}
                        Err(payload) => retain_first_panic(
                            Err(payload),
                            &mut containment.terminal.holder_drop_panic,
                        ),
                    }
                }
                let (closed, reason, replaced_reason) = committed.into_parts();
                let (_closed_port, _owner, port_data) = closed.into_parts();
                if port_data.is_some() {
                    task.interp.retain_resident_code_mutation_retirement(
                        dreamvm_interp::ResidentCodeMutationRetirement::PortSources(port_data),
                    );
                }
                retain_first_panic(
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(reason))),
                    &mut containment.terminal.holder_drop_panic,
                );
                retain_first_panic(
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        drop(replaced_reason)
                    })),
                    &mut containment.terminal.holder_drop_panic,
                );
                if containment.terminal.holder_drop_panic.is_some() {
                    return Ok(RunningSelectedPortSettlement::PostpublicationIncident(
                        containment,
                    ));
                }
                return Ok(if profiled {
                    RunningSelectedPortSettlement::ProfiledContinue {
                        resume_ip: task.interp.ip,
                    }
                } else {
                    RunningSelectedPortSettlement::Continue
                });
            }
            ResidentPortCallRecipe::Monitor { target } => {
                let caller = self.process().pid.clone();
                let monitor_ref = self.services.mint_ref();
                let terminal_plan = PreparedTermBuildPlan::build(0, {
                    let monitor_ref = monitor_ref.clone();
                    move |builder, roots| {
                        if !roots.is_empty() {
                            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                        }
                        let reference = builder.reference(monitor_ref)?;
                        builder.select_result(reference)
                    }
                })
                .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                let RunningResidentStatelessBuild {
                    built,
                    retirement_incident,
                } = self.build_running_resident_stateless_term(
                    task,
                    heap_scope,
                    terminal_plan,
                    Vec::new(),
                )?;
                let settlement = (|| {
                    let (port, registered_name, object) = match target {
                        dreamvm_interp::ResidentPortTarget::Port(port) => (
                            Some(port.clone()),
                            None,
                            dreamvm_port::PortDownObject::Handle(port),
                        ),
                        dreamvm_interp::ResidentPortTarget::Registered(name) => {
                            let name = dreamvm_term::AtomIndex::pack(name, 0, 0);
                            let port = match self.services.whereis_name(&name) {
                                Some(RegName::Port(port)) => Some(port),
                                _ => None,
                            };
                            (
                                port,
                                Some(name.clone()),
                                dreamvm_port::PortDownObject::Name(name),
                            )
                        }
                    };
                    let target = match port {
                        Some(port) => port_table
                            .prepare_port_monitor(&port, &caller, &monitor_ref)
                            .map_err(|error| match error {
                                dreamvm_port::PortIdentityError::Storage => {
                                    ResidentStatelessBifFailure::TerminalInstall
                                }
                                dreamvm_port::PortIdentityError::NonLocalPid
                                | dreamvm_port::PortIdentityError::NonLocalPort
                                | dreamvm_port::PortIdentityError::NonLocalRef => {
                                    ResidentStatelessBifFailure::Dispatch
                                }
                            })?
                            .map(|prepared| (port, prepared)),
                        None => None,
                    };
                    if let Some((port, target)) = target {
                        let origin = self
                            .process_mut()
                            .prepare_port_monitor_origin(monitor_ref.clone())
                            .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?
                            .ok_or(ResidentStatelessBifFailure::Dispatch)?;
                        let request = pending_request.take();
                        let armed = match task.interp.arm_direct_port_call(request) {
                            Ok(armed) => armed,
                            Err((failure, request)) => {
                                if let Err(payload) = request.retire() {
                                    crate::host_attachment::retire_panic_contained(payload);
                                }
                                return Err(failure);
                            }
                        };
                        task.interp.finish_direct_port_return_build(armed, built);
                        target.commit(dreamvm_port::PortMonitor {
                            mref: monitor_ref,
                            observer: caller,
                            name: registered_name.clone(),
                        });
                        origin.commit(dreamvm_process::PortMonitorOut {
                            home: port_table.original_home(),
                            port,
                            name: registered_name,
                        });
                    } else {
                        let pending = port_table
                            .prepare_port_monitor_noproc(caller, monitor_ref, object)
                            .map_err(|error| match error {
                                dreamvm_port::PortIdentityError::Storage => {
                                    ResidentStatelessBifFailure::TerminalInstall
                                }
                                dreamvm_port::PortIdentityError::NonLocalPid
                                | dreamvm_port::PortIdentityError::NonLocalPort
                                | dreamvm_port::PortIdentityError::NonLocalRef => {
                                    ResidentStatelessBifFailure::Dispatch
                                }
                            })?;
                        let request = pending_request.take();
                        let armed = match task.interp.arm_direct_port_call(request) {
                            Ok(armed) => armed,
                            Err((failure, request)) => {
                                if let Err(payload) = request.retire() {
                                    crate::host_attachment::retire_panic_contained(payload);
                                }
                                return Err(failure);
                            }
                        };
                        task.interp.finish_direct_port_return_build(armed, built);
                        pending.commit();
                    }
                    Ok(RunningSelectedPortSettlement::Continue)
                })();
                report_running_resident_stateless_build_retirement(
                    retirement_incident,
                    "direct-port-monitor",
                );
                return settlement;
            }
            ResidentPortCallRecipe::Demonitor { reference, options } => {
                let origin = self.process().selected_port_monitor_origin(&reference);
                let prepared = port_table
                    .prepare_port_demonitor(
                        origin.as_ref().map(|origin| &origin.port),
                        &reference,
                        options.flush,
                    )
                    .map_err(|error| match error {
                        dreamvm_port::PortIdentityError::Storage => {
                            ResidentStatelessBifFailure::TerminalInstall
                        }
                        dreamvm_port::PortIdentityError::NonLocalPid
                        | dreamvm_port::PortIdentityError::NonLocalPort
                        | dreamvm_port::PortIdentityError::NonLocalRef => {
                            ResidentStatelessBifFailure::Dispatch
                        }
                    })?;
                let result = !options.info || prepared.was_active();
                let atom = self
                    .context
                    .state
                    .arc_atom_table()
                    .intern(if result { "true" } else { "false" })
                    .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                let word = task
                    .interp
                    .prepare_direct_port_atom_return(heap_scope, &atom)?;
                let flush = if options.flush {
                    Some(
                        self.prepare_running_deferred_monitor_flush(
                            task,
                            std::slice::from_ref(&reference),
                        )
                        .map_err(|()| ResidentStatelessBifFailure::TerminalInstall)?,
                    )
                } else {
                    None
                };
                let mut containment =
                    self.prepare_running_process_bif_postpublication_containment()?;
                let request = pending_request.take();
                let armed = match task.interp.arm_direct_port_call(request) {
                    Ok(armed) => armed,
                    Err((failure, request)) => {
                        if let Err(payload) = request.retire() {
                            crate::host_attachment::retire_panic_contained(payload);
                        }
                        return Err(failure);
                    }
                };

                // The boolean terminal is private until every fallible build
                // and continuation admission has completed. The following
                // target, origin, and tagged-mailbox removals are allocation
                // free and therefore cannot strand a published partial effect.
                task.interp.finish_direct_port_return_word(armed, word);
                if let Some(flush) = flush {
                    self.commit_running_deferred_monitor_flush(task, flush);
                }
                let pending_down = prepared.commit();
                let _origin = self
                    .process_mut()
                    .take_selected_port_monitor_origin(&reference);
                if options.flush {
                    let _delivered = self.with_resident_ops(heap_scope, |residents| {
                        residents.remove_exact_current_delivered_monitor_down(&reference)
                    });
                }
                if let Some(pending_down) = pending_down {
                    retain_first_panic(
                        pending_down.retire(),
                        &mut containment.terminal.holder_drop_panic,
                    );
                }
                if containment.terminal.holder_drop_panic.is_some() {
                    return Ok(RunningSelectedPortSettlement::PostpublicationIncident(
                        containment,
                    ));
                }
                return Ok(RunningSelectedPortSettlement::Continue);
            }
            ResidentPortCallRecipe::Unlink { port } => {
                // Admission is complete before the owner link can change. The
                // fixed result word and lexical continuation are therefore
                // both private and infallibly consumable once the lower table
                // operation commits.
                let atom = self
                    .context
                    .state
                    .arc_atom_table()
                    .intern("true")
                    .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                let word = task
                    .interp
                    .prepare_direct_port_atom_return(heap_scope, &atom)?;
                let caller = self.process().pid.clone();
                let prepared = port_table
                    .prepare_port_unlink(&port, &caller)
                    .map_err(|error| match error {
                        dreamvm_port::PortIdentityError::Storage => {
                            ResidentStatelessBifFailure::TerminalInstall
                        }
                        dreamvm_port::PortIdentityError::NonLocalPid
                        | dreamvm_port::PortIdentityError::NonLocalPort
                        | dreamvm_port::PortIdentityError::NonLocalRef => {
                            ResidentStatelessBifFailure::Dispatch
                        }
                    })?;
                let request = pending_request.take();
                let armed = match task.interp.arm_direct_port_call(request) {
                    Ok(armed) => armed,
                    Err((failure, request)) => {
                        if let Err(payload) = request.retire() {
                            crate::host_attachment::retire_panic_contained(payload);
                        }
                        return Err(failure);
                    }
                };
                task.interp.finish_direct_port_return_word(armed, word);
                self.process_mut()
                    .commit_selected_port_link_priority(port.clone(), false);
                let profiled = prepared.commit();
                return Ok(if profiled {
                    RunningSelectedPortSettlement::ProfiledContinue {
                        resume_ip: task.interp.ip,
                    }
                } else {
                    RunningSelectedPortSettlement::Continue
                });
            }
            recipe => {
                if let Err(payload) = recipe.retire() {
                    crate::host_attachment::retire_panic_contained(payload);
                }
                return Err(ResidentStatelessBifFailure::Dispatch);
            }
        };

        enum PreparedPortTerminal {
            Word(dreamvm_term::ExecutionWord),
            Build(RunningResidentStatelessBuild),
        }

        let prepared_terminal = match settlement {
            ResidentPortSettlementPlan::Bool(value) => {
                let atom = self
                    .context
                    .state
                    .arc_atom_table()
                    .intern(if value { "true" } else { "false" })
                    .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                PreparedPortTerminal::Word(
                    task.interp
                        .prepare_direct_port_atom_return(heap_scope, &atom)?,
                )
            }
            ResidentPortSettlementPlan::Atom(atom) => {
                let atom = self
                    .context
                    .state
                    .arc_atom_table()
                    .intern(atom.as_str())
                    .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                PreparedPortTerminal::Word(
                    task.interp
                        .prepare_direct_port_atom_return(heap_scope, &atom)?,
                )
            }
            ResidentPortSettlementPlan::Port(port) => {
                let plan = PreparedTermBuildPlan::build(0, move |builder, roots| {
                    if !roots.is_empty() {
                        return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                    }
                    let value = builder.port(port)?;
                    builder.select_result(value)
                })
                .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                PreparedPortTerminal::Build(self.build_running_resident_stateless_term(
                    task,
                    heap_scope,
                    plan,
                    Vec::new(),
                )?)
            }
            ResidentPortSettlementPlan::Ref(reference) => {
                let plan = PreparedTermBuildPlan::build(0, move |builder, roots| {
                    if !roots.is_empty() {
                        return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                    }
                    let value = builder.reference(reference)?;
                    builder.select_result(value)
                })
                .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                PreparedPortTerminal::Build(self.build_running_resident_stateless_term(
                    task,
                    heap_scope,
                    plan,
                    Vec::new(),
                )?)
            }
            ResidentPortSettlementPlan::Argument(index) => {
                PreparedPortTerminal::Word(task.interp.prepare_direct_port_argument_return(
                    pending_request.as_ref(),
                    usize::from(index),
                )?)
            }
            ResidentPortSettlementPlan::Build(ResidentPortBuildPlan::Ports(ports)) => {
                let plan = PreparedTermBuildPlan::build(0, move |builder, roots| {
                    if !roots.is_empty() {
                        return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                    }
                    let mut list = builder.nil()?;
                    for port in ports.into_iter().rev() {
                        let port = builder.port(port)?;
                        list = builder.cons(port, list)?;
                    }
                    builder.select_result(list)
                })
                .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                PreparedPortTerminal::Build(self.build_running_resident_stateless_term(
                    task,
                    heap_scope,
                    plan,
                    Vec::new(),
                )?)
            }
            ResidentPortSettlementPlan::Build(ResidentPortBuildPlan::Info {
                snapshot,
                item,
                registered_name,
                monitored_by,
            }) => {
                let plan = selected_port_info_term_plan(
                    snapshot.as_ref(),
                    item,
                    registered_name.as_ref(),
                    &monitored_by,
                )?;
                PreparedPortTerminal::Build(self.build_running_resident_stateless_term(
                    task,
                    heap_scope,
                    plan,
                    Vec::new(),
                )?)
            }
            ResidentPortSettlementPlan::Build(ResidentPortBuildPlan::Data(
                dreamvm_port::SelectedPortDataSnapshot::Undefined,
            )) => {
                let atom = self
                    .context
                    .state
                    .arc_atom_table()
                    .intern("undefined")
                    .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                PreparedPortTerminal::Word(
                    task.interp
                        .prepare_direct_port_atom_return(heap_scope, &atom)?,
                )
            }
            ResidentPortSettlementPlan::Build(ResidentPortBuildPlan::Data(
                dreamvm_port::SelectedPortDataSnapshot::Value(source),
            )) => PreparedPortTerminal::Build(
                self.build_running_owned_value(task, heap_scope, source)?,
            ),
            ResidentPortSettlementPlan::Write {
                outcome,
                suspended: _,
                return_role,
            } => {
                let role = || match return_role {
                    dreamvm_port::ResidentPortReturnRole::True => {
                        let atom = self
                            .context
                            .state
                            .arc_atom_table()
                            .intern("true")
                            .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                        Ok(PreparedPortTerminal::Word(
                            task.interp
                                .prepare_direct_port_atom_return(heap_scope, &atom)?,
                        ))
                    }
                    dreamvm_port::ResidentPortReturnRole::False => {
                        let atom = self
                            .context
                            .state
                            .arc_atom_table()
                            .intern("false")
                            .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                        Ok(PreparedPortTerminal::Word(
                            task.interp
                                .prepare_direct_port_atom_return(heap_scope, &atom)?,
                        ))
                    }
                    dreamvm_port::ResidentPortReturnRole::Argument(index) => {
                        Ok(PreparedPortTerminal::Word(
                            task.interp.prepare_direct_port_argument_return(
                                pending_request.as_ref(),
                                usize::from(index),
                            )?,
                        ))
                    }
                    dreamvm_port::ResidentPortReturnRole::Atom => {
                        Err(ResidentStatelessBifFailure::Dispatch)
                    }
                };
                match outcome {
                    dreamvm_port::SelectedPortWriteOutcome::Command(admission) => match admission {
                        dreamvm_resources::native_trap::SelectedTrapAdmission::Immediate(
                            dreamvm_port::PortWriteCompletion::Success,
                        ) => role()?,
                        dreamvm_resources::native_trap::SelectedTrapAdmission::Immediate(
                            dreamvm_port::PortWriteCompletion::Error,
                        ) => {
                            return Err(ResidentStatelessBifFailure::Dispatch);
                        }
                        dreamvm_resources::native_trap::SelectedTrapAdmission::Trap(future) => {
                            let request = pending_request.take();
                            let armed = match task.interp.arm_direct_port_call(request) {
                                Ok(armed) => armed,
                                Err((failure, request)) => {
                                    if let Err(payload) = request.retire() {
                                        crate::host_attachment::retire_panic_contained(payload);
                                    }
                                    return Err(failure);
                                }
                            };
                            return Ok(RunningSelectedPortSettlement::Trap {
                                request: armed,
                                future,
                            });
                        }
                    },
                    outcome @ dreamvm_port::SelectedPortWriteOutcome::Return(_) => {
                        let retired =
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                drop(outcome)
                            }));
                        if let Err(payload) = retired {
                            crate::host_attachment::retire_panic_contained(payload);
                        }
                        return Err(ResidentStatelessBifFailure::Dispatch);
                    }
                }
            }
            settlement => {
                if let Err(payload) = settlement.retire() {
                    crate::host_attachment::retire_panic_contained(payload);
                }
                return Err(ResidentStatelessBifFailure::Dispatch);
            }
        };

        let retirement_incident = match &prepared_terminal {
            PreparedPortTerminal::Word(_) => false,
            PreparedPortTerminal::Build(build) => build.retirement_incident,
        };
        let request = pending_request.take();
        let armed = match task.interp.arm_direct_port_call(request) {
            Ok(armed) => armed,
            Err((failure, request)) => {
                if let Err(payload) = request.retire() {
                    crate::host_attachment::retire_panic_contained(payload);
                }
                report_running_resident_stateless_build_retirement(
                    retirement_incident,
                    "direct-port-terminal-failure",
                );
                return Err(failure);
            }
        };
        if charge_info {
            // OTP io.c::erts_port_info charges ERTS_PORT_REDS_INFO only
            // after a successful live port result (CONTEXT_REDS / 100).
            task.interp.charge_resident_stateless_bif_cost(40);
        }
        match prepared_terminal {
            PreparedPortTerminal::Word(word) => {
                task.interp.finish_direct_port_return_word(armed, word);
            }
            PreparedPortTerminal::Build(RunningResidentStatelessBuild { built, .. }) => {
                task.interp.finish_direct_port_return_build(armed, built);
            }
        }
        report_running_resident_stateless_build_retirement(
            retirement_incident,
            "direct-port-terminal",
        );
        let profiled = info_activity.is_some_and(dreamvm_port::PreparedPortInfoActivity::commit);
        Ok(if profiled {
            RunningSelectedPortSettlement::ProfiledContinue {
                resume_ip: task.interp.ip,
            }
        } else {
            RunningSelectedPortSettlement::Continue
        })
    }

    /// Finish a direct process-BIF port exit using the canonical borrowed close.
    ///
    /// Prevalidate the exact Boolean terminal, link delivery,
    /// and containment before publishing the return and closing the port.
    /// The close receipt borrows the sole table until its allocation-free commit.
    pub(crate) fn settle_running_selected_direct_port_exit(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        port_table: &mut dreamvm_port::PortTable,
        call: dreamvm_interp::ResidentProcessBifCall,
        port: dreamvm_term::Port,
        reason: dreamvm_term::OwnedTerm,
    ) -> Result<RunningSelectedProcessBifSettlement, dreamvm_interp::ResidentStatelessBifFailure>
    {
        use dreamvm_interp::ResidentStatelessBifFailure;

        let admission = (|| {
            let atom = self
                .context
                .state
                .arc_atom_table()
                .intern("true")
                .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
            task.interp
                .prepare_direct_process_bif_return_atom(heap_scope, &call, &atom)?;
            let containment = self.prepare_running_process_bif_postpublication_containment()?;
            Ok::<_, ResidentStatelessBifFailure>((atom, containment))
        })();
        let (atom, mut containment) = match admission {
            Ok(admission) => admission,
            Err(failure) => {
                if let Err(payload) =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(reason)))
                {
                    crate::host_attachment::retire_panic_contained(payload);
                }
                return Err(failure);
            }
        };
        let prepared = match dreamvm_port::prepare_port_exit_owned(port.clone(), reason, port_table)
        {
            Ok(prepared) => prepared,
            Err(rejection) => {
                let (error, source) = rejection.into_parts();
                if let Err(payload) =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(source)))
                {
                    crate::host_attachment::retire_panic_contained(payload);
                }
                return Err(match error {
                    dreamvm_port::PortIdentityError::Storage => {
                        ResidentStatelessBifFailure::TerminalInstall
                    }
                    dreamvm_port::PortIdentityError::NonLocalPid
                    | dreamvm_port::PortIdentityError::NonLocalPort
                    | dreamvm_port::PortIdentityError::NonLocalRef => {
                        ResidentStatelessBifFailure::Dispatch
                    }
                });
            }
        };
        let (prepared, delivery) = match prepared {
            dreamvm_port::SelectedPortExitPreparation::Missing(source) => {
                if let Err(failure) = task
                    .interp
                    .finish_direct_process_bif_return_atom(heap_scope, call, &atom)
                {
                    if let Err(payload) =
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(source)))
                    {
                        crate::host_attachment::retire_panic_contained(payload);
                    }
                    return Err(failure);
                }
                retain_first_panic(
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(source))),
                    &mut containment.terminal.holder_drop_panic,
                );
                if containment.terminal.holder_drop_panic.is_some() {
                    return Ok(
                        RunningSelectedProcessBifSettlement::PostpublicationIncident(containment),
                    );
                }
                return Ok(RunningSelectedProcessBifSettlement::Continue);
            }
            dreamvm_port::SelectedPortExitPreparation::Live(prepared) => {
                let caller = self.process().pid.clone();
                let delivery = self.prepare_selected_port_link_cohort(&prepared, &caller);
                let delivery = match delivery {
                    Ok(delivery) => delivery,
                    Err(()) => {
                        if let Err(payload) =
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                drop(prepared)
                            }))
                        {
                            crate::host_attachment::retire_panic_contained(payload);
                        }
                        return Err(ResidentStatelessBifFailure::TerminalInstall);
                    }
                };
                (prepared, delivery)
            }
        };
        if let Err(failure) = task
            .interp
            .finish_direct_process_bif_return_atom(heap_scope, call, &atom)
        {
            if let Err(payload) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                for delivery in delivery {
                    if let Err(payload) =
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(delivery)))
                    {
                        crate::host_attachment::retire_panic_contained(payload);
                    }
                }
                drop(prepared);
            })) {
                crate::host_attachment::retire_panic_contained(payload);
            }
            return Err(failure);
        }
        let committed = prepared.commit();
        let profiled = committed.profile_captured();
        let _ = self.services.unregister_port(&port);
        for delivery in delivery {
            let publication =
                dreamvm_process::commit_prepared_resident_port_exit(&mut self.context, delivery);
            match publication {
                Ok(commit) if commit.must_drain_self() => {
                    self.context.residents.request_self_signal_drain();
                }
                Ok(_) => {}
                Err(payload) => {
                    retain_first_panic(Err(payload), &mut containment.terminal.holder_drop_panic)
                }
            }
        }
        let (closed, reason, replaced_reason) = committed.into_parts();
        let (_closed_port, _owner, port_data) = closed.into_parts();
        if port_data.is_some() {
            task.interp.retain_resident_code_mutation_retirement(
                dreamvm_interp::ResidentCodeMutationRetirement::PortSources(port_data),
            );
        }
        retain_first_panic(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(reason))),
            &mut containment.terminal.holder_drop_panic,
        );
        retain_first_panic(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(replaced_reason))),
            &mut containment.terminal.holder_drop_panic,
        );
        if containment.terminal.holder_drop_panic.is_some() {
            return Ok(RunningSelectedProcessBifSettlement::PostpublicationIncident(containment));
        }
        Ok(if profiled {
            RunningSelectedProcessBifSettlement::DirectProcessBifYield {
                resume_ip: task.interp.ip,
            }
        } else {
            RunningSelectedProcessBifSettlement::Continue
        })
    }

    /// Settle one selected explicit port exit after its reason is detached.
    ///
    /// Every destination route, close cohort, terminal word, and owner-exit
    /// containment seat is private before the lexical terminal publishes.
    /// The borrowed close then commits allocation-free, followed by the
    /// already-prepared link signal and contained source retirement.
    #[allow(
        clippy::too_many_arguments,
        reason = "the caller roots and port owner consume the detached exit reason with its exact missing-port semantics"
    )]
    fn prepare_selected_port_link_cohort(
        &self,
        prepared: &dreamvm_port::PreparedOwnedPortExit<'_>,
        caller: &dreamvm_term::Pid,
    ) -> Result<Vec<dreamvm_process::PreparedResidentPortExitDelivery>, ()> {
        prepare_selected_port_link_cohort(self.context.state, prepared, caller)
    }

    pub(crate) fn settle_running_classic_datagram(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        mut pending: crate::classic_datagram::PendingResidentClassicDatagram,
    ) -> RunningResidentMaterialization<
        crate::classic_datagram::PendingResidentClassicDatagram,
        dreamvm_interp::ResidentStatelessBifFailure,
    > {
        use crate::classic_datagram::ClassicDatagramPreparationProgress as Progress;
        use dreamvm_etf::{
            SelectedEtfDecodeEffect as Effect, SelectedEtfDecodeEffectResolution as Resolution,
        };
        let prepared = pending
            .preparation
            .as_mut()
            .expect("one original UDP preparation");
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
                            return RunningResidentMaterialization::Retry(pending);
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
                return RunningResidentMaterialization::Retry(pending);
            }
            Progress::Pending { .. } | Progress::Retry { .. } => {
                return RunningResidentMaterialization::Retry(pending);
            }
            Progress::Ready { .. } => {}
        }
        if prepared.prepare_payload().is_err() {
            return RunningResidentMaterialization::Retry(pending);
        }
        let activity = match prepared
            .activity_source()
            .expect("canonical UDP has its original profile source")
            .reserve()
        {
            Ok(activity) => activity,
            Err(()) => return RunningResidentMaterialization::Retry(pending),
        };
        let notice = if let Some(tag) = prepared.caller_tag() {
            match pending.deliveries.prepare_inet_reply_notice(
                self.process().pid.clone(),
                pending.port.clone(),
                std::sync::Arc::clone(tag),
            ) {
                Ok(notice) => Some(notice),
                Err((_failure, _same_tag)) => {
                    return RunningResidentMaterialization::Retry(pending);
                }
            }
        } else {
            None
        };
        let atom = match self.context.state.arc_atom_table().intern("true") {
            Ok(atom) => atom,
            Err(_) => return RunningResidentMaterialization::Retry(pending),
        };
        let word = match task
            .interp
            .prepare_direct_port_atom_return(heap_scope, &atom)
        {
            Ok(word) => word,
            Err(_) => return RunningResidentMaterialization::Retry(pending),
        };
        let request = pending
            .request
            .take()
            .expect("one original command request");
        let armed = match task.interp.arm_direct_port_call(request) {
            Ok(armed) => armed,
            Err((_failure, request)) => {
                pending.request = Some(request);
                return RunningResidentMaterialization::Retry(pending);
            }
        };
        let preparation = pending
            .preparation
            .take()
            .expect("one original callback source");
        let callback = crate::classic_datagram::prepare_classic_datagram_callback(
            preparation,
            notice,
            activity,
            &pending.runtime,
            pending.home.clone(),
            pending.port.clone(),
        );
        task.interp.finish_direct_port_return_word(armed, word);
        pending.published = Some(callback);
        RunningResidentMaterialization::Retry(pending)
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "explicit original source and destination loans preserve the settlement boundary"
    )]
    fn settle_running_selected_port_exit_effect(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        port_table: &mut dreamvm_port::PortTable,
        request: dreamvm_interp::ResidentPortSettlementRequest,
        port: dreamvm_term::Port,
        reason: dreamvm_term::OwnedTerm,
        missing_is_success: bool,
    ) -> Result<RunningSelectedPortSettlement, dreamvm_interp::ResidentStatelessBifFailure> {
        use dreamvm_interp::ResidentStatelessBifFailure;

        let mut pending_request = PendingSelectedPortRequest::new(request);
        let atom = self
            .context
            .state
            .arc_atom_table()
            .intern("true")
            .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
        let word = task
            .interp
            .prepare_direct_port_atom_return(heap_scope, &atom)?;
        let mut containment = self.prepare_running_process_bif_postpublication_containment()?;
        let prepared = match dreamvm_port::prepare_port_exit_owned(port.clone(), reason, port_table)
        {
            Ok(prepared) => prepared,
            Err(rejection) => {
                let (error, source) = rejection.into_parts();
                if let Err(payload) =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(source)))
                {
                    crate::host_attachment::retire_panic_contained(payload);
                }
                return Err(match error {
                    dreamvm_port::PortIdentityError::Storage => {
                        ResidentStatelessBifFailure::TerminalInstall
                    }
                    dreamvm_port::PortIdentityError::NonLocalPid
                    | dreamvm_port::PortIdentityError::NonLocalPort
                    | dreamvm_port::PortIdentityError::NonLocalRef => {
                        ResidentStatelessBifFailure::Dispatch
                    }
                });
            }
        };
        let (prepared, delivery) = match prepared {
            dreamvm_port::SelectedPortExitPreparation::Missing(source) => {
                if !missing_is_success {
                    if let Err(payload) =
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(source)))
                    {
                        crate::host_attachment::retire_panic_contained(payload);
                    }
                    return Err(ResidentStatelessBifFailure::Dispatch);
                }
                let request = pending_request.take();
                let armed = match task.interp.arm_direct_port_call(request) {
                    Ok(armed) => armed,
                    Err((failure, request)) => {
                        if let Err(payload) =
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(source)))
                        {
                            crate::host_attachment::retire_panic_contained(payload);
                        }
                        if let Err(payload) = request.retire() {
                            crate::host_attachment::retire_panic_contained(payload);
                        }
                        return Err(failure);
                    }
                };
                task.interp.finish_direct_port_return_word(armed, word);
                retain_first_panic(
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(source))),
                    &mut containment.terminal.holder_drop_panic,
                );
                if containment.terminal.holder_drop_panic.is_some() {
                    return Ok(RunningSelectedPortSettlement::PostpublicationIncident(
                        containment,
                    ));
                }
                return Ok(RunningSelectedPortSettlement::Continue);
            }
            dreamvm_port::SelectedPortExitPreparation::Live(prepared) => {
                let caller = self.process().pid.clone();
                let delivery = self.prepare_selected_port_link_cohort(&prepared, &caller);
                let delivery = match delivery {
                    Ok(delivery) => delivery,
                    Err(()) => {
                        if let Err(payload) =
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                drop(prepared)
                            }))
                        {
                            crate::host_attachment::retire_panic_contained(payload);
                        }
                        return Err(ResidentStatelessBifFailure::TerminalInstall);
                    }
                };
                (prepared, delivery)
            }
        };
        let request = pending_request.take();
        let armed = match task.interp.arm_direct_port_call(request) {
            Ok(armed) => armed,
            Err((failure, request)) => {
                if let Err(payload) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    for delivery in delivery {
                        if let Err(payload) =
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                drop(delivery)
                            }))
                        {
                            crate::host_attachment::retire_panic_contained(payload);
                        }
                    }
                    drop(prepared);
                })) {
                    crate::host_attachment::retire_panic_contained(payload);
                }
                if let Err(payload) = request.retire() {
                    crate::host_attachment::retire_panic_contained(payload);
                }
                return Err(failure);
            }
        };
        task.interp.finish_direct_port_return_word(armed, word);
        let committed = prepared.commit();
        let profiled = committed.profile_captured();
        let _ = self.services.unregister_port(&port);
        for delivery in delivery {
            let publication =
                dreamvm_process::commit_prepared_resident_port_exit(&mut self.context, delivery);
            match publication {
                Ok(commit) if commit.must_drain_self() => {
                    self.context.residents.request_self_signal_drain();
                }
                Ok(_) => {}
                Err(payload) => {
                    retain_first_panic(Err(payload), &mut containment.terminal.holder_drop_panic)
                }
            }
        }
        let (closed, reason, replaced_reason) = committed.into_parts();
        let (_closed_port, _owner, port_data) = closed.into_parts();
        if port_data.is_some() {
            task.interp.retain_resident_code_mutation_retirement(
                dreamvm_interp::ResidentCodeMutationRetirement::PortSources(port_data),
            );
        }
        retain_first_panic(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(reason))),
            &mut containment.terminal.holder_drop_panic,
        );
        retain_first_panic(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(replaced_reason))),
            &mut containment.terminal.holder_drop_panic,
        );
        if containment.terminal.holder_drop_panic.is_some() {
            return Ok(RunningSelectedPortSettlement::PostpublicationIncident(
                containment,
            ));
        }
        Ok(if profiled {
            RunningSelectedPortSettlement::ProfiledContinue {
                resume_ip: task.interp.ip,
            }
        } else {
            RunningSelectedPortSettlement::Continue
        })
    }
}
