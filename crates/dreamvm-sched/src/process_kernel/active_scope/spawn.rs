//! Selected spawn settlement: local, native, remote and distributed spawn requests.

use crate::process_kernel::*;

#[cfg(feature = "beam")]
impl<'scope> ActiveBeamKernelResidentScope<'scope> {
    /// Atomically install one completed selected distributed-spawn request.
    ///
    /// Both the daemon FIFO seat and the exact requester's reply-state map seat
    /// are reserved while the current resident remains withdrawn. Only after
    /// both reservations succeed are the detached argument, option, reply-tag,
    /// and monitor-tag roles split from their source-conserving holder.
    pub(crate) fn install_running_selected_dist_spawn(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        pending: crate::task::PendingResidentDistSpawn,
    ) -> RunningResidentMaterialization<
        crate::task::PendingResidentDistSpawn,
        dreamvm_interp::ResidentStatelessBifFailure,
    > {
        use dreamvm_interp::ResidentStatelessBifFailure;

        let publication = pending.into_inner();
        if let Some(local_error) = publication.ready.local_error.clone() {
            let mut output = Vec::new();
            if output.try_reserve_exact(1).is_err() || output.capacity() != 1 {
                return RunningResidentMaterialization::Retry(
                    crate::task::PendingResidentDistSpawn::new(publication),
                );
            }
            output.push(heap_scope.non_value());
            let mut output = output.into_boxed_slice();
            let mut owned = Vec::new();
            if owned.try_reserve_exact(1).is_err() || owned.capacity() != 1 {
                return RunningResidentMaterialization::Retry(
                    crate::task::PendingResidentDistSpawn::new(publication),
                );
            }
            let request_ref = publication.request_ref.clone();
            let plan = match dreamvm_term::PreparedTermBuildPlan::build(1, move |builder, roots| {
                let reply_tag = builder.existing(
                    roots
                        .get(0)
                        .ok_or(dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                )?;
                let request_ref = builder.reference(request_ref)?;
                let error = builder.atom(erly_symbols::Atom::known("error"))?;
                let reason = builder.atom(local_error)?;
                let reply = builder.tuple(&[reply_tag, request_ref, error, reason])?;
                builder.select_result(reply)
            }) {
                Ok(plan) => plan,
                Err(_) => {
                    return RunningResidentMaterialization::Retry(
                        crate::task::PendingResidentDistSpawn::new(publication),
                    );
                }
            };
            let data_mode = dreamvm_process::inbox::InboxMessageDataMode::from_off_heap(
                self.process().effective_message_queue_data_off_heap(),
            );
            let reservation = match self
                .process_mut()
                .inbox
                .reserve_message_insertion_with_mode(
                    dreamvm_process::InboxMessageTokenPurpose::Preserve,
                    false,
                    1,
                    data_mode,
                ) {
                Ok(reservation) => reservation,
                Err(_) => {
                    return RunningResidentMaterialization::Retry(
                        crate::task::PendingResidentDistSpawn::new(publication),
                    );
                }
            };
            let dreamvm_process::SelectedDistSpawnPublication { ready, .. } = publication;
            let (args, options, reply_tag, monitor_tag, retirement_incident) =
                ready.roles.into_parts();
            owned.push(reply_tag);
            let retired_unused = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                drop((args, options, monitor_tag));
            }))
            .err();
            if retirement_incident || retired_unused.is_some() {
                if let Some(incident) = retired_unused {
                    crate::host_attachment::retire_panic_contained(incident);
                }
                let _ = self
                    .process_mut()
                    .inbox
                    .cancel_message_insertion(reservation);
                if let Err(incident) =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(owned)))
                {
                    crate::host_attachment::retire_panic_contained(incident);
                }
                return RunningResidentMaterialization::Fatal(
                    ResidentStatelessBifFailure::TerminalInstall,
                );
            }
            let atom_table = self.context.state.arc_atom_table();
            let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
            let root_plan = RootCountPlan::running(
                self.process(),
                &task.interp,
                x_extent,
                y_extent,
                task.parked_apply_task(),
            );
            let incoming_message_allocation = heap_scope.incoming_message_allocation(
                !self.process().effective_message_queue_data_off_heap(),
                task.interp.stack_words,
            );
            let installed = self.with_running_root_inventory(
                task,
                x_extent,
                y_extent,
                root_plan,
                |term_lease, inventory| {
                    install_selected_owned_built_mailbox_message(
                        heap_scope,
                        term_lease,
                        incoming_message_allocation,
                        inventory,
                        &atom_table,
                        owned,
                        plan,
                        &mut output,
                        None,
                    )
                },
            );
            let installed = match installed {
                Ok(Ok(installed)) => installed,
                Ok(Err(_)) | Err(_) => {
                    let _ = self
                        .process_mut()
                        .inbox
                        .cancel_message_insertion(reservation);
                    return RunningResidentMaterialization::Fatal(
                        ResidentStatelessBifFailure::TerminalInstall,
                    );
                }
            };
            let marker_units = self
                .process_mut()
                .inbox
                .publish_reserved_messages_with_fragment_span(
                    reservation,
                    output,
                    installed.fragment_words,
                    installed.fragment_span,
                );
            self.process_mut().add_signal_count_units(marker_units);
            let retirement_incident = installed.retirement_incident;
            return if retirement_incident {
                RunningResidentMaterialization::Fatal(ResidentStatelessBifFailure::TerminalInstall)
            } else {
                RunningResidentMaterialization::Installed
            };
        }
        if self.process().rare_opt().is_some_and(|rare| {
            rare.dist_spawn_reply_state
                .contains_key(&publication.request_ref)
        }) {
            return RunningResidentMaterialization::Fatal(ResidentStatelessBifFailure::Dispatch);
        }
        if self.context.state.reserve_dist_spawn_request().is_err() {
            return RunningResidentMaterialization::Retry(
                crate::task::PendingResidentDistSpawn::new(publication),
            );
        }
        if self
            .process_mut()
            .try_reserve_selected_dist_spawn_reply_state()
            .is_err()
        {
            return RunningResidentMaterialization::Retry(
                crate::task::PendingResidentDistSpawn::new(publication),
            );
        }

        let seq_trace =
            if let Some(prepared) = self.process().prepare_selected_dist_spawn_seq_trace() {
                let mut detach_retirement = None;
                let label = self.process().detach_selected_seq_trace_spawn_label(
                    &prepared,
                    heap_scope,
                    self.context.state.term_domain_lease(),
                    &mut detach_retirement,
                );
                if let Some(cancellation) = detach_retirement {
                    task.interp.retain_resident_code_mutation_retirement(
                        dreamvm_interp::ResidentCodeMutationRetirement::DetachCancellation(
                            cancellation,
                        ),
                    );
                }
                let label = match label {
                    Ok(label) => label,
                    Err(_) => {
                        return RunningResidentMaterialization::Retry(
                            crate::task::PendingResidentDistSpawn::new(publication),
                        );
                    }
                };
                let events = if let Some(vm) = self.vm_registries {
                    let (arguments, options) = publication.ready.roles.trace_roles();
                    match prepare_selected_dist_spawn_send_trace(
                        self.context.state,
                        vm,
                        publication.from.clone(),
                        publication.group_leader.clone(),
                        publication.request_ref.clone(),
                        publication.module.clone(),
                        publication.function.clone(),
                        publication.ready.arity,
                        publication.target_node.as_atom().clone(),
                        arguments,
                        options,
                        &label,
                        prepared.selected_metadata(),
                    ) {
                        Ok(events) => Some(events),
                        Err(ResidentStatelessBifFailure::HolderAllocation) => {
                            return RunningResidentMaterialization::Retry(
                                crate::task::PendingResidentDistSpawn::new(publication),
                            );
                        }
                        Err(error) => return RunningResidentMaterialization::Fatal(error),
                    }
                } else {
                    None
                };
                Some((prepared, label, events))
            } else {
                None
            };

        let dreamvm_process::SelectedDistSpawnPublication {
            target_node,
            from,
            group_leader,
            module,
            function,
            request_ref,
            spawn_request_tag: _,
            ready,
        } = publication;
        let dreamvm_process::SelectedDistSpawnReady {
            arity,
            no_smsg,
            no_emsg,
            link,
            monitor,
            local_error: None,
            roles,
        } = ready
        else {
            unreachable!("a local dist-spawn error does not enter remote publication")
        };
        let (args, options, reply_tag, monitor_tag, retirement_incident) = roles.into_parts();
        if retirement_incident {
            if let Err(incident) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                drop((args, options, reply_tag, monitor_tag));
            })) {
                crate::host_attachment::retire_panic_contained(incident);
            }
            return RunningResidentMaterialization::Fatal(
                ResidentStatelessBifFailure::TerminalInstall,
            );
        }
        let connection_epoch = self
            .context
            .state
            .identity_domain()
            .connected_node_epoch(target_node.as_atom());
        let reply_state = dreamvm_process::DistSpawnReplyState {
            peer_node: target_node.clone(),
            connection_epoch: connection_epoch.clone(),
            reply_tag,
            no_smsg,
            no_emsg,
            link,
            monitor,
            monitor_tag,
        };
        let request = dreamvm_process::PendingDistSpawnRequest {
            target_node,
            connection_epoch,
            from,
            group_leader,
            module,
            function,
            arity,
            args,
            request_ref: request_ref.clone(),
            options,
            trace_token: seq_trace.as_ref().map(|(prepared, label, _)| {
                prepared.selected_metadata().with_owned_label(label.clone())
            }),
        };
        let replaced = self
            .process_mut()
            .rare_mut()
            .dist_spawn_reply_state
            .insert(request_ref, reply_state);
        assert!(
            replaced.is_none(),
            "a selected dist-spawn reference is unique in its requester"
        );
        let mut retirement_incident = false;
        if let Some((prepared, label, events)) = seq_trace {
            self.process_mut().commit_selected_seq_trace_spawn(prepared);
            if let Some(events) = events
                && let Err(incident) =
                    publish_selected_relationship_trace(&mut self.context, None, events)
            {
                crate::host_attachment::retire_panic_contained(incident);
                retirement_incident = true;
            }
            if let Some(incident) = retire_selected_send_values(label) {
                crate::host_attachment::retire_panic_contained(incident);
                retirement_incident = true;
            }
        }
        // Trace publication commits the send attempt. Contained retirement
        // incidents cannot discard its already-admitted original request.
        self.context.state.queue_dist_spawn_request(request);
        if retirement_incident {
            return RunningResidentMaterialization::Fatal(
                ResidentStatelessBifFailure::TerminalInstall,
            );
        }
        RunningResidentMaterialization::Installed
    }

    #[allow(clippy::too_many_arguments, clippy::type_complexity)]
    fn build_selected_local_spawn_results(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        call: &dreamvm_interp::ResidentProcessBifCall,
        child: Option<dreamvm_term::Pid>,
        reference: Option<dreamvm_term::Ref>,
        monitored: bool,
        options_argument: Option<usize>,
        asynchronous: Option<dreamvm_process::SelectedLocalSpawnReply>,
        status: &'static str,
    ) -> Result<
        (
            dreamvm_gc::ProcessBuiltTerm,
            Option<dreamvm_gc::ProcessBuiltTerm>,
            Option<dreamvm_gc::ProcessBuiltTerm>,
            bool,
        ),
        dreamvm_interp::ResidentStatelessBifFailure,
    > {
        use dreamvm_interp::ResidentStatelessBifFailure;
        let emit = asynchronous.is_some_and(|reply| {
            if status == "ok" {
                reply.success
            } else {
                reply.error
            }
        });
        if !emit {
            let term_lease = self.context.state.term_domain_lease();
            if (asynchronous.is_some() || child.is_some())
                && !heap_scope.is_encode_fenced()
                && let Ok(Some(built)) =
                    heap_scope.with_young_cursor_built_term(term_lease, |cursor| {
                        if asynchronous.is_some() {
                            let reference = reference.as_ref().ok_or(
                                dreamvm_term::YoungAllocError::Rejected(
                                    RegionSetTermBuildRejection::InvalidBuiltTerm,
                                ),
                            )?;
                            cursor.alloc_reference(reference)
                        } else {
                            let child_pid =
                                child
                                    .as_ref()
                                    .ok_or(dreamvm_term::YoungAllocError::Rejected(
                                        RegionSetTermBuildRejection::InvalidBuiltTerm,
                                    ))?;
                            let pid_word = cursor.alloc_pid(child_pid)?;
                            if monitored {
                                let reference = reference.as_ref().ok_or(
                                    dreamvm_term::YoungAllocError::Rejected(
                                        RegionSetTermBuildRejection::InvalidBuiltTerm,
                                    ),
                                )?;
                                let ref_word = cursor.alloc_reference(reference)?;
                                cursor.alloc_tuple_from_slice(&[pid_word, ref_word])
                            } else {
                                Ok(pid_word)
                            }
                        }
                    })
            {
                return Ok((built, None, None, false));
            }
            let plan = dreamvm_term::PreparedTermBuildPlan::build(0, move |builder, _| {
                let result = if asynchronous.is_some() {
                    let reference =
                        reference.ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                    builder.reference(reference)?
                } else {
                    let pid = if let Some(child) = child {
                        builder.pid(child)?
                    } else {
                        builder.atom(erly_symbols::Atom::known("undefined"))?
                    };
                    if monitored {
                        let reference =
                            reference.ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                        let reference = builder.reference(reference)?;
                        builder.tuple(&[pid, reference])?
                    } else {
                        pid
                    }
                };
                builder.select_result(result)
            })
            .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
            let RunningResidentStatelessBuild {
                built,
                retirement_incident,
            } = self.build_running_resident_stateless_term(task, heap_scope, plan, Vec::new())?;
            return Ok((built, None, None, retirement_incident));
        }
        let mut pins = Vec::new();
        if let Some(index) = asynchronous
            .filter(|_| emit)
            .and_then(|reply| reply.tag_option_index)
        {
            pins.try_reserve_exact(1)
                .map_err(|_| ResidentStatelessBifFailure::HolderAllocation)?;
            pins.push(task.interp.pin_direct_process_bif_spawn_reply_tag(
                call,
                heap_scope,
                options_argument.expect("asynchronous options"),
                index,
            )?);
        }
        let tag_pin = (!pins.is_empty()).then_some(0);
        let label_pin = if emit && status == "ok" {
            let (label_pins, _, snapshot) = self
                .process_mut()
                .selected_process_info_pins(heap_scope, pins.len(), false, true)
                .map_err(|_| ResidentStatelessBifFailure::RootInventory)?;
            pins.try_reserve_exact(label_pins.len())
                .map_err(|_| ResidentStatelessBifFailure::HolderAllocation)?;
            pins.extend(label_pins);
            snapshot.map(|snapshot| snapshot.label_pin)
        } else {
            None
        };
        let count = pins.len();
        let plan =
            dreamvm_term::PreparedTermBuildCohortPlan::build(count, move |builder, roots| {
                let pid = if let Some(child) =
                    child.filter(|_| asynchronous.is_none() || (emit && status == "ok"))
                {
                    builder.pid(child)?
                } else {
                    builder.atom(erly_symbols::Atom::known("undefined"))?
                };
                let reference = reference
                    .map(|reference| builder.reference(reference))
                    .transpose()?;
                let result = if asynchronous.is_some() {
                    reference.ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?
                } else if monitored {
                    builder.tuple(&[
                        pid,
                        reference.ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                    ])?
                } else {
                    pid
                };
                if emit {
                    let tag = if let Some(index) = tag_pin {
                        builder.existing(
                            roots
                                .get(index)
                                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                        )?
                    } else {
                        builder.atom(erly_symbols::Atom::known("spawn_reply"))?
                    };
                    let (kind, value) = if status == "ok" {
                        (builder.atom(erly_symbols::Atom::known("ok"))?, pid)
                    } else {
                        (
                            builder.atom(erly_symbols::Atom::known("error"))?,
                            builder.atom(erly_symbols::Atom::known(status))?,
                        )
                    };
                    let message = builder.tuple(&[
                        tag,
                        reference.ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                        kind,
                        value,
                    ])?;
                    if let Some(index) = label_pin {
                        let label = builder.existing(
                            roots
                                .get(index)
                                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                        )?;
                        builder.select_cohort_results(&[result, message, label])
                    } else {
                        builder.select_cohort_results(&[result, message])
                    }
                } else {
                    builder.select_cohort_results(&[result])
                }
            })
            .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?
            .into_transaction_plan();
        let RunningResidentStatelessBuild {
            built,
            retirement_incident,
        } = self.build_running_resident_stateless_term(task, heap_scope, plan, pins)?;
        let mut values = built
            .into_cohort()
            .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?
            .into_values();
        let result = values
            .next()
            .expect("spawn result cohort retains its return");
        let message = values.next();
        let label = values.next();
        assert!(
            values.next().is_none(),
            "spawn result cohort has only return, reply and label"
        );
        Ok((result, message, label, retirement_incident))
    }

    fn settle_running_selected_spawn_limit(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        process_table: &dreamvm_bif_erlang::ProcessBifTable,
        call_owner: &mut Option<dreamvm_interp::ResidentProcessBifCall>,
    ) -> Result<RunningSelectedProcessBifSettlement, dreamvm_interp::ResidentStatelessBifFailure>
    {
        use dreamvm_interp::ResidentStatelessBifFailure as Failure;
        let call = call_owner.as_ref().expect("original refused spawn call");
        let entry = process_table
            .entry_view(call.bif().slot())
            .ok_or(Failure::Dispatch)?;
        let mut selected = Vec::new();
        #[cfg(all(test, feature = "beam"))]
        if REJECT_NEXT_SPAWN_LIMIT_ARGUMENT_STORAGE.with(|reject| reject.replace(false)) {
            selected
                .try_reserve_exact(usize::MAX)
                .map_err(|_| Failure::HolderAllocation)?;
        }
        selected
            .try_reserve_exact(entry.arity as usize)
            .map_err(|_| Failure::HolderAllocation)?;
        for index in 0..entry.arity as usize {
            selected.push(
                task.interp
                    .pin_direct_process_bif_argument(call, heap_scope, index)?,
            );
        }
        let module = erly_symbols::Atom::from_utf8(entry.module.as_bytes())
            .map_err(|_| Failure::TerminalInstall)?;
        let function = erly_symbols::Atom::from_utf8(entry.function.as_bytes())
            .map_err(|_| Failure::TerminalInstall)?;
        let (exception, incident) = self.build_running_selected_exception(
            task,
            heap_scope,
            dreamvm_bif_traits::ExceptionSpec::SystemLimit,
            None,
            selected,
            module,
            function,
            entry.arity as usize,
            false,
            false,
        )?;
        task.interp.finish_direct_process_bif_exception(
            call_owner.take().expect("same original refused spawn call"),
            exception,
        )?;
        report_running_resident_stateless_build_retirement(incident, "spawn-limit");
        Ok(RunningSelectedProcessBifSettlement::Continue)
    }

    fn settle_running_selected_spawn_request_error(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        call: dreamvm_interp::ResidentProcessBifCall,
        options_argument: usize,
        reply: dreamvm_process::SelectedLocalSpawnReply,
        status: &'static str,
    ) -> Result<RunningSelectedProcessBifSettlement, dreamvm_interp::ResidentStatelessBifFailure>
    {
        self.settle_running_selected_spawn_request_error_with_reference(
            task,
            heap_scope,
            &mut Some(call),
            options_argument,
            reply,
            status,
            None,
        )
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "explicit original source and destination loans preserve the settlement boundary"
    )]
    fn settle_running_selected_spawn_request_error_with_reference(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        call_owner: &mut Option<dreamvm_interp::ResidentProcessBifCall>,
        options_argument: usize,
        reply: dreamvm_process::SelectedLocalSpawnReply,
        status: &'static str,
        supplied_reference: Option<dreamvm_term::Ref>,
    ) -> Result<RunningSelectedProcessBifSettlement, dreamvm_interp::ResidentStatelessBifFailure>
    {
        use dreamvm_interp::ResidentStatelessBifFailure;
        let call = call_owner.as_ref().expect("one pending spawn error call");
        let reference = if let Some(reference) = supplied_reference {
            reference
        } else {
            self.context
                .state
                .identity_domain()
                .mint_ref(dreamvm_term::ref_counter_words(
                    dreamvm_term::next_ref_counter(),
                ))
                .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?
        };
        let (built, message, label, incident) = self.build_selected_local_spawn_results(
            task,
            heap_scope,
            call,
            None,
            Some(reference),
            false,
            Some(options_argument),
            Some(reply),
            status,
        )?;
        assert!(
            label.is_none(),
            "error spawn reply preserves its undefined token"
        );
        if let Some(mut message) = message {
            let mut output = Vec::new();
            output
                .try_reserve_exact(1)
                .map_err(|_| ResidentStatelessBifFailure::HolderAllocation)?;
            output.push(heap_scope.non_value());
            let output = output.into_boxed_slice();
            let data_mode = dreamvm_process::inbox::InboxMessageDataMode::from_off_heap(
                self.process().effective_message_queue_data_off_heap(),
            );
            let mut reservation = self
                .process_mut()
                .inbox
                .reserve_message_insertion_with_mode(
                    dreamvm_process::InboxMessageTokenPurpose::Preserve,
                    false,
                    1,
                    data_mode,
                )
                .map_err(|_| ResidentStatelessBifFailure::HolderAllocation)?;
            let mut output = output;
            let literal_area_admissions = message.take_literal_area_admission_custody();
            message.publish_into(&mut output[0]);
            reservation.retain_literal_area_admissions(literal_area_admissions);
            self.process_mut()
                .inbox
                .publish_reserved_messages(reservation, output);
        }
        task.interp
            .finish_direct_process_bif_return_build(
                call_owner.take().expect("one spawn error terminal"),
                built,
            )
            .expect("spawn error result retains its exact destination");
        report_running_resident_stateless_build_retirement(incident, "spawn-request-error");
        Ok(RunningSelectedProcessBifSettlement::Continue)
    }

    /// Replace the lexical local-spawn placeholder with one exact private
    /// child, caller result, and parent relationship transaction.
    pub(crate) fn settle_running_selected_local_spawn(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        port_table: &mut dreamvm_port::PortTable,
        process_table: &dreamvm_bif_erlang::ProcessBifTable,
        call: dreamvm_interp::ResidentProcessBifCall,
        mut request: dreamvm_process::SelectedLocalSpawnRequest,
    ) -> Result<RunningSelectedProcessBifSettlement, dreamvm_interp::ResidentStatelessBifFailure>
    {
        use dreamvm_interp::ResidentStatelessBifFailure as Failure;
        // Preserve only the authored binding. Ordinary home selection remains
        // placement policy, and scheduler zero explicitly means unbound.
        request.opts.scheduler_binding = request.scheduler.and_then(core::num::NonZeroUsize::new);
        let home = self
            .context
            .state
            .resident_home()
            .ok_or(Failure::Dispatch)?;
        let count = self.vm_registries.map_or(1, |vm| {
            vm.total_schedulers
                .load(std::sync::atomic::Ordering::Relaxed)
        });
        if count == 1 {
            let lifecycle = match self
                .context
                .state
                .pid_directory_handle()
                .try_admit_lifecycle()
            {
                Ok(permit) => permit,
                Err(_) => {
                    return Ok(RunningSelectedProcessBifSettlement::LocalSpawn(
                        crate::task::PendingResidentLocalSpawn {
                            call: Some(call),
                            request,
                            phase:
                                crate::task::PendingResidentLocalSpawnPhase::LifecycleAdmission {
                                    home,
                                },
                        },
                    ));
                }
            };
            return self.settle_running_selected_local_spawn_admission(
                task,
                heap_scope,
                port_table,
                process_table,
                &mut Some(call),
                request,
                None,
                lifecycle,
            );
        }
        task.pending_resident_materialization
            .try_admit()
            .map_err(|_| Failure::HolderAllocation)?;
        let valid_options = !request.asynchronous.is_some_and(|reply| reply.bad_options)
            && request.scheduler.is_none_or(|requested| requested <= count);
        let target = if valid_options {
            match request.scheduler {
                Some(requested) if requested != 0 => requested - 1,
                _ => {
                    let online = self.vm_registries.map_or(1, |vm| {
                        vm.online_schedulers
                            .load(std::sync::atomic::Ordering::Relaxed)
                    });
                    let available = self.beam_birth_routes.map_or(1, |routes| routes.len());
                    let online = online.min(available).max(1);
                    let target = self.beam_birth_cursor.get() % online;
                    self.beam_birth_cursor.set((target + 1) % online);
                    if self.beam_birth_routes.is_some() {
                        target
                    } else {
                        home
                    }
                }
            }
        } else {
            home
        };
        // The existing cold completion owns the choice before any lifecycle,
        // root, or allocation refusal. Retrying never selects another home.
        let pending = crate::task::PendingResidentLocalSpawn {
            call: Some(call),
            request,
            phase: crate::task::PendingResidentLocalSpawnPhase::LifecycleAdmission { home: target },
        };
        self.settle_running_selected_remote_spawn(
            task,
            heap_scope,
            port_table,
            process_table,
            pending,
        )
    }

    pub(crate) fn start_running_selected_native_spawn(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        call: dreamvm_interp::ResidentProcessBifCall,
        request: dreamvm_process::SelectedNativeSpawnRequest,
    ) -> Result<RunningSelectedProcessBifSettlement, dreamvm_interp::ResidentStatelessBifFailure>
    {
        use dreamvm_interp::ResidentStatelessBifFailure as Failure;
        task.pending_resident_materialization
            .try_admit()
            .map_err(|_| Failure::HolderAllocation)?;
        let term_lease = self.context.state.term_domain_lease();
        let arguments = task.interp.detach_direct_process_bif_argument(
            &call,
            heap_scope,
            term_lease,
            request.arguments_argument,
        )?;
        Ok(RunningSelectedProcessBifSettlement::NativeSpawn(
            crate::selected_native_spawn::PendingResidentNativeSpawn {
                call: Some(call),
                request,
                generation: self.schedule_directory_generation(),
                resume_ip: task.interp.ip,
                phase: crate::selected_native_spawn::NativeSpawnPhase::Preparation(arguments),
                worker: None,
                output_owned: None,
                output_plan: None,
                ready_failure: None,
            },
        ))
    }

    pub(crate) fn settle_running_selected_native_spawn(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        mut pending: crate::selected_native_spawn::PendingResidentNativeSpawn,
    ) -> Result<RunningSelectedProcessBifSettlement, dreamvm_interp::ResidentStatelessBifFailure>
    {
        use crate::selected_native_spawn::NativeSpawnPhase as Phase;
        use crate::task::PendingResidentMaterialization as Purpose;
        use dreamvm_interp::ResidentStatelessBifFailure as Failure;
        if pending.generation != self.schedule_directory_generation()
            || task.interp.ip != pending.resume_ip
        {
            task.pending_resident_materialization
                .set(Some(Purpose::NativeSpawn(pending)));
            return Err(Failure::StaleRequest);
        }
        if !matches!(pending.phase, Phase::Complete(_)) || pending.output_plan.is_none() {
            return Ok(RunningSelectedProcessBifSettlement::NativeSpawn(pending));
        }
        let built = match self.build_running_retained_owned_plan(
            task,
            heap_scope,
            &mut pending.output_owned,
            &mut pending.output_plan,
        ) {
            Ok(built) => built,
            Err(Failure::HolderAllocation | Failure::RootInventory) => {
                return Ok(RunningSelectedProcessBifSettlement::NativeSpawn(pending));
            }
            Err(failure) => {
                task.pending_resident_materialization
                    .set(Some(Purpose::NativeSpawn(pending)));
                return Err(failure);
            }
        };
        let unknown_type = matches!(
            &pending.phase,
            Phase::Complete(Err(
                crate::selected_native_spawn::NativeSpawnFailure::Factory(
                    crate::SelectedNativeChildFactoryRefusal {
                        kind: crate::SelectedNativeChildFactoryRefusalKind::UnknownType { .. },
                        ..
                    }
                )
            ))
        ) && pending.ready_failure.is_none();
        let mut output = Some(built.built);
        let (exception, exception_literal_area_admissions) = if unknown_type {
            let nil = heap_scope.nil();
            let mut installed = [nil; dreamvm_error::RESIDENT_EXCEPTION_TERM_CAPACITY];
            let mut roles = [nil; 4];
            let literal_area_admissions = match heap_scope.unpack_built_tuple_into(
                output.take().expect("original native exception output"),
                &mut roles,
            ) {
                Ok(admissions) => admissions,
                Err(_) => {
                    task.pending_resident_materialization
                        .set(Some(Purpose::NativeSpawn(pending)));
                    report_running_resident_stateless_build_retirement(
                        built.retirement_incident,
                        "native-spawn",
                    );
                    return Err(Failure::TerminalInstall);
                }
            };
            installed[..4].copy_from_slice(&roles);
            (Some(
                dreamvm_error::ResidentExceptionInstallMetadata::bif_error_with_synthetic_frame(0)
                    .finish_installed(installed, nil),
            ), literal_area_admissions)
        } else {
            (
                None,
                dreamvm_gc::ProcessLiteralAreaAdmissionCustody::default(),
            )
        };
        let outcome = std::mem::replace(&mut pending.phase, Phase::Ready);
        let Phase::Complete(mut outcome) = outcome else {
            unreachable!("qualified native result")
        };
        match &mut outcome {
            _ if exception.is_some() => {
                task.interp
                    .finish_direct_process_bif_exception(
                        pending.call.take().expect("original unknown native call"),
                        exception.expect("prepared unknown native exception"),
                    )
                    .expect("original native exception retains its exact call and IP");
                drop(exception_literal_area_admissions);
            }
            Ok(claim) if pending.ready_failure.is_none() => {
                let call = &mut pending.call;
                if let Err(error) = claim.try_publish_selected_with(|| {
                    task.interp
                        .finish_direct_process_bif_return_build(
                            call.take().expect("original native child call"),
                            output.take().expect("original native child output"),
                        )
                        .expect("native spawn retains its admitted destination and exact IP");
                }) {
                    pending.ready_failure = Some(error);
                    pending.phase = Phase::Complete(outcome);
                    // Successful heap admission has consumed only the output recipe.
                    // The startup claim remains armed; prepare the error next offlease.
                    report_running_resident_stateless_build_retirement(
                        built.retirement_incident,
                        "native-spawn",
                    );
                    return Ok(RunningSelectedProcessBifSettlement::NativeSpawn(pending));
                }
            }
            _ => {
                task.interp
                    .finish_direct_process_bif_return_build(
                        pending
                            .call
                            .take()
                            .expect("original native child error call"),
                        output.take().expect("original native error output"),
                    )
                    .expect("native spawn error retains its admitted destination and exact IP");
            }
        }
        report_running_resident_stateless_build_retirement(
            built.retirement_incident,
            "native-spawn",
        );
        pending.phase = Phase::Published(outcome);
        Ok(RunningSelectedProcessBifSettlement::NativeSpawn(pending))
    }

    fn start_running_selected_remote_spawn_admitted(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        call_owner: &mut Option<dreamvm_interp::ResidentProcessBifCall>,
        request: dreamvm_process::SelectedLocalSpawnRequest,
        home: usize,
        lifecycle: Option<dreamvm_resources::trace_lifecycle::TraceLifecyclePermit>,
    ) -> Result<RunningSelectedProcessBifSettlement, dreamvm_interp::ResidentStatelessBifFailure>
    {
        use dreamvm_interp::ResidentStatelessBifFailure as Failure;
        let call = call_owner
            .as_ref()
            .expect("one retained cross-home spawn call");
        let route = self
            .beam_birth_routes
            .and_then(|routes| routes.get(home))
            .cloned()
            .ok_or(Failure::Dispatch)?;
        let requester = self
            .context
            .state
            .pid_directory_handle()
            .resolve_route(&self.process().pid)
            .map_err(|_| Failure::Dispatch)?;
        let reference = if request.monitor.is_some() || request.asynchronous.is_some() {
            let domain = self.context.state.identity_domain();
            Some(
                if request
                    .monitor
                    .is_some_and(|monitor| monitor.alias.is_some())
                {
                    domain.mint_process_alias(&self.process().pid)
                } else {
                    domain.mint_ref(dreamvm_term::ref_counter_words(
                        dreamvm_term::next_ref_counter(),
                    ))
                }
                .map_err(|_| Failure::TerminalInstall)?,
            )
        } else {
            None
        };
        let term_lease = self.context.state.term_domain_lease();
        let trace_idle = self
            .vm_registries
            .as_ref()
            .is_none_or(|vm| !vm.has_active_spawn_trace_sessions())
            && self.process().flags.effective_trace_flags() == 0;
        let identity_domain = self.context.state.identity_domain();
        let arguments = if trace_idle
            && !self.process().has_selected_seq_trace_token()
            && let Ok(args_word) = task
                .interp
                .direct_bif_argument_word(call, request.args_argument)
            && let Some(fast_args) =
                crate::process_kernel::introspect::try_fast_local_spawn_arguments(
                    &mut task.interp,
                    heap_scope,
                    term_lease,
                    identity_domain,
                    args_word,
                    request.arity,
                ) {
            fast_args
        } else {
            let arguments = task.interp.detach_direct_process_bif_argument(
                call,
                heap_scope,
                term_lease,
                request.args_argument,
            )?;
            dreamvm_process::SpawnIntentArgs::Owned(selected_local_spawn_arguments(
                arguments,
                request.arity,
            )?)
        };
        let monitor_tag = if let Some(path) = request.monitor.and_then(|monitor| monitor.tag_path) {
            let options_argument = request.options_argument.ok_or(Failure::Dispatch)?;
            let options = task.interp.detach_direct_process_bif_argument(
                call,
                heap_scope,
                term_lease,
                options_argument,
            )?;
            Some(selected_local_spawn_monitor_tag(options, path)?)
        } else {
            None
        };
        let (proc_routes, trace_inheritance) = if trace_idle {
            (Vec::new(), None)
        } else if let Some(vm) = self.vm_registries {
            let sessions = vm
                .trace
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let routes = sessions
                .selected_proc_routes(&self.process().pid)
                .map_err(|_| Failure::HolderAllocation)?;
            let inheritance = sessions
                .prepare_selected_spawn_trace_source(&self.process().pid, request.link.is_some())
                .map_err(|_| Failure::HolderAllocation)?;
            (routes, Some(inheritance))
        } else {
            (Vec::new(), None)
        };
        let parent_seq_trace =
            if let Some(token) = self.process().prepare_selected_seq_trace_spawn() {
                let mut detach_retirement = None;
                let label = self.process().detach_selected_seq_trace_spawn_label(
                    &token,
                    heap_scope,
                    self.context.state.term_domain_lease(),
                    &mut detach_retirement,
                );
                if let Some(cancellation) = detach_retirement {
                    task.interp.retain_resident_code_mutation_retirement(
                        dreamvm_interp::ResidentCodeMutationRetirement::DetachCancellation(
                            cancellation,
                        ),
                    );
                }
                let label = label.map_err(|_| Failure::RootInventory)?;
                Some(crate::resident_store::PendingBeamSeqTrace {
                    label,
                    metadata: token.selected_metadata(),
                    counters: crate::resident_store::PendingBeamSeqTraceCounters::LocalSpawn,
                })
            } else {
                None
            };
        let source = crate::spawn_child::SelectedBeamBirthSource {
            lifecycle,
            requester,
            requester_directory: self.context.state.pid_directory_handle(),
            proc_routes,
            trace_inheritance,
            parent_seq_trace,
            request: selected_local_spawn_request_view(&request),
            request_ref: reference,
            group_leader: self
                .process()
                .group_leader
                .clone()
                .unwrap_or_else(|| self.process().pid.clone()),
            trace_flags: None,
            arguments,
            monitor_tag,
            seq_trace: None,
        };
        Ok(RunningSelectedProcessBifSettlement::LocalSpawn(
            crate::task::PendingResidentLocalSpawn {
                call: call_owner.take(),
                request,
                phase: crate::task::PendingResidentLocalSpawnPhase::Enqueue { source, route },
            },
        ))
    }

    pub(crate) fn settle_running_selected_remote_spawn(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        port_table: &mut dreamvm_port::PortTable,
        process_table: &dreamvm_bif_erlang::ProcessBifTable,
        mut pending: crate::task::PendingResidentLocalSpawn,
    ) -> Result<RunningSelectedProcessBifSettlement, dreamvm_interp::ResidentStatelessBifFailure>
    {
        use crate::spawn_child::{
            SelectedBeamBirthReply, SpawnChildRequest, SpawnChildRequestKind,
        };
        use crate::task::{
            PendingResidentLocalSpawnPhase as Phase,
            PendingResidentMaterialization as Materialization,
        };
        use dreamvm_interp::ResidentStatelessBifFailure as Failure;
        let phase = std::mem::replace(&mut pending.phase, Phase::Ready);
        match phase {
            Phase::QuotaRefused => {
                let result = self.settle_running_selected_spawn_limit(
                    task,
                    heap_scope,
                    process_table,
                    &mut pending.call,
                );
                return match result {
                    Ok(settlement) => Ok(settlement),
                    Err(Failure::HolderAllocation | Failure::RootInventory) => {
                        pending.phase = Phase::QuotaRefused;
                        Ok(RunningSelectedProcessBifSettlement::LocalSpawn(pending))
                    }
                    Err(failure) => {
                        pending.phase = Phase::QuotaRefused;
                        task.pending_resident_materialization
                            .set(Some(Materialization::LocalSpawn(pending)));
                        Err(failure)
                    }
                };
            }
            Phase::LifecycleAdmission { home } => {
                pending.phase = Phase::LifecycleAdmission { home };
                let lifecycle = match self
                    .context
                    .state
                    .pid_directory_handle()
                    .try_admit_lifecycle()
                {
                    Ok(permit) => permit,
                    Err(_) => return Ok(RunningSelectedProcessBifSettlement::LocalSpawn(pending)),
                };
                let request = selected_local_spawn_request_view(&pending.request);
                let result = if self.context.state.resident_home() == Some(home) {
                    self.settle_running_selected_local_spawn_admission(
                        task,
                        heap_scope,
                        port_table,
                        process_table,
                        &mut pending.call,
                        request,
                        None,
                        lifecycle,
                    )
                } else {
                    self.start_running_selected_remote_spawn_admitted(
                        task,
                        heap_scope,
                        &mut pending.call,
                        request,
                        home,
                        lifecycle,
                    )
                };
                return match result {
                    Err(Failure::HolderAllocation | Failure::RootInventory) => {
                        Ok(RunningSelectedProcessBifSettlement::LocalSpawn(pending))
                    }
                    Err(failure) => {
                        task.pending_resident_materialization
                            .set(Some(Materialization::LocalSpawn(pending)));
                        Err(failure)
                    }
                    result => result,
                };
            }

            Phase::Enqueue { source, route } => {
                let (request, receiver) = SpawnChildRequest::selected_beam_birth(source);
                match route.sender.send(request) {
                    Ok(()) => {
                        pending.phase = Phase::AwaitTarget(receiver);
                    }
                    Err(error) => {
                        let SpawnChildRequestKind::BeamBirth(request) =
                            error.into_request().into_kind()
                        else {
                            unreachable!("birth enqueue returns its original request");
                        };
                        let source = request.source;
                        // Unbounded ingress refuses only a sealed or
                        // disconnected target owner. Settle system_limit;
                        // retrying this endpoint cannot admit a child.
                        pending.phase = Phase::Refused(source);
                    }
                }
            }
            Phase::AwaitTarget(mut receiver) => match receiver.try_recv() {
                Ok(SelectedBeamBirthReply::Accepted(receipt)) => {
                    pending.phase = Phase::Accepted(receipt)
                }
                Ok(
                    SelectedBeamBirthReply::Refused(source)
                    | SelectedBeamBirthReply::RequesterGone(source),
                ) => {
                    pending.phase = Phase::Refused(source);
                }
                Err(tokio::sync::oneshot::error::TryRecvError::Empty) => {
                    pending.phase = Phase::AwaitTarget(receiver)
                }
                Err(tokio::sync::oneshot::error::TryRecvError::Closed) => {
                    pending.phase = Phase::AwaitTarget(receiver);
                    task.pending_resident_materialization
                        .set(Some(Materialization::LocalSpawn(pending)));
                    return Err(Failure::Dispatch);
                }
            },
            Phase::Accepted(mut receipt) => {
                let result = self.settle_running_selected_local_spawn_admission(
                    task,
                    heap_scope,
                    port_table,
                    process_table,
                    &mut pending.call,
                    selected_local_spawn_request_view(&pending.request),
                    Some(&mut receipt),
                    None,
                );
                match result {
                    Ok(RunningSelectedProcessBifSettlement::LocalSpawn(mut revoked)) => {
                        let Phase::Revoked { receipt: saved, .. } = &mut revoked.phase else {
                            unreachable!("prepared spawn publication returns only revoked sources");
                        };
                        assert!(saved.is_none());
                        *saved = Some(receipt);
                        return Ok(RunningSelectedProcessBifSettlement::LocalSpawn(revoked));
                    }
                    Ok(settlement) => {
                        let traces = match task.pending_resident_materialization.take() {
                            Some(Materialization::RootlessTrace(traces)) => Some(traces),
                            None => None,
                            _ => unreachable!(
                                "spawn publication retains only its ordered trace cohort"
                            ),
                        };
                        pending.phase = Phase::Published { receipt, traces };
                        if let RunningSelectedProcessBifSettlement::PostpublicationIncident(
                            containment,
                        ) = settlement
                        {
                            task.pending_resident_materialization
                                .set(Some(Materialization::LocalSpawn(pending)));
                            return Ok(
                                RunningSelectedProcessBifSettlement::PostpublicationIncident(
                                    containment,
                                ),
                            );
                        }
                    }
                    Err(failure) => {
                        pending.phase = Phase::Accepted(receipt);
                        if matches!(failure, Failure::HolderAllocation | Failure::RootInventory) {
                            return Ok(RunningSelectedProcessBifSettlement::LocalSpawn(pending));
                        }
                        task.pending_resident_materialization
                            .set(Some(Materialization::LocalSpawn(pending)));
                        return Err(failure);
                    }
                }
            }
            Phase::Refused(source) => {
                let Some(reply) = pending.request.asynchronous else {
                    let result = self.settle_running_selected_spawn_limit(
                        task,
                        heap_scope,
                        process_table,
                        &mut pending.call,
                    );
                    pending.phase = if result.is_ok() {
                        Phase::CompletedRefusal(source)
                    } else {
                        Phase::Refused(source)
                    };
                    return match result {
                        Ok(_) | Err(Failure::HolderAllocation | Failure::RootInventory) => {
                            Ok(RunningSelectedProcessBifSettlement::LocalSpawn(pending))
                        }
                        Err(failure) => {
                            task.pending_resident_materialization
                                .set(Some(Materialization::LocalSpawn(pending)));
                            Err(failure)
                        }
                    };
                };
                let result = self.settle_running_selected_spawn_request_error_with_reference(
                    task,
                    heap_scope,
                    &mut pending.call,
                    pending
                        .request
                        .options_argument
                        .expect("asynchronous spawn options"),
                    reply,
                    "system_limit",
                    source.request_ref.clone(),
                );
                pending.phase = Phase::Refused(source);
                match result {
                    Ok(_) => {
                        // Retire the refused source after this exact lease.
                        let Phase::Refused(source) = pending.phase else {
                            unreachable!()
                        };
                        pending.phase = Phase::CompletedRefusal(source);
                    }
                    Err(Failure::HolderAllocation | Failure::RootInventory) => {}
                    Err(failure) => {
                        task.pending_resident_materialization
                            .set(Some(Materialization::LocalSpawn(pending)));
                        return Err(failure);
                    }
                }
            }
            Phase::Published { receipt, traces } => {
                pending.phase = Phase::Published { receipt, traces }
            }
            Phase::CompletedRefusal(source) => pending.phase = Phase::CompletedRefusal(source),
            Phase::Revoked { receipt, sources } => {
                pending.phase = Phase::Revoked { receipt, sources }
            }
            Phase::Ready => return Ok(RunningSelectedProcessBifSettlement::Continue),
        }
        Ok(RunningSelectedProcessBifSettlement::LocalSpawn(pending))
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "explicit original source and destination loans preserve the settlement boundary"
    )]
    fn settle_running_selected_local_spawn_admission(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        port_table: &mut dreamvm_port::PortTable,
        process_table: &dreamvm_bif_erlang::ProcessBifTable,
        call_owner: &mut Option<dreamvm_interp::ResidentProcessBifCall>,
        request: dreamvm_process::SelectedLocalSpawnRequest,
        mut remote: Option<&mut crate::spawn_child::SelectedBeamBirthReceipt>,
        mut lifecycle: Option<dreamvm_resources::trace_lifecycle::TraceLifecyclePermit>,
    ) -> Result<RunningSelectedProcessBifSettlement, dreamvm_interp::ResidentStatelessBifFailure>
    {
        use dreamvm_interp::ResidentStatelessBifFailure;
        let retry_request = selected_local_spawn_request_view(&request);
        let call = call_owner.as_ref().expect("one retained local spawn call");

        let dreamvm_process::SelectedLocalSpawnRequest {
            module,
            function,
            args_argument,
            options_argument,
            arity,
            system_process,
            opts,
            scheduler,
            link,
            monitor,
            asynchronous,
        } = request;
        if asynchronous.is_some_and(|reply| reply.bad_options) {
            return self.settle_running_selected_spawn_request_error(
                task,
                heap_scope,
                call_owner.take().expect("one spawn error call"),
                options_argument.expect("async options"),
                asynchronous.expect("async policy"),
                "badopt",
            );
        }
        let home = self
            .context
            .state
            .resident_home()
            .ok_or(ResidentStatelessBifFailure::Dispatch)?;
        let scheduler_count = self.vm_registries.map_or(1, |vm| {
            vm.total_schedulers
                .load(std::sync::atomic::Ordering::Relaxed)
        });
        if scheduler.is_some_and(|requested| requested > scheduler_count)
            && let Some(reply) = asynchronous
        {
            return self.settle_running_selected_spawn_request_error(
                task,
                heap_scope,
                call_owner.take().expect("one spawn error call"),
                options_argument.expect("async options"),
                reply,
                "badopt",
            );
        }
        let (pending_storage, reserved, child) = if let Some(receipt) = remote.as_ref() {
            (None, None, receipt.pid.clone())
        } else {
            let pending_storage = crate::resident_store::PreparedPendingPlanStorage::try_new()
                .map_err(|_| ResidentStatelessBifFailure::HolderAllocation)?;
            let reserved = match lifecycle.take() {
                Some(permit) => self
                    .context
                    .state
                    .reserve_child_process_with_lifecycle(opts, home, permit)
                    .map_err(|refusal| {
                        lifecycle = Some(refusal.permit);
                    }),
                None => self
                    .context
                    .state
                    .reserve_child_process(opts, home)
                    .map_err(|_| ()),
            };
            let reserved = match reserved {
                Ok(reserved) => reserved,
                Err(_) => {
                    if let Some(reply) = asynchronous {
                        return self.settle_running_selected_spawn_request_error(
                            task,
                            heap_scope,
                            call_owner.take().expect("one spawn error call"),
                            options_argument.expect("async options"),
                            reply,
                            "system_limit",
                        );
                    }
                    return match self.settle_running_selected_spawn_limit(
                        task,
                        heap_scope,
                        process_table,
                        call_owner,
                    ) {
                        Err(
                            ResidentStatelessBifFailure::HolderAllocation
                            | ResidentStatelessBifFailure::RootInventory,
                        ) => Ok(RunningSelectedProcessBifSettlement::LocalSpawn(
                            crate::task::PendingResidentLocalSpawn {
                                call: call_owner.take(),
                                request: retry_request,
                                phase: crate::task::PendingResidentLocalSpawnPhase::QuotaRefused,
                            },
                        )),
                        result => result,
                    };
                }
            };
            let child = reserved.pid().clone();
            (Some(pending_storage), Some(reserved), child)
        };
        let request_ref = if let Some(receipt) = remote.as_ref() {
            receipt
                .source
                .as_ref()
                .expect("birth source retained")
                .request_ref
                .clone()
        } else if monitor.is_some() || asynchronous.is_some() {
            let domain = self.context.state.identity_domain();
            let reference = if monitor.is_some_and(|monitor| monitor.alias.is_some()) {
                domain.mint_process_alias(&self.process().pid)
            } else {
                domain.mint_ref(dreamvm_term::ref_counter_words(
                    dreamvm_term::next_ref_counter(),
                ))
            };
            Some(reference.map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?)
        } else {
            None
        };
        let monitor_ref = monitor.and_then(|_| request_ref.clone());
        let observer = self.process().pid.clone();
        let remote_needs_trace = remote.as_ref().is_some_and(|receipt| {
            receipt
                .source
                .as_ref()
                .and_then(|source| source.trace_inheritance.as_ref())
                .is_some()
        });
        let mut trace_sessions = if !remote_needs_trace
            && (remote.is_some()
                || (self
                    .vm_registries
                    .as_ref()
                    .is_some_and(|vm| !vm.has_active_spawn_trace_sessions())
                    && self.process().flags.effective_trace_flags() == 0))
        {
            None
        } else {
            self.vm_registries.map(|vm| vm.trace_write())
        };
        let routes = if let Some(receipt) = remote.as_ref() {
            let source = receipt
                .source
                .as_ref()
                .expect("birth retains its admitted trace source");
            let mut routes = Vec::new();
            routes
                .try_reserve_exact(source.proc_routes.len())
                .map_err(|_| ResidentStatelessBifFailure::HolderAllocation)?;
            routes.extend(source.proc_routes.iter().cloned());
            routes
        } else if let Some(sessions) = trace_sessions.as_ref() {
            sessions
                .selected_proc_routes(&observer)
                .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?
        } else {
            Vec::new()
        };
        let inheritance = if let Some(receipt) = remote.as_ref() {
            receipt
                .source
                .as_ref()
                .expect("birth retains its admitted inheritance")
                .trace_inheritance
                .as_ref()
                .map(|source| source.try_clone())
                .transpose()
                .map_err(|_| ResidentStatelessBifFailure::HolderAllocation)?
        } else {
            trace_sessions
                .as_ref()
                .map(|sessions| {
                    sessions.prepare_selected_spawn_trace_source(&observer, link.is_some())
                })
                .transpose()
                .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?
        };
        let child_trace = if let Some(inheritance) = inheritance.as_ref() {
            Some(
                trace_sessions
                    .as_mut()
                    .expect("spawn source retains its trace guard")
                    .prepare_selected_spawn_trace_target(&child, inheritance)
                    .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?,
            )
        } else {
            None
        };
        let child_flags = child_trace.as_ref().map(|trace| trace.aggregate_flags());
        let child_routes = child_trace.as_ref().map_or(&[][..], |trace| trace.routes());
        let linked = link.is_some();
        let mut ordinary_routes = Vec::new();
        let route_count = routes
            .len()
            .checked_add(child_routes.len())
            .and_then(|count| count.checked_mul(if linked { 2 } else { 1 }))
            .ok_or(ResidentStatelessBifFailure::TerminalInstall)?;
        ordinary_routes
            .try_reserve_exact(route_count)
            .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
        ordinary_routes.extend(routes.iter().cloned());
        if linked {
            ordinary_routes.extend(routes.iter().cloned());
        }
        ordinary_routes.extend(child_routes.iter().cloned());
        if linked {
            ordinary_routes.extend(child_routes.iter().cloned());
        }
        let parent_event_count = routes.len() * if linked { 2 } else { 1 };
        let child_route_count = child_routes.len();
        let term_lease = self.context.state.term_domain_lease();
        // A route owns the exact authored list, not reconstructed registers.
        // It shares the detached immutable backing retained by child arguments.
        let seq_active = if let Some(receipt) = remote.as_ref() {
            receipt
                .source
                .as_ref()
                .expect("birth retains original token")
                .parent_seq_trace
                .as_ref()
                .is_some_and(|token| token.metadata.is_current())
        } else {
            self.process().prepare_selected_seq_trace_spawn().is_some()
        };
        let (arguments, trace_arguments) = if ordinary_routes.is_empty() && !seq_active {
            if remote.is_some() {
                (
                    dreamvm_process::SpawnIntentArgs::Fast(dreamvm_process::FastSpawnArgs::empty()),
                    None,
                )
            } else {
                let args_word = task.interp.direct_bif_argument_word(call, args_argument)?;
                let identity_domain = self.context.state.identity_domain();
                if let Some(fast_args) =
                    crate::process_kernel::introspect::try_fast_local_spawn_arguments(
                        &mut task.interp,
                        heap_scope,
                        term_lease,
                        identity_domain,
                        args_word,
                        arity,
                    )
                {
                    (fast_args, None)
                } else {
                    let source = task.interp.detach_direct_process_bif_argument(
                        call,
                        heap_scope,
                        term_lease,
                        args_argument,
                    )?;
                    let args = selected_local_spawn_arguments(source, arity)?;
                    (dreamvm_process::SpawnIntentArgs::Owned(args), None)
                }
            }
        } else {
            let source = task.interp.detach_direct_process_bif_argument(
                call,
                heap_scope,
                term_lease,
                args_argument,
            )?;
            let trace_arguments = Some(source.clone());
            let args = selected_local_spawn_arguments(source, arity)?;
            (
                dreamvm_process::SpawnIntentArgs::Owned(args),
                trace_arguments,
            )
        };
        let seq_options = if seq_active && let Some(argument) = options_argument {
            Some(
                task.interp
                    .detach_direct_process_bif_argument(call, heap_scope, term_lease, argument)?,
            )
        } else {
            None
        };
        let reply_tag = if seq_active
            && let Some(index) = asynchronous.and_then(|reply| reply.tag_option_index)
        {
            let options = task.interp.detach_direct_process_bif_argument(
                call,
                heap_scope,
                term_lease,
                options_argument.expect("async options"),
            )?;
            let mut path = dreamvm_term::OwnedTermRolePath::root();
            for _ in 0..index {
                path = path
                    .cons_tail()
                    .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
            }
            let path = path
                .cons_head()
                .and_then(|path| path.tuple_field(1))
                .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
            let mut paths = Vec::new();
            paths
                .try_reserve_exact(1)
                .map_err(|_| ResidentStatelessBifFailure::HolderAllocation)?;
            paths.push(path);
            let mut selected = options
                .select_same_backing_roles(paths.into_boxed_slice())
                .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?
                .into_roles();
            Some(selected.pop().expect("one exact spawn reply tag role"))
        } else {
            None
        };
        let mut monitor_tag = if let Some(receipt) = remote.as_ref() {
            receipt
                .source
                .as_ref()
                .expect("birth retains the original monitor tag")
                .monitor_tag
                .clone()
        } else if let Some(path) = monitor.and_then(|monitor| monitor.tag_path) {
            let source = task
                .interp
                .detach_direct_process_bif_argument(call, heap_scope, term_lease, 3)?;
            Some(selected_local_spawn_monitor_tag(source, path)?)
        } else {
            None
        };
        let atom_table = self.context.state.atom_table();
        let module_index = atom_table
            .intern(module.as_str())
            .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
        let function_index = atom_table
            .intern(function.as_str())
            .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
        let mut intent = Some(dreamvm_process::SpawnIntent::resident_mfa_args(
            module_index,
            function_index,
            arguments,
        ));
        let (built, mut spawn_reply, mut spawn_label, retirement_incident) = self
            .build_selected_local_spawn_results(
                task,
                heap_scope,
                call,
                Some(child.clone()),
                request_ref.clone(),
                monitor.is_some(),
                options_argument,
                asynchronous,
                "ok",
            )?;
        // Snapshot only after the caller's result build, which may relocate
        // its heap. The prepared parent token remains exact until publication.
        let parent_token = self.process().prepare_selected_seq_trace_spawn();
        let mut inherited = if let Some(receipt) = remote.as_ref() {
            receipt
                .source
                .as_ref()
                .expect("birth retains original token")
                .parent_seq_trace
                .as_ref()
                .filter(|token| token.metadata.is_current())
                .map(|token| crate::resident_store::PendingBeamSeqTrace {
                    label: token.label.clone(),
                    metadata: token.metadata.clone(),
                    counters: token.counters,
                })
        } else if let Some(prepared) = parent_token.as_ref() {
            let lease = self.context.state.term_domain_lease();
            let mut detach_retirement = None;
            let label = self.process().detach_selected_seq_trace_spawn_label(
                prepared,
                heap_scope,
                lease,
                &mut detach_retirement,
            );
            if let Some(cancellation) = detach_retirement {
                task.interp.retain_resident_code_mutation_retirement(
                    dreamvm_interp::ResidentCodeMutationRetirement::DetachCancellation(
                        cancellation,
                    ),
                );
            }
            let label = label.map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
            Some(crate::resident_store::PendingBeamSeqTrace {
                label,
                metadata: prepared.selected_metadata(),
                counters: crate::resident_store::PendingBeamSeqTraceCounters::LocalSpawn,
            })
        } else {
            None
        };
        let seq_trace = if let Some(token) = inherited.as_mut() {
            let reference = if let Some(reference) = request_ref.as_ref() {
                reference.clone()
            } else {
                self.context
                    .state
                    .identity_domain()
                    .mint_ref(dreamvm_term::ref_counter_words(
                        dreamvm_term::next_ref_counter(),
                    ))
                    .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?
            };
            let group_leader = self
                .process()
                .group_leader
                .clone()
                .unwrap_or_else(|| observer.clone());
            let events = prepare_selected_spawn_seq_trace(
                self.context.state,
                self.vm_registries
                    .ok_or(ResidentStatelessBifFailure::Dispatch)?,
                &observer,
                &child,
                reference,
                module.clone(),
                function.clone(),
                arity,
                trace_arguments
                    .as_ref()
                    .expect("an active spawn token retains the authored list")
                    .clone(),
                seq_options,
                options_argument.is_none() && link.is_some(),
                &token.label,
                token.metadata.clone(),
                group_leader,
                reply_tag.as_ref(),
                asynchronous.is_none_or(|reply| reply.success),
                asynchronous.is_some(),
            )?;
            token.metadata = events.reply_metadata.clone();
            Some(events)
        } else {
            None
        };
        let mut containment = self.prepare_running_process_bif_postpublication_containment()?;
        let mut trace = prepare_selected_rootless_trace_with_modules(
            self.context.state,
            Some(port_table),
            Some(&observer),
            &ordinary_routes,
            |index, route| {
                let timestamp = dreamvm_trace::message::snapshot_timestamp(
                    dreamvm_trace::flags::ts_type(route.flags),
                );
                if index < routes.len() {
                    dreamvm_process::ResidentCallTraceRecipe::spawn_event(
                        observer.clone(),
                        child.clone(),
                        module.clone(),
                        function.clone(),
                        trace_arguments
                            .as_ref()
                            .expect("a spawn route retains its authored arguments")
                            .clone(),
                        timestamp,
                    )
                } else if index < parent_event_count {
                    dreamvm_process::ResidentCallTraceRecipe::relationship_event(
                        observer.clone(),
                        dreamvm_process::inbox::ResidentRelationshipTraceOperation::Link,
                        dreamvm_process::inbox::ResidentRelationshipTraceTarget::Pid(child.clone()),
                        timestamp,
                    )
                } else if index < parent_event_count + child_route_count {
                    dreamvm_process::ResidentCallTraceRecipe::spawned_event(
                        child.clone(),
                        observer.clone(),
                        module.clone(),
                        function.clone(),
                        trace_arguments
                            .as_ref()
                            .expect("a spawned route retains its authored arguments")
                            .clone(),
                        timestamp,
                    )
                } else {
                    dreamvm_process::ResidentCallTraceRecipe::relationship_event(
                        child.clone(),
                        dreamvm_process::inbox::ResidentRelationshipTraceOperation::GettingLinked,
                        dreamvm_process::inbox::ResidentRelationshipTraceTarget::Pid(
                            observer.clone(),
                        ),
                        timestamp,
                    )
                }
            },
            self.tracer_scheduler_id,
            self.host_op_router.map(|router| router.senders.as_slice()),
        )
        .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
        task.interp
            .charge_reductions(u32::try_from(trace.work_charged).unwrap_or(u32::MAX));
        trace.work_charged = 0;
        let ResidentAccess::Current(parent) = &mut self.context.residents else {
            return Err(ResidentStatelessBifFailure::Dispatch);
        };
        // No heap-moving work remains. Reserve the existing current mailbox
        // before admitting the child, and cancel that reservation on refusal.
        let mut reply_output = Vec::new();
        let reply_reservation = if spawn_reply.is_some() {
            let count = 1 + usize::from(spawn_label.is_some());
            reply_output
                .try_reserve_exact(count)
                .map_err(|_| ResidentStatelessBifFailure::HolderAllocation)?;
            reply_output.resize(count, heap_scope.non_value());
            let purpose = if spawn_label.is_some() {
                let metadata = &seq_trace
                    .as_ref()
                    .expect("installed label retains spawn trace")
                    .reply_metadata;
                let (previous, current) = metadata.selected_serial_pair();
                use dreamvm_process::SeqTraceFlag as Flag;
                dreamvm_process::InboxMessageTokenPurpose::Install(
                    dreamvm_process::ResidentSeqTraceMetadata::new_unadmitted(
                        previous,
                        current,
                        metadata.selected_flag(Flag::Send),
                        metadata.selected_flag(Flag::Receive),
                        metadata.selected_flag(Flag::Print),
                        metadata.selected_flag(Flag::Timestamp),
                        metadata.selected_flag(Flag::MonotonicTimestamp),
                        metadata.selected_flag(Flag::StrictMonotonicTimestamp),
                        Some(child.clone().into()),
                    ),
                )
            } else {
                dreamvm_process::InboxMessageTokenPurpose::Reset
            };
            let data_mode = dreamvm_process::inbox::InboxMessageDataMode::from_off_heap(
                parent.process().effective_message_queue_data_off_heap(),
            );
            Some(
                parent
                    .process_mut()
                    .inbox
                    .reserve_message_insertion_with_mode(purpose, false, count, data_mode)
                    .map_err(|_| ResidentStatelessBifFailure::HolderAllocation)?,
            )
        } else {
            None
        };
        let mut reply_output = reply_output.into_boxed_slice();
        let mut reply_reservation = reply_reservation;
        let mut built = Some(built);
        let mut parent_token = parent_token;
        let mut child_trace = child_trace;
        let target_routes = child_trace
            .as_mut()
            .map_or_else(Vec::new, |prepared| prepared.take_retirement_routes());
        let mut remote_alias = None;
        let remote_publication = remote.is_some();
        let mut remote_monitor_tag = if remote_publication {
            monitor_tag.take()
        } else {
            None
        };
        if let Some(receipt) = remote.as_mut() {
            let linked = link.is_some();
            let priority_link = link.is_some_and(|link| link.priority);
            let priority_monitor = monitor.is_some_and(|monitor| monitor.priority);
            let alias = monitor.and_then(|monitor| monitor.alias);
            if parent
                .process_mut()
                .try_reserve_selected_local_spawn_parent(
                    linked,
                    priority_link,
                    monitor_ref.is_some(),
                    priority_monitor,
                    remote_monitor_tag.is_some(),
                    alias.is_some(),
                )
                .is_err()
            {
                if let Some(reservation) = reply_reservation.take() {
                    parent
                        .process_mut()
                        .inbox
                        .cancel_message_insertion(reservation)
                        .expect("prepared spawn reply");
                }
                return Err(ResidentStatelessBifFailure::HolderAllocation);
            }
            let alias_reservation =
                if let (Some(_), Some(reference)) = (alias, monitor_ref.as_ref()) {
                    match self
                        .context
                        .state
                        .reserve_selected_process_alias(reference.clone(), observer.clone())
                    {
                        Ok(reservation) => Some(reservation),
                        Err(_) => {
                            if let Some(reservation) = reply_reservation.take() {
                                parent
                                    .process_mut()
                                    .inbox
                                    .cancel_message_insertion(reservation)
                                    .expect("prepared spawn reply");
                            }
                            return Err(ResidentStatelessBifFailure::HolderAllocation);
                        }
                    }
                } else {
                    None
                };
            remote_alias = alias_reservation;
            // This is private ACK preparation, not parent effect publication.
            receipt.prepare_acknowledgement(inherited.take(), child_flags);
        }
        let mut retired_associations = None;
        #[cfg(test)]
        let takeover_ip = TEST_LOCAL_SPAWN_PARENT_TAKEOVER.with(|armed| {
            armed.borrow_mut().take().map(|environment| {
                let ip = task.interp.ip;
                environment.request_global_halt(39, crate::HaltKind::Immediate);
                ip
            })
        });
        let mut ordinary_refusal = false;
        let published = {
            let mut commit_parent_result = |process: &mut dreamvm_process::Process| {
                if remote_publication {
                    let alias = monitor.and_then(|monitor| monitor.alias);
                    let alias_mode = match alias {
                        Some(dreamvm_process::SelectedLocalSpawnAliasMode::Demonitor) => {
                            Some(dreamvm_process::AliasMonitorMode::Demonitor)
                        }
                        Some(dreamvm_process::SelectedLocalSpawnAliasMode::ReplyDemonitor) => {
                            Some(dreamvm_process::AliasMonitorMode::ReplyDemonitor)
                        }
                        Some(dreamvm_process::SelectedLocalSpawnAliasMode::ExplicitUnalias)
                        | None => None,
                    };
                    process.commit_selected_local_spawn_parent(
                        child.clone(),
                        link.is_some(),
                        link.is_some_and(|link| link.priority),
                        monitor_ref.clone(),
                        monitor.is_some_and(|monitor| monitor.priority),
                        remote_monitor_tag.take(),
                        alias_mode,
                    );
                    if let Some(alias) = remote_alias.take() {
                        assert!(alias.commit());
                    }
                }
                if let Some(mut reservation) = reply_reservation.take() {
                    let mut reply = spawn_reply.take().expect("reserved spawn reply");
                    let mut literal_area_admissions = reply.take_literal_area_admission_custody();
                    reply.publish_into(&mut reply_output[0]);
                    if let Some(mut label) = spawn_label.take() {
                        let label_admissions = label.take_literal_area_admission_custody();
                        if literal_area_admissions.is_empty() {
                            literal_area_admissions = label_admissions;
                        }
                        label.publish_into(&mut reply_output[1]);
                    }
                    reservation.retain_literal_area_admissions(literal_area_admissions);
                    process
                        .inbox
                        .publish_reserved_messages(reservation, std::mem::take(&mut reply_output));
                }
                retired_associations = child_trace.take().map(|prepared| {
                    trace_sessions
                        .as_mut()
                        .expect("spawn child retains its trace guard")
                        .commit_selected_link_trace_target(child.clone(), prepared)
                        .1
                });
                if let Some(inheritance) = inheritance.as_ref() {
                    let flags = trace_sessions
                        .as_mut()
                        .expect("spawn source retains its trace guard")
                        .commit_selected_link_trace_source(&observer, inheritance);
                    process.flags.trace_flags = flags;
                }
                if let Some(prepared) = parent_token.take() {
                    process.commit_selected_seq_trace_spawn(prepared);
                    if asynchronous.is_none()
                        && let Some(events) = seq_trace.as_ref()
                    {
                        process.commit_selected_spawn_reply_counters(&events.reply_metadata);
                    }
                }
                task.interp
                    .finish_direct_process_bif_return_build(
                        call_owner.take().expect("one local spawn terminal"),
                        built.take().expect("one prepared spawn return"),
                    )
                    .expect("a leased local-spawn call retains its prepared return destination");
            };
            let mut revoked = false;
            if let Some(receipt) = remote.as_ref() {
                match receipt.parent_publication_permit() {
                    Some(permit) => permit
                        .with_publication(|| commit_parent_result(parent.process_mut()))
                        .is_some(),
                    None => {
                        commit_parent_result(parent.process_mut());
                        true
                    }
                }
            } else {
                let admission = parent.admit_selected_local_beam_child(
                    self.context.state,
                    reserved.expect("same-home private reservation"),
                    intent.take().expect("one private intent"),
                    pending_storage.expect("same-home pending storage"),
                    inherited.take(),
                    child_flags,
                    system_process,
                    link,
                    monitor,
                    monitor_ref.clone(),
                    &mut monitor_tag,
                    &mut lifecycle,
                    &mut revoked,
                    &mut commit_parent_result,
                );
                ordinary_refusal = admission.is_err() && !revoked;
                admission.is_ok()
            }
        };
        if ordinary_refusal {
            if let Some(reservation) = reply_reservation.take() {
                parent
                    .process_mut()
                    .inbox
                    .cancel_message_insertion(reservation)
                    .expect("unpublished spawn reply retains its reservation");
            }
            return Err(ResidentStatelessBifFailure::TerminalInstall);
        }
        drop(trace_sessions);
        if !published {
            if let Some(reservation) = reply_reservation.take() {
                parent
                    .process_mut()
                    .inbox
                    .cancel_message_insertion(reservation)
                    .expect("unpublished spawn reply retains its reservation");
            }
            #[cfg(test)]
            if let Some(ip) = takeover_ip {
                assert_eq!(task.interp.ip, ip, "revocation advances no instruction");
                let call = call_owner
                    .as_ref()
                    .expect("revocation retains its original call");
                let nil = heap_scope.nil();
                for (index, expected) in [(0, "trace_spawn_link_events"), (1, "worker")] {
                    let pin = task
                        .interp
                        .pin_direct_process_bif_argument(call, heap_scope, index)
                        .expect("original source role remains qualified");
                    let atom = heap_scope
                        .with_pinned_term_ref_pair(&pin, nil, |value, _| {
                            value
                                .as_atom()
                                .expect("valid atom source")
                                .expect("original atom argument")
                        })
                        .expect("original input root belongs to the current owner");
                    assert_eq!(atom.as_str(), expected);
                }
                let pin = task
                    .interp
                    .pin_direct_process_bif_argument(call, heap_scope, 2)
                    .expect("original argument list remains qualified");
                assert!(
                    heap_scope
                        .with_pinned_term_ref_pair(&pin, nil, |value, _| value.is_nil())
                        .expect("original list root belongs to the current owner")
                );
                let process = parent.process_mut();
                assert!(process.rare_opt().is_none_or(|rare| rare.links.is_empty()
                    && rare.monitors_out.is_empty()
                    && rare.alias_monitors_out.is_empty()));
                assert_eq!(
                    process.inbox.message_len(),
                    0,
                    "no unpublished reply enters the mailbox"
                );
                TEST_LOCAL_SPAWN_REVOKED_PROOFS.with(|count| count.set(count.get() + 1));
            }
            if remote_publication {
                monitor_tag = remote_monitor_tag.take();
            }
            let (request, reply) = match seq_trace {
                Some(events) => (Some(events.request), Some(events.reply)),
                None => (None, None),
            };
            return Ok(RunningSelectedProcessBifSettlement::LocalSpawn(
                crate::task::PendingResidentLocalSpawn {
                    call: call_owner.take(),
                    request: retry_request,
                    phase: crate::task::PendingResidentLocalSpawnPhase::Revoked {
                        receipt: None,
                        sources: PendingSelectedRevokedSpawn {
                            trace: PendingSelectedRootlessTrace {
                                lifecycle: lifecycle.take(),
                                cohorts: [request, Some(trace), reply],
                                next: 0,
                                complete: false,
                                relationship: None,
                                relationship_call: None,
                                relationship_result: None,
                                relationship_settled: false,
                                relationship_revoked: false,
                                route_sources: Vec::new(),
                                retired: false,
                                terminal_incident: None,
                                port_birth: None,
                                port_call: None,
                                port_trace_phase: SelectedPortBirthTracePhase::None,
                                port_start: None,
                                start_exit: Vec::new(),
                            },
                            trace_arguments,
                            reply_tag,
                            monitor_tag,
                            routes,
                            target_routes,
                            ordinary_routes,
                            inheritance,
                            child_trace,
                            unused_intent: intent,
                            containment: Some(containment),
                        },
                    },
                },
            ));
        }
        if let Some(receipt) = remote.as_mut() {
            receipt.reply_published();
        }
        let publication = if trace.needs_postlease() {
            assert!(task.pending_resident_materialization.is_none());
            let (request, reply) = match seq_trace {
                Some(events) => (Some(events.request), Some(events.reply)),
                None => (None, None),
            };
            task.pending_resident_materialization.set(Some(
                crate::task::PendingResidentMaterialization::RootlessTrace(
                    PendingSelectedRootlessTrace {
                        lifecycle: lifecycle.take(),
                        cohorts: [request, Some(trace), reply],
                        next: 0,
                        complete: false,
                        relationship: None,
                        relationship_call: None,
                        relationship_result: None,
                        relationship_settled: false,
                        relationship_revoked: false,
                        route_sources: Vec::new(),
                        retired: false,
                        terminal_incident: None,
                        port_birth: None,
                        port_call: None,
                        port_trace_phase: SelectedPortBirthTracePhase::None,
                        port_start: None,
                        start_exit: Vec::new(),
                    },
                ),
            ));
            Ok(())
        } else {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                if let Some(events) = seq_trace {
                    publish_selected_relationship_trace(
                        &mut self.context,
                        Some(port_table),
                        events.request,
                    )?;
                    publish_selected_relationship_trace(
                        &mut self.context,
                        Some(port_table),
                        trace,
                    )?;
                    publish_selected_relationship_trace(
                        &mut self.context,
                        Some(port_table),
                        events.reply,
                    )
                } else {
                    publish_selected_relationship_trace(&mut self.context, Some(port_table), trace)
                }
            }))
            .and_then(|publication| publication)
        };
        retain_first_panic(publication, &mut containment.terminal.holder_drop_panic);
        retain_first_panic(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                drop((
                    trace_arguments,
                    reply_tag,
                    routes,
                    target_routes,
                    ordinary_routes,
                    inheritance,
                    retired_associations,
                ));
            })),
            &mut containment.terminal.holder_drop_panic,
        );
        report_running_resident_stateless_build_retirement(retirement_incident, "local-spawn");
        drop(lifecycle.take());
        if containment.terminal.holder_drop_panic.is_some() {
            Ok(RunningSelectedProcessBifSettlement::PostpublicationIncident(containment))
        } else {
            Ok(RunningSelectedProcessBifSettlement::Continue)
        }
    }
}
