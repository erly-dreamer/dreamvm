//! Non-signaling process-info reads under the actual stopped target owner.

use crate::process_info_probe::ProcessInfoProbePhase;
use crate::process_kernel::*;
use dreamvm_node_substrate::process_info_probe::{
    ProcessInfoProbeCompletion, ProcessInfoProbeRequest, ProcessInfoProbeResult,
};

struct ProcessInfoProbeSnapshot {
    detached: dreamvm_term::DetachedTerm,
    work_reductions: u32,
    retirement_incident: bool,
}

/// Pending arrivals include the shared, not-yet-claimed frontier. Old inner
/// messages do not preclude the read: this query never fetches the Inbox.
fn process_info_probe_is_quiet(process: &dreamvm_process::Process) -> bool {
    !matches!(
        process.status,
        ProcessStatus::Running | ProcessStatus::Exiting(_) | ProcessStatus::Exited
    ) && !process.has_staged_arrival()
        && !process
            .generation_claim()
            .is_some_and(|claim| claim.has_staged_arrival())
        && process.inbox.signal_is_empty()
        && process.inbox.message_len() == process.inbox.inner_message_count()
        && !process.has_pending_system_gc()
        && !process.has_pending_system_code_checks()
        && !process.has_pending_internal_system_code_checks()
        && !process.has_pending_system_task_signal()
        && process
            .rare_opt()
            .is_none_or(|rare| rare.pending_introspect.is_empty())
}

/// A pending birth already owns its Process fields. Its execution and birth
/// sources are not yet in a Task, so only source-free Process fields qualify.
/// The same snapshot/result builder serves them without activating the child.
/// Initial-call metadata and inherited trace flags publish later in the birth
/// transaction, so they require the existing signal fallback until activation.
fn pending_probe_reads_process_fields(request: &ProcessInfoProbeRequest) -> bool {
    request.keys.iter().all(|key| {
        matches!(
            key.as_str(),
            "registered_name"
                | "priority"
                | "trap_exit"
                | "status"
                | "message_queue_len"
                | "reductions"
                | "garbage_collection"
                | "error_handler"
                | "last_calls"
                | "group_leader"
                | "min_heap_size"
                | "min_bin_vheap_size"
                | "max_heap_size"
                | "message_queue_data"
                | "fullsweep_after"
                | "parent"
                | "async_dist"
                | "priority_messages"
        )
    })
}

fn probe_parsed(
    request: &ProcessInfoProbeRequest,
) -> Result<dreamvm_interp::SelectedIntrospectParsedRequest, SelectedIntrospectTargetBuildFailure> {
    let mut keys = Vec::new();
    keys.try_reserve_exact(request.keys.len())
        .map_err(|_| SelectedIntrospectTargetBuildFailure::Retry)?;
    keys.extend(
        request
            .keys
            .iter()
            .cloned()
            .map(dreamvm_interp::SelectedIntrospectParsedKey::Atom),
    );
    Ok(dreamvm_interp::SelectedIntrospectParsedRequest {
        keys,
        pins: Vec::new(),
        list_form: request.list_form,
        omit_absent_registered_name: request.omit_absent_registered_name,
        debugger: None,
    })
}

fn taskless_probe_execution(
    keys: usize,
) -> Result<dreamvm_interp::SelectedIntrospectExecutionSnapshot, SelectedIntrospectTargetBuildFailure>
{
    let mut lookup_value_pins = Vec::new();
    lookup_value_pins
        .try_reserve_exact(keys)
        .map_err(|_| SelectedIntrospectTargetBuildFailure::Retry)?;
    lookup_value_pins.resize(keys, None);
    Ok(dreamvm_interp::SelectedIntrospectExecutionSnapshot {
        debugger_plan: None,
        current: None,
        current_location: None,
        frames: Vec::new(),
        backtrace: Vec::new(),
        stack_size: 0,
        catch_level: 0,
        dictionary: Vec::new(),
        label_pin: None,
        lookup_value_pins,
    })
}

#[allow(clippy::too_many_arguments)]
fn finish_probe_snapshot(
    process: &mut dreamvm_process::Process,
    heap: &mut dreamvm_gc::ProcessTermScope<'_>,
    state: &dreamvm_process::ProcessState,
    port_table: Option<&dreamvm_port::PortTable>,
    parsed: dreamvm_interp::SelectedIntrospectParsedRequest,
    mut snapshot: dreamvm_process::SelectedProcessInfoSnapshot,
    execution: dreamvm_interp::SelectedIntrospectExecutionSnapshot,
    mut pins: Vec<dreamvm_term::RegionSetPinnedTerm>,
    retirement: &mut Option<dreamvm_gc::ProcessOwnedTermCohortDetachCancellation>,
) -> Result<ProcessInfoProbeSnapshot, SelectedIntrospectTargetBuildFailure> {
    complete_selected_introspect_snapshot(&mut snapshot, heap, &parsed, port_table, state)
        .map_err(|_| SelectedIntrospectTargetBuildFailure::Retry)?;
    let include_seq_trace = parsed.keys.iter().any(|key| {
        matches!(key, dreamvm_interp::SelectedIntrospectParsedKey::Atom(name) if name.as_str() == "sequential_trace_token")
    });
    let (process_pins, message_pins, seq_trace) = process
        .selected_inner_process_info_pins(heap, pins.len(), false, include_seq_trace)
        .map_err(|_| SelectedIntrospectTargetBuildFailure::Retry)?;
    pins.extend(process_pins);
    let (plan, work_reductions) = prepare_selected_introspect_plan(
        parsed,
        execution,
        snapshot,
        state.registered_name(&process.pid),
        state.local_node(),
        message_pins,
        seq_trace,
        pins.len(),
    )
    .map_err(|_| SelectedIntrospectTargetBuildFailure::Retry)?;
    let (detached, retirement_incident) = build_selected_introspect_result(
        heap,
        state.term_domain_lease(),
        state.atom_table(),
        plan,
        pins,
        retirement,
    )?;
    Ok(ProcessInfoProbeSnapshot {
        detached,
        work_reductions,
        retirement_incident,
    })
}

impl ProcessKernel {
    /// Publish only after parking the original caller. No BEAM trap or receive
    /// wait is installed, so its logical reduction allowance remains open.
    pub(crate) fn advance_process_info_probe(
        &mut self,
        caller: &DreamPid,
        process_bifs: &dreamvm_bif_erlang::ProcessBifTable,
        port_table: &dreamvm_port::PortTable,
    ) -> Option<bool> {
        use crate::task::PendingResidentMaterialization as Purpose;
        if self.resident_has_pending_owner_exit(caller) {
            return Some(false);
        }
        let mut lease = self.residents.lease_pid(caller).ok()??;
        let source = lease
            .with_active_beam(|scope| {
                let (task, _, _, mut resident) = scope.into_parts();
                let Some(Purpose::ProcessInfoProbe(pending)) =
                    task.pending_resident_materialization.as_mut()
                else {
                    return None;
                };
                if !pending.validates(&task.interp) {
                    return None;
                }
                match std::mem::replace(&mut pending.phase, ProcessInfoProbePhase::Running) {
                    ProcessInfoProbePhase::Admission(source) => {
                        resident.process_mut().status = ProcessStatus::TrapWaiting;
                        Some((pending.home, source))
                    }
                    phase => {
                        pending.phase = phase;
                        None
                    }
                }
            })
            .ok()
            .flatten();
        let Some((home, source)) = source else {
            lease
                .restore_origin()
                .expect("unpublished probe restores its original seat");
            return Some(false);
        };
        lease.finish_parked();
        let Some(router) = &self.query_router else {
            self.complete_process_info_probe(source, process_bifs, Some(port_table));
            return Some(false);
        };
        if home == router.home {
            self.complete_process_info_probe(source, process_bifs, Some(port_table));
            return Some(false);
        }
        let source = if let Some(sender) = router.senders.get(home) {
            match sender.send(dreamvm_node_substrate::SubstrateQuery::ProcessInfoProbe(
                source,
            )) {
                Ok(()) => {
                    if let Some(wake) = router.notifies.get(home) {
                        wake.notify_one();
                    }
                    return Some(false);
                }
                Err(std::sync::mpsc::SendError(
                    dreamvm_node_substrate::SubstrateQuery::ProcessInfoProbe(source),
                )) => source,
                Err(_) => unreachable!("the refused query is the original process-info input"),
            }
        } else {
            source
        };
        // A closed or withdrawn home cannot strand the admitted caller. Its
        // original signal route still owns the definitive missing/dead result.
        self.finish_process_info_probe(source, ProcessInfoProbeResult::NeedSignal);
        Some(false)
    }

    pub(crate) fn complete_process_info_probe(
        &mut self,
        request: ProcessInfoProbeRequest,
        process_bifs: &dreamvm_bif_erlang::ProcessBifTable,
        port_table: Option<&dreamvm_port::PortTable>,
    ) {
        let mut detach_retirement = None;
        let result = self.read_process_info_probe(
            &request,
            process_bifs,
            port_table,
            &mut detach_retirement,
        );
        let result = if let Some(cancellation) = detach_retirement.take() {
            match cancellation.retire() {
                Ok(()) => result,
                Err(incident) => Err(SelectedIntrospectTargetBuildFailure::Contained(incident)),
            }
        } else {
            result
        };
        // Promotion and all rejected result retirement follow the target loan.
        let result = match result {
            Ok(Some(snapshot)) => {
                let ProcessInfoProbeSnapshot {
                    detached,
                    work_reductions,
                    retirement_incident,
                } = snapshot;
                match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    detached.into_owned()
                })) {
                    Ok(Ok(owned)) => self.prepare_process_info_probe_result(
                        owned,
                        Some(work_reductions),
                        retirement_incident,
                    ),
                    Ok(Err(_)) => {
                        report_running_resident_stateless_build_retirement(
                            retirement_incident,
                            "process-info-probe",
                        );
                        ProcessInfoProbeResult::NeedSignal
                    }
                    Err(incident) => {
                        crate::host_attachment::retire_panic_contained(incident);
                        ProcessInfoProbeResult::NeedSignal
                    }
                }
            }
            Ok(None) => self.prepare_process_info_probe_result(
                dreamvm_term::OwnedTerm::portable_atom(erly_symbols::Atom::known("undefined")),
                None,
                false,
            ),
            Err(SelectedIntrospectTargetBuildFailure::Contained(incident)) => {
                crate::host_attachment::retire_panic_contained(incident);
                ProcessInfoProbeResult::NeedSignal
            }
            Err(_) => ProcessInfoProbeResult::NeedSignal,
        };
        self.finish_process_info_probe(request, result);
    }

    fn finish_process_info_probe(
        &self,
        mut request: ProcessInfoProbeRequest,
        result: ProcessInfoProbeResult,
    ) {
        let completion = ProcessInfoProbeCompletion {
            target: request.target.clone(),
            resume_ip: request.resume_ip,
            result,
        };
        if let Err(rejected) = request
            .completion
            .take()
            .expect("one original query completion")
            .send_recovering(
                dreamvm_node_substrate::ResidentHostOp::ProcessInfoProbeCompleted(completion),
            )
        {
            rejected.into_op().reject_process_gone();
        }
    }

    fn prepare_process_info_probe_result(
        &self,
        owned: dreamvm_term::OwnedTerm,
        work_reductions: Option<u32>,
        retirement_incident: bool,
    ) -> ProcessInfoProbeResult {
        let plan = PreparedTermBuildPlan::build(1, |builder, roots| {
            let result = builder.existing(
                roots
                    .first()
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            )?;
            builder.select_result(result)
        });
        let mut sources = Vec::new();
        match plan {
            Ok(plan) if sources.try_reserve_exact(1).is_ok() => {
                sources.push(owned);
                ProcessInfoProbeResult::Ready {
                    owned: Some(sources),
                    plan: Some(plan.into_transfer()),
                    work_reductions,
                    retirement_incident,
                }
            }
            _ => {
                report_running_resident_stateless_build_retirement(
                    retirement_incident,
                    "process-info-probe",
                );
                if let Some(incident) = retire_selected_send_values(owned) {
                    crate::host_attachment::retire_panic_contained(incident);
                }
                ProcessInfoProbeResult::NeedSignal
            }
        }
    }

    fn read_process_info_probe(
        &mut self,
        request: &ProcessInfoProbeRequest,
        process_bifs: &dreamvm_bif_erlang::ProcessBifTable,
        port_table: Option<&dreamvm_port::PortTable>,
        retirement: &mut Option<dreamvm_gc::ProcessOwnedTermCohortDetachCancellation>,
    ) -> Result<Option<ProcessInfoProbeSnapshot>, SelectedIntrospectTargetBuildFailure> {
        let pid = &request.target;
        if !self.home_is_local(pid)
            || self.owner_route_is_moving(pid)
            || self.resident_has_pending_owner_exit(pid)
            || self.gc_source_is_frozen(pid)
        {
            return Err(SelectedIntrospectTargetBuildFailure::Retry);
        }
        let kind = self
            .residents
            .resident_execution_kind(pid)
            .map_err(|_| SelectedIntrospectTargetBuildFailure::Retry)?;
        if kind == Some(ResidentExecutionKind::RustHost) {
            return self.read_rust_host_process_info_probe(request, port_table, retirement);
        }
        let (state, residents, absence) = self
            .split_resident_gc_owner(pid)
            .map_err(|_| SelectedIntrospectTargetBuildFailure::Retry)?;
        let Some(mut lease) = residents
            .lease_pid(pid)
            .map_err(|_| SelectedIntrospectTargetBuildFailure::Retry)?
        else {
            return Ok(None);
        };
        if !process_info_probe_is_quiet(lease.process()) || lease.has_required_inbox_prefix() {
            lease
                .restore_origin()
                .map_err(|_| SelectedIntrospectTargetBuildFailure::Fatal)?;
            return Err(SelectedIntrospectTargetBuildFailure::Retry);
        }
        let term_lease = state.term_domain_lease();
        let transaction = match lease.execution_kind() {
            ResidentExecutionKind::PendingSpawn if pending_probe_reads_process_fields(request) => {
                Ok(lease.with_exact_resident(|mut resident, mut heap_scope| {
                    let parsed = probe_parsed(request)?;
                    let heap_observation = selected_process_info_heap_observation(&heap_scope, &parsed);
                    let snapshot = resident.process().selected_process_info_snapshot_fields_at(
                        heap_observation, &resident.process().status, selected_process_info_fields(&parsed),
                    );
                    let execution = taskless_probe_execution(parsed.keys.len())?;
                    // These fields need no heap census, interpreter roots or
                    // pending-birth source. This projection never collects.
                    finish_probe_snapshot(resident.process_mut(), &mut heap_scope, state, port_table,
                        parsed, snapshot, execution, Vec::new(), retirement)
                }))
            }
            ResidentExecutionKind::Beam => lease.with_active_beam(|scope| {
                let (task, mut heap_scope, mut store_roots, mut resident) = scope.into_parts();
                let parsed = probe_parsed(request)?;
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
                let snapshot = resident.process().selected_process_info_snapshot_fields_at(
                    heap_observation, &resident.process().status, selected_process_info_fields(&parsed),
                );
                let mut pins = Vec::new();
                task.interp.seed_activated_dispatch_module(&task.module);
                let execution = task.interp.selected_introspect_execution_snapshot(
                    process_bifs, &mut heap_scope, &parsed, &mut pins, snapshot.sensitive,
                    state.spawn_defaults().get().backtrace_depth,
                    snapshot.status == dreamvm_process::SelectedProcessInfoStatus::Suspended,
                ).map_err(|_| SelectedIntrospectTargetBuildFailure::Fatal)?;
                finish_probe_snapshot(
                    resident.process_mut(), &mut heap_scope, state, port_table, parsed,
                    snapshot, execution, pins, retirement,
                )
            }).map_err(|_| SelectedIntrospectTargetBuildFailure::Retry),
            ResidentExecutionKind::Taskless => lease.with_taskless_gc_scope(|process, mut heap_scope, store_roots| {
                let parsed = probe_parsed(request)?;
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
                let snapshot = process.selected_process_info_snapshot_fields_at(heap_observation, &process.status, selected_process_info_fields(&parsed));
                let execution = taskless_probe_execution(parsed.keys.len())?;
                finish_probe_snapshot(
                    process, &mut heap_scope, state, port_table, parsed, snapshot,
                    execution, Vec::new(), retirement,
                )
            }).map_err(|_| SelectedIntrospectTargetBuildFailure::Retry),
            _ => {
                lease.restore_origin().map_err(|_| SelectedIntrospectTargetBuildFailure::Fatal)?;
                return Err(SelectedIntrospectTargetBuildFailure::Retry);
            }
        };
        lease
            .restore_origin()
            .map_err(|_| SelectedIntrospectTargetBuildFailure::Fatal)?;
        transaction?.map(Some)
    }

    fn read_rust_host_process_info_probe(
        &mut self,
        request: &ProcessInfoProbeRequest,
        port_table: Option<&dreamvm_port::PortTable>,
        retirement: &mut Option<dreamvm_gc::ProcessOwnedTermCohortDetachCancellation>,
    ) -> Result<Option<ProcessInfoProbeSnapshot>, SelectedIntrospectTargetBuildFailure> {
        let pid = &request.target;
        let (directory, key) = self
            .host_attachments
            .active_identity(pid)
            .ok_or(SelectedIntrospectTargetBuildFailure::Retry)?;
        let (state, residents, native_owner) = self
            .split_rust_host_gc_owner(
                pid,
                directory,
                crate::host_attachment::RustHostEffectPurpose::Live,
            )
            .map_err(|_| SelectedIntrospectTargetBuildFailure::Retry)?;
        let Some(mut lease) = residents
            .lease_pid(pid)
            .map_err(|_| SelectedIntrospectTargetBuildFailure::Retry)?
        else {
            return Ok(None);
        };
        if !process_info_probe_is_quiet(lease.process()) || lease.has_required_inbox_prefix() {
            lease
                .restore_origin()
                .map_err(|_| SelectedIntrospectTargetBuildFailure::Fatal)?;
            return Err(SelectedIntrospectTargetBuildFailure::Retry);
        }
        let term_lease = state.term_domain_lease();
        let transaction = lease.with_rust_host_gc_scope(key, |process, mut heap_scope, mut store_roots| {
            let parsed = probe_parsed(request)?;
                    let observation = if crate::process_kernel::introspect::selected_process_info_requires_heap_inventory(&parsed) {
                        let off_heap = process.message_queue_data_off_heap();
                        let plan = RootCountPlan::rust_host(process);
                        let authorities = RustHostResidentRootAuthorities {
                            state: state.gc_root_authorities(),
                            store: store_roots.reborrow(),
                        };
                        let scope = RootScope::split_rust_host(
                            process, authorities, native_owner.reborrow(),
                        );
                        let inventory = RustHostRootInventory::new(scope, plan);
                        let mut zero_roots = None;
                        let observation = heap_scope.observe_heap_with_root_inventory(
                            term_lease,
                            |admission| {
                                let inventory = inventory.admit(admission)?;
                                let excluded = Some((inventory.selected_mailbox_root_range(), off_heap));
                                let (roots, zero, post) = inventory.into_process_region_collection_parts();
                                zero_roots = Some(zero);
                                Ok::<_, crate::root_inventory::RootInventoryAdmissionError>((roots, post, excluded))
                            },
                        );
                        drop(zero_roots);
                        observation.map_err(|_| SelectedIntrospectTargetBuildFailure::Retry)?
                    } else {
                        heap_scope.observation()
                    };
            let snapshot = process.selected_process_info_snapshot_fields_at(observation, &process.status, selected_process_info_fields(&parsed));
            // Dictionary and label requests always force the ordinary signal.
            let execution = taskless_probe_execution(parsed.keys.len())?;
            finish_probe_snapshot(
                process, &mut heap_scope, state, port_table, parsed, snapshot,
                execution, Vec::new(), retirement,
            )
        });
        lease
            .restore_origin()
            .map_err(|_| SelectedIntrospectTargetBuildFailure::Fatal)?;
        transaction
            .map_err(|_| SelectedIntrospectTargetBuildFailure::Retry)?
            .map(Some)
    }

    pub(crate) fn accept_process_info_probe_completion(
        &mut self,
        caller: DreamPid,
        generation: dreamvm_process::DirectoryGeneration,
        completion: ProcessInfoProbeCompletion,
    ) -> bool {
        // The original capability names the caller generation, but its sender
        // may name an earlier home. Requalify delivery without changing the
        // completed snapshot or replaying the original query.
        if self
            .state
            .pid_directory_handle()
            .directory_generation(&caller)
            == Some(generation)
        {
            if self.owner_route_is_moving(&caller) {
                self.retain_process_info_probe_completion(caller, generation, completion);
                return true;
            }
            if let Some(router) = &self.host_op_router
                && let Some(home) = self.state.coordination_owner_home(&caller)
                && home != router.home
            {
                let operation = HostOp::Resident {
                    subject: caller,
                    generation,
                    op: Box::new(
                        dreamvm_node_substrate::ResidentHostOp::ProcessInfoProbeCompleted(
                            completion,
                        ),
                    ),
                };
                let refused = match router.senders.get(home) {
                    Some(sender) => match sender.send_recovering(operation) {
                        Ok(()) => {
                            if let Some(wake) = router.notifies.get(home) {
                                wake.notify_one();
                            }
                            return false;
                        }
                        Err(refused) => refused.into_op(),
                    },
                    None => operation,
                };
                // The existing trusted FIFO owns the exact envelope through
                // forwarding refusal and retires it on scheduler teardown.
                assert!(self.pending_selected_host_relationship.is_none());
                self.pending_selected_host_relationship = Some(
                    PendingSelectedHostRelationship::from_operation(Some(refused)),
                );
                return true;
            }
        }
        let mut source = Some(completion);
        let mut owner_visited = false;
        if self
            .state
            .pid_directory_handle()
            .directory_generation(&caller)
            == Some(generation)
            && self.residents.claim_current_thread().is_ok()
            && let Ok(Some(mut lease)) = self.residents.lease_pid(&caller)
        {
            let accepted = lease
                .with_active_beam(|scope| {
                    owner_visited = true;
                    let (task, _, _, resident) = scope.into_parts();
                    if resident.process().status != ProcessStatus::TrapWaiting {
                        return false;
                    }
                    let Some(crate::task::PendingResidentMaterialization::ProcessInfoProbe(
                        pending,
                    )) = task.pending_resident_materialization.as_mut()
                    else {
                        return false;
                    };
                    let completion = source.as_ref().expect("one original probe completion");
                    // The captured generation and sole Running purpose establish
                    // freshness; target and IP are additional crosschecks.
                    if !pending.validates(&task.interp)
                        || !matches!(pending.phase, ProcessInfoProbePhase::Running)
                        || pending.target != completion.target
                        || pending.resume_ip != completion.resume_ip
                    {
                        return false;
                    }
                    pending.phase = ProcessInfoProbePhase::Completed(
                        source.take().expect("one qualified result"),
                    );
                    true
                })
                .unwrap_or(false);
            if accepted {
                lease.process_mut().status = ProcessStatus::Runnable;
                let _ = lease.finish_queued(false);
            } else {
                lease
                    .restore_origin()
                    .expect("rejected probe result restores the original seat");
            }
        }
        if let Some(source) = source {
            if !owner_visited
                && self
                    .state
                    .pid_directory_handle()
                    .directory_generation(&caller)
                    == Some(generation)
            {
                // A sibling may begin another move after either route read.
                // Failure to visit a still-live owner preserves the original
                // envelope for requalification instead of discarding its reply.
                self.retain_process_info_probe_completion(caller, generation, source);
                return true;
            }
            if let Err(incident) = source.retire() {
                crate::host_attachment::retire_panic_contained(incident);
            }
        }
        false
    }

    fn retain_process_info_probe_completion(
        &mut self,
        caller: DreamPid,
        generation: dreamvm_process::DirectoryGeneration,
        completion: ProcessInfoProbeCompletion,
    ) {
        assert!(self.pending_selected_host_relationship.is_none());
        self.pending_selected_host_relationship = Some(
            PendingSelectedHostRelationship::from_operation(Some(HostOp::Resident {
                subject: caller,
                generation,
                op: Box::new(
                    dreamvm_node_substrate::ResidentHostOp::ProcessInfoProbeCompleted(completion),
                ),
            })),
        );
    }
}

#[cfg(all(test, feature = "test-observability"))]
#[path = "process_info_tests.rs"]
mod tests;
