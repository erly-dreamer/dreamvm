//! Selected trace publication and settlement: call, match-spec, sequence and receive traces.

use crate::process_kernel::*;

#[cfg(feature = "beam")]
impl<'scope> ActiveBeamKernelResidentScope<'scope> {
    /// Admit and publish one frozen rootless schedule edge under this lease.
    pub(crate) fn publish_running_schedule_trace(
        &mut self,
        port_table: &mut dreamvm_port::PortTable,
        event: &mut PendingSelectedScheduleTrace,
    ) -> Result<(usize, std::thread::Result<()>), ()> {
        if event.routes.iter().any(|route| matches!(&route.destination,
            dreamvm_trace::registry::SelectedTraceDestination::Module { module, .. } if module.as_str() != "erl_tracer")) {
            return Err(());
        }
        if event.prepared.is_none() {
            event.prepared = Some(event.prepare(
                self.context.state,
                port_table,
                None,
                self.host_op_router.map(|router| router.senders.as_slice()),
            )?);
        }
        if event
            .prepared
            .as_ref()
            .expect("the original edge is prepared")
            .needs_postlease()
        {
            return Err(());
        }
        let prepared = event
            .prepared
            .take()
            .expect("the original edge is prepared");
        let work = prepared.work_charged;
        Ok((
            work,
            publish_selected_relationship_trace(&mut self.context, Some(port_table), prepared),
        ))
    }

    /// Publish one retained GC edge under the collecting process's exact lease.
    pub(crate) fn publish_running_gc_trace(
        &mut self,
        port_table: &mut dreamvm_port::PortTable,
        event: &mut PendingSelectedGcTrace,
    ) -> Result<(usize, std::thread::Result<()>), ()> {
        if event
            .prepared
            .as_ref()
            .is_some_and(|prepared| prepared.cursor == prepared.events.len())
        {
            return Ok((0, Ok(())));
        }
        if event.routes.iter().any(|route| matches!(&route.destination,
            dreamvm_trace::registry::SelectedTraceDestination::Module { module, .. } if module.as_str() != "erl_tracer")) {
            return Err(());
        }
        if event.prepared.is_none() {
            event.prepared = Some(event.prepare(
                self.context.state,
                port_table,
                None,
                self.host_op_router.map(|router| router.senders.as_slice()),
            )?);
        }
        if event
            .prepared
            .as_ref()
            .expect("the original edge is prepared")
            .needs_postlease()
        {
            return Err(());
        }
        let prepared = event
            .prepared
            .take()
            .expect("the original edge is prepared");
        let work = prepared.work_charged;
        Ok((
            work,
            publish_selected_relationship_trace(&mut self.context, Some(port_table), prepared),
        ))
    }

    /// Fold the sealed arrival prefix while the active task still
    /// contributes its exact running roots.
    ///
    /// A recoverable install rejection restores the guarded front. The outer
    /// selected terminal is then parked and retries through the ordinary
    /// task-owning BEAM holder. Permanent source failure retires the sealed
    /// suffix and asks the caller to replace the terminal with `system_limit`.
    pub(crate) fn service_current_selected_receive_trace(
        &mut self,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
    ) -> std::thread::Result<bool> {
        use dreamvm_trace::registry::SelectedTraceDestination;

        let ResidentAccess::Current(resident) = &mut self.context.residents else {
            unreachable!("the active receive trace owns its current resident")
        };
        let Some(holder) = resident.process().selected_receive_trace_holder() else {
            return Ok(true);
        };
        if holder.batch_prepared {
            return Ok(false);
        }
        // A later unsupported route must not observe a published prefix.
        // The interpreter's Program evaluator and port/module destinations
        // join this same transaction before those routes may advance.
        if holder.routes.iter().any(|route| {
            route.program.is_some()
                || !matches!(route.destination, SelectedTraceDestination::Process(_))
        }) {
            return Ok(false);
        }
        if holder.message_source.is_none() {
            let source = match resident.process().detach_selected_receive_trace_message(
                heap_scope,
                self.context.state.term_domain_lease(),
            ) {
                Ok(Some(source)) => source,
                Ok(None) => unreachable!("one observed holder remains installed"),
                Err(dreamvm_gc::ProcessOwnedTermDetachFailure::Fragment(
                    dreamvm_term::RegionSetFragmentDetachRejection::AllocationFailure,
                )) => return Ok(false),
                Err(dreamvm_gc::ProcessOwnedTermDetachFailure::Fragment(
                    dreamvm_term::RegionSetFragmentDetachRejection::Fragment(
                        dreamvm_term::FragmentBuildRejection::ManifestStorage,
                    ),
                )) => return Ok(false),
                Err(dreamvm_gc::ProcessOwnedTermDetachFailure::Publication(
                    dreamvm_term::OwnedTermPublicationRejection::Roots(
                        dreamvm_term::SharedRootPublicationRejection::Storage,
                    ),
                )) => return Ok(false),
                Err(failure) => return Err(Box::new(failure)),
            };
            let mut holder = resident
                .process_mut()
                .take_selected_receive_trace_holder()
                .expect("one observed receive trace remains installed");
            holder.message_source = Some(source);
            resident
                .process_mut()
                .restore_selected_receive_trace_holder(holder);
        }
        let holder = resident
            .process_mut()
            .take_selected_receive_trace_holder()
            .expect("one observed receive trace remains installed");
        let tracee = resident.process().pid.clone();
        let mut deliveries = Vec::new();
        if deliveries.try_reserve_exact(holder.routes.len()).is_err() {
            resident
                .process_mut()
                .restore_selected_receive_trace_holder(holder);
            return Ok(false);
        }
        for index in 0..holder.routes.len() {
            let (tracer, flags) = match &holder.routes[index].destination {
                SelectedTraceDestination::Process(tracer) => {
                    (tracer.clone(), holder.routes[index].flags)
                }
                _ => unreachable!("every route was checked before source detachment"),
            };
            let delivery_route = match self.context.state.prepare_resident_delivery_route(&tracer) {
                Ok(Some(delivery_route)) => delivery_route,
                Ok(None) => continue,
                Err(()) => {
                    resident
                        .process_mut()
                        .restore_selected_receive_trace_holder(holder);
                    return Ok(false);
                }
            };
            let timestamp =
                dreamvm_trace::message::snapshot_timestamp(dreamvm_trace::flags::ts_type(flags));
            let message = holder
                .message_source
                .as_ref()
                .expect("a receive trace owns its copied message")
                .clone();
            match delivery_route.prepare_receive_trace(message, tracee.clone(), timestamp) {
                Ok(delivery) => deliveries.push(delivery),
                Err(failure) => {
                    drop(failure.into_recipe());
                    resident
                        .process_mut()
                        .restore_selected_receive_trace_holder(holder);
                    return Ok(false);
                }
            }
        }
        drop(holder);
        for delivery in deliveries {
            dreamvm_process::commit_prepared_resident_signal_delivery(&mut self.context, delivery)?;
        }
        Ok(true)
    }

    /// Advance and install one exact selected `trace_pattern` source.
    ///
    /// The first pass installs a one-role cohort session, then yields so the
    /// next inventory recounts its live roots. Every later pass refreshes and
    /// advances that same session. Only the completed immutable source enters
    /// the compiler; every terminal path clears the interpreter holder.
    pub(crate) fn install_running_selected_trace_pattern_source(
        &mut self,
        task: &mut crate::Task<crate::LatencyPolicy>,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        environment: &crate::Environment,
        request: dreamvm_interp::SelectedTracePatternSourceRequest,
    ) -> RunningResidentMaterialization<
        dreamvm_interp::SelectedTracePatternSourceRequest,
        dreamvm_interp::SelectedTracePatternSourceFailure,
    > {
        use crate::root_inventory::{
            RunningSelectedTracePatternDetachFailure as DetachFailure,
            RunningSelectedTracePatternDetachOutcome as DetachOutcome,
        };
        use dreamvm_interp::SelectedTracePatternSourceFailure as Failure;

        match task.interp.take_trace_pattern_source_build(&request) {
            Ok(Some(plan)) => {
                let atom_table = self.context.state.arc_atom_table();
                let built = dreamvm_gc::ProcessHeap::build_off_vm_owned_plan_recoverable(
                    self.context.state.term_domain_lease(),
                    Vec::new(),
                    plan,
                    |atom: erly_symbols::Atom| atom_table.intern(atom.as_str()),
                );
                task.interp.charge_reductions(1);
                return match built {
                    Ok((source, false)) => match task
                        .interp
                        .finish_trace_pattern_source_build(&request, source)
                    {
                        Ok(()) => RunningResidentMaterialization::Installed,
                        Err(failure) => RunningResidentMaterialization::Fatal(failure),
                    },
                    Err(dreamvm_gc::OffVmRecoverableOwnedTermBuildFailure::Retry {
                        owned,
                        plan,
                    }) if owned.is_empty() => {
                        match task
                            .interp
                            .restore_trace_pattern_source_build(&request, plan)
                        {
                            Ok(()) => RunningResidentMaterialization::Retry(request),
                            Err(failure) => RunningResidentMaterialization::Fatal(failure),
                        }
                    }
                    _ => RunningResidentMaterialization::Fatal(Failure::Detach),
                };
            }
            Ok(None) => {}
            Err(failure) => return RunningResidentMaterialization::Fatal(failure),
        }
        let module = match task.interp.selected_trace_pattern_pending_module(&request) {
            Ok(module) => module,
            Err(failure) => return RunningResidentMaterialization::Fatal(failure),
        };
        if let Some(module) = module {
            use crate::selected_tracer_callback::SelectedTracerAdmissionProgress as Progress;
            let admission = task
                .interp
                .selected_trace_pattern_admission(&request)
                .expect("module option retains exact parser");
            if admission.is_none() {
                let progress =
                    match crate::selected_tracer_callback::admit_selected_trace_transaction(
                        &environment.code_server,
                        &environment.bifs.bif_table,
                        &environment.bifs.process_bif_table,
                        self.services.identity_domain(),
                    ) {
                        Ok(progress) => progress,
                        Err(incident) => {
                            task.interp.retain_resident_code_mutation_retirement(
                                dreamvm_interp::ResidentCodeMutationRetirement::Incident(incident),
                            );
                            return RunningResidentMaterialization::Fatal(Failure::StaleRequest);
                        }
                    };
                match progress {
                    Progress::Busy(retry) => {
                        task.interp
                            .park_selected_trace_pattern_permission(&request, module, retry);
                        // Same-IP redispatch enters the existing permission wait,
                        // retaining all flags and State in the sole parser holder.
                        return RunningResidentMaterialization::Installed;
                    }
                    Progress::Rejected => {
                        return RunningResidentMaterialization::Fatal(Failure::StaleRequest);
                    }
                    Progress::Admitted(admission) => {
                        task.interp
                            .install_selected_trace_pattern_admission(&request, admission);
                    }
                }
            }
            let admission = task
                .interp
                .selected_trace_pattern_admission(&request)
                .expect("qualified parser")
                .expect("admitted code permission");
            match admission.qualify_old_module(&module) {
                Ok(Some(qualified)) => {
                    task.interp
                        .install_selected_trace_pattern_admission(&request, qualified);
                    task.interp
                        .finish_selected_trace_pattern_module(&request, true);
                }
                Ok(None) => task
                    .interp
                    .finish_selected_trace_pattern_module(&request, false),
                Err(_) => return RunningResidentMaterialization::Fatal(Failure::StaleRequest),
            }
            return RunningResidentMaterialization::Installed;
        }
        let Some(vm) = self.vm_registries else {
            return RunningResidentMaterialization::Fatal(Failure::StaleRequest);
        };
        let backtrace_depth = vm.spawn_defaults.get().backtrace_depth;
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
                inventory.advance_selected_trace_pattern_detach(
                    heap_scope,
                    term_lease,
                    &request,
                    backtrace_depth,
                )
            },
        );
        let abort = |task: &mut crate::Task<crate::LatencyPolicy>, failure| {
            let failure = task
                .interp
                .abort_selected_trace_pattern_source(&request)
                .err()
                .unwrap_or(failure);
            RunningResidentMaterialization::Fatal(failure)
        };
        match progress {
            Ok(Ok(DetachOutcome::Retry { work_charged })) => {
                task.interp
                    .charge_reductions(u32::try_from(work_charged).unwrap_or(u32::MAX));
                RunningResidentMaterialization::Retry(request)
            }
            Ok(Ok(DetachOutcome::SourceReady { work_charged })) => {
                task.interp
                    .charge_reductions(u32::try_from(work_charged).unwrap_or(u32::MAX));
                RunningResidentMaterialization::Installed
            }
            Ok(Err(DetachFailure::Request(failure))) => abort(task, failure),
            Ok(Err(DetachFailure::Source {
                failure,
                work_charged,
                retry_safe,
            })) => {
                task.interp
                    .charge_reductions(u32::try_from(work_charged).unwrap_or(u32::MAX));
                if retry_safe {
                    RunningResidentMaterialization::Retry(request)
                } else {
                    let _ = failure;
                    abort(task, Failure::Detach)
                }
            }
            Err(_) => RunningResidentMaterialization::Retry(request),
        }
    }

    /// Publish one selected call event before retrying the call instruction.
    ///
    /// The interpreter retains only a rootless destination recipe. A route or
    /// batch-capacity refusal restores that exact recipe and request, while a
    /// committed or dead-tracer outcome acknowledges the same-IP boundary.
    pub(crate) fn publish_running_selected_call_trace(
        &mut self,
        task: &mut crate::Task<crate::LatencyPolicy>,
        port_table: &mut dreamvm_port::PortTable,
        mut pending: crate::task::PendingResidentCallTrace,
    ) -> RunningResidentMaterialization<
        crate::task::PendingResidentCallTrace,
        dreamvm_interp::SelectedCallTraceEmissionFailure,
    > {
        use dreamvm_interp::SelectedCallTraceEmissionFailure as Failure;
        use dreamvm_trace::registry::SelectedTraceDestination;

        if let Some(mut routed) = pending.routed_port.take() {
            if !routed.advance(port_table) {
                pending.routed_port = Some(routed);
                return RunningResidentMaterialization::Retry(pending);
            }
            return match task
                .interp
                .complete_selected_call_trace_emission(pending.request)
            {
                Ok(()) => RunningResidentMaterialization::Installed,
                Err(failure) => RunningResidentMaterialization::Fatal(failure),
            };
        }
        let current_provider_generation = match self.vm_registries {
            Some(vm) => dreamvm_bif_erlang::trace::selected_trace_pattern_generation(vm),
            None => {
                assert!(task.pending_resident_materialization.is_none());
                task.pending_resident_materialization.set(Some(
                    crate::task::PendingResidentMaterialization::CallTrace(pending),
                ));
                return RunningResidentMaterialization::Fatal(Failure::ProgramGeneration);
            }
        };
        if pending.request.is_meta_probe() && pending.custom.is_none() {
            let destination = match task
                .interp
                .selected_meta_trace_probe_destination(&pending.request)
            {
                Ok(destination) => destination,
                Err(failure) => return RunningResidentMaterialization::Fatal(failure),
            };
            if !matches!(destination, SelectedTraceDestination::Module { module, .. } if module.as_str() != "erl_tracer")
            {
                let vm = self.vm_registries.expect("qualified call trace VM");
                let current =
                    pending
                        .request
                        .meta_removal()
                        .is_some_and(|(session, key, revision)| {
                            dreamvm_bif_erlang::trace::selected_meta_pattern_is_current(
                                vm, session, key, revision,
                            )
                        });
                // OTP's builtin status distinguishes a dead endpoint from a
                // live self tracer: only the former removes the breakpoint.
                let endpoint = match destination {
                    SelectedTraceDestination::Process(pid) => (Some(pid.clone()), None),
                    SelectedTraceDestination::Port(port) => (None, Some(port.clone())),
                    SelectedTraceDestination::Module { state, .. } => {
                        state.trace_state_endpoint().unwrap_or_default()
                    }
                };
                let alive = if !current {
                    false
                } else if let (Some(pid), None) = &endpoint {
                    if pid
                        .local_parts(self.context.state.identity_domain())
                        .is_none()
                    {
                        false
                    } else {
                        match self.context.state.prepare_resident_delivery_route(pid) {
                            Ok(route) => route.is_some(),
                            Err(()) => return RunningResidentMaterialization::Retry(pending),
                        }
                    }
                } else if let (None, Some(port)) = &endpoint {
                    match port_table.is_port_open(port) {
                        Ok(alive) => alive,
                        Err(_) => {
                            return RunningResidentMaterialization::Fatal(Failure::Publication);
                        }
                    }
                } else {
                    false
                };
                let (_, recipe, _) = match task.interp.take_selected_call_trace_emission(
                    &pending.request,
                    current_provider_generation,
                ) {
                    Ok(parts) => parts,
                    Err(failure) => return RunningResidentMaterialization::Fatal(failure),
                };
                // A probe recipe has no argument/source roles. The canonical
                // route snapshot pins any tracer State through removal.
                drop(recipe);
                if current
                    && !alive
                    && let Some((session, key, revision)) = pending.request.meta_removal()
                    && let Some((generation, retired)) =
                        dreamvm_bif_erlang::trace::remove_selected_meta_pattern_if_generation(
                            vm, revision, session, key,
                        )
                {
                    task.interp.finish_selected_meta_trace_removal(
                        &pending.request,
                        generation,
                        retired,
                    );
                }
                let self_tracer = endpoint.0.as_ref().is_some_and(|pid| *pid == task.pid);
                return if current && alive && !self_tracer {
                    match task
                        .interp
                        .accept_selected_builtin_meta_trace_probe(&pending.request)
                    {
                        Ok(()) => RunningResidentMaterialization::Installed,
                        Err(failure) => RunningResidentMaterialization::Fatal(failure),
                    }
                } else {
                    match task
                        .interp
                        .complete_selected_call_trace_emission(pending.request)
                    {
                        Ok(()) => RunningResidentMaterialization::Installed,
                        Err(failure) => RunningResidentMaterialization::Fatal(failure),
                    }
                };
            }
        }
        if let Some(custom) = &pending.custom {
            if matches!(
                custom,
                crate::task::PendingResidentCustomCallTrace::Completed
            ) {
                if pending.request.is_meta_probe()
                    && task
                        .interp
                        .selected_meta_trace_probe_is_accepted(&pending.request)
                {
                    return RunningResidentMaterialization::Installed;
                }
                return match task
                    .interp
                    .complete_selected_call_trace_emission(pending.request)
                {
                    Ok(()) => RunningResidentMaterialization::Installed,
                    Err(failure) => RunningResidentMaterialization::Fatal(failure),
                };
            }
            // Only the existing post-lease handoff may run this callback owner.
            return RunningResidentMaterialization::Retry(pending);
        }
        if pending.port.is_none() {
            let (destination, mut recipe, flags) = match task
                .interp
                .take_selected_call_trace_emission(&pending.request, current_provider_generation)
            {
                Ok(parts) => parts,
                Err(failure) => return RunningResidentMaterialization::Fatal(failure),
            };
            if let SelectedTraceDestination::Module { module, state } = &destination
                && module.as_str() != "erl_tracer"
            {
                let owner = if pending.request.is_meta_probe() {
                    None
                } else {
                    task.interp
                        .take_selected_meta_trace_callback(&pending.request)
                        .expect("withdrawn call recipe retains the exact callback handoff")
                };
                pending.custom = Some(if let Some(owner) = owner {
                    let scheduler_id = self
                        .tracer_scheduler_id
                        .expect("selected custom call retains its runtime context");
                    crate::task::PendingResidentCustomCallTrace::MetaEmission(
                        crate::task::PendingResidentMetaCallEmission::new(
                            owner,
                            state.clone(),
                            recipe.into_selected_port_parts(),
                            flags,
                            scheduler_id,
                        ),
                    )
                } else {
                    crate::task::PendingResidentCustomCallTrace::Recipe {
                        module: module.clone(),
                        state: state.clone(),
                        parts: recipe.into_selected_port_parts(),
                        flags,
                    }
                });
                pending.provider_generation = Some(current_provider_generation);
                return RunningResidentMaterialization::Retry(pending);
            }
            let destination = match selected_builtin_tracer_destination(
                &destination,
                Some(&task.pid),
                Some(port_table),
            ) {
                Ok(Some(destination)) => destination,
                Ok(None) => {
                    drop(recipe);
                    return match task
                        .interp
                        .complete_selected_call_trace_emission(pending.request)
                    {
                        Ok(()) => RunningResidentMaterialization::Installed,
                        Err(failure) => RunningResidentMaterialization::Fatal(failure),
                    };
                }
                Err(()) => {
                    drop(recipe);
                    let failure = task
                        .interp
                        .abort_selected_call_trace_emission(&pending.request)
                        .err()
                        .unwrap_or(Failure::Publication);
                    return RunningResidentMaterialization::Fatal(failure);
                }
            };
            match destination {
                SelectedTraceDestination::Process(tracer) => {
                    let route = match self.context.state.prepare_resident_delivery_route(&tracer) {
                        Ok(Some(route)) => route,
                        Ok(None) => {
                            drop(recipe);
                            return match task
                                .interp
                                .complete_selected_call_trace_emission(pending.request)
                            {
                                Ok(()) => RunningResidentMaterialization::Installed,
                                Err(failure) => RunningResidentMaterialization::Fatal(failure),
                            };
                        }
                        Err(()) => {
                            return match task.interp.restore_selected_call_trace_emission(
                                &pending.request,
                                SelectedTraceDestination::Process(tracer),
                                recipe,
                                flags,
                            ) {
                                Ok(()) => RunningResidentMaterialization::Retry(pending),
                                Err((failure, recipe)) => {
                                    drop(recipe);
                                    RunningResidentMaterialization::Fatal(failure)
                                }
                            };
                        }
                    };
                    recipe.select_timestamp(dreamvm_trace::message::snapshot_timestamp(
                        dreamvm_trace::flags::ts_type(flags),
                    ));
                    let delivery = match route.prepare_call_trace(recipe) {
                        Ok(delivery) => delivery,
                        Err(failure) => {
                            return match task.interp.restore_selected_call_trace_emission(
                                &pending.request,
                                SelectedTraceDestination::Process(tracer),
                                failure.into_recipe(),
                                flags,
                            ) {
                                Ok(()) => RunningResidentMaterialization::Retry(pending),
                                Err((failure, recipe)) => {
                                    drop(recipe);
                                    RunningResidentMaterialization::Fatal(failure)
                                }
                            };
                        }
                    };
                    if let Err(incident) = dreamvm_process::commit_prepared_resident_signal_delivery(
                        &mut self.context,
                        delivery,
                    ) {
                        crate::host_attachment::retire_panic_contained(incident);
                        let failure = task
                            .interp
                            .abort_selected_call_trace_emission(&pending.request)
                            .err()
                            .unwrap_or(Failure::Publication);
                        return RunningResidentMaterialization::Fatal(failure);
                    }
                    return match task
                        .interp
                        .complete_selected_call_trace_emission(pending.request)
                    {
                        Ok(()) => RunningResidentMaterialization::Installed,
                        Err(failure) => RunningResidentMaterialization::Fatal(failure),
                    };
                }
                SelectedTraceDestination::Port(port) => {
                    pending.port = Some(crate::task::PendingSelectedPortTrace::new(
                        port,
                        recipe.into_selected_port_parts(),
                    ));
                    pending.provider_generation = Some(current_provider_generation);
                }
                SelectedTraceDestination::Module { .. } => unreachable!("built-in tracer resolved"),
            }
        }
        let port_event = pending
            .port
            .as_mut()
            .expect("one port route owns its event");
        match port_event.advance(4_096) {
            crate::task::SelectedPortTraceAdvance::Pending { work_charged, .. } => {
                task.interp
                    .charge_reductions(u32::try_from(work_charged).unwrap_or(u32::MAX));
                return RunningResidentMaterialization::Retry(pending);
            }
            crate::task::SelectedPortTraceAdvance::Ready { work_charged } => {
                task.interp
                    .charge_reductions(u32::try_from(work_charged).unwrap_or(u32::MAX));
            }
            crate::task::SelectedPortTraceAdvance::Fatal {
                error,
                work_charged,
            } => {
                task.interp
                    .charge_reductions(u32::try_from(work_charged).unwrap_or(u32::MAX));
                drop(error);
                drop(pending.port.take());
                let failure = task
                    .interp
                    .abort_selected_call_trace_emission(&pending.request)
                    .err()
                    .unwrap_or(Failure::Publication);
                return RunningResidentMaterialization::Fatal(failure);
            }
        }
        let port_event = pending
            .port
            .as_mut()
            .expect("one port route owns its event");
        if port_table
            .selected_port_home(&port_event.port)
            .ok()
            .flatten()
            .is_some_and(|home| home != port_table.original_home())
        {
            let event = pending.port.take().expect("same original event");
            match prepare_routed_port_trace(port_table, self.host_op_router, event) {
                Ok(mut routed) => {
                    if routed.advance(port_table) {
                        return match task
                            .interp
                            .complete_selected_call_trace_emission(pending.request)
                        {
                            Ok(()) => RunningResidentMaterialization::Installed,
                            Err(failure) => RunningResidentMaterialization::Fatal(failure),
                        };
                    }
                    pending.routed_port = Some(routed);
                }
                Err(event) => pending.port = Some(event),
            }
            return RunningResidentMaterialization::Retry(pending);
        }
        let port_event = pending.port.as_mut().expect("same original local event");
        let bytes = port_event
            .ready
            .take()
            .expect("ready event has complete ETF bytes");
        let mut prepared =
            match prepare_single_selected_trace_port(port_table, &port_event.port, bytes) {
                Ok(prepared) => prepared,
                Err((dreamvm_port::SelectedTracePortBatchError::Storage, bytes)) => {
                    port_event.ready = Some(bytes);
                    return RunningResidentMaterialization::Retry(pending);
                }
                Err((_error, bytes)) => {
                    drop(bytes);
                    drop(pending.port.take());
                    let failure = task
                        .interp
                        .abort_selected_call_trace_emission(&pending.request)
                        .err()
                        .unwrap_or(Failure::Publication);
                    return RunningResidentMaterialization::Fatal(failure);
                }
            };
        if dreamvm_bif_erlang::trace::selected_trace_pattern_generation(
            self.vm_registries
                .expect("one selected route has VM authority"),
        ) != current_provider_generation
        {
            drop(prepared);
            drop(pending.port.take());
            let failure = task
                .interp
                .abort_selected_call_trace_emission(&pending.request)
                .err()
                .unwrap_or(Failure::ProgramGeneration);
            return RunningResidentMaterialization::Fatal(failure);
        }
        let clock = complete_unpublished_call_port_clock(
            &mut pending.port.as_mut().expect("original local event").parts,
        );
        let delivered = match clock {
            Some((original_length, suffix, length)) => {
                match prepared.complete_next_trace_suffix(original_length, &suffix[..length]) {
                    Ok(()) => prepared
                        .commit_next(port_table)
                        .expect("one call Port route owns one admitted ETF frame"),
                    Err(outcome) => {
                        if let Err(incident) = outcome.retire() {
                            crate::host_attachment::retire_panic_contained(incident);
                        }
                        false
                    }
                }
            }
            None => prepared
                .commit_next(port_table)
                .expect("one call Port route owns one admitted ETF frame"),
        };
        if let Some(event) = pending.port.take() {
            let retirement = if delivered {
                event.finish_after_port_commit()
            } else {
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(event)))
            };
            if let Err(incident) = retirement {
                crate::host_attachment::retire_panic_contained(incident);
            }
        }
        match task
            .interp
            .complete_selected_call_trace_emission(pending.request)
        {
            Ok(()) => RunningResidentMaterialization::Installed,
            Err(failure) => RunningResidentMaterialization::Fatal(failure),
        }
    }

    /// Build one synthetic Args list in the existing process owner.
    fn prepare_running_selected_call_trace_source(
        &mut self,
        task: &mut crate::Task<crate::LatencyPolicy>,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        request: &dreamvm_interp::SelectedCallTraceSourceRequest,
    ) -> Result<bool, dreamvm_interp::SelectedCallTraceEmissionFailure> {
        use dreamvm_gc::ProcessRegionTermBuildPreparationFailure as PreparationFailure;
        use dreamvm_term::PreparedTermBuildPlan;
        let Some(arity) = task
            .interp
            .selected_call_trace_source_build_arity(request)?
        else {
            return Ok(true);
        };
        // OTP copy.c copies a match context's unconsumed bits into an ordinary
        // bitstring before exposing call arguments to either PAM or the tracer.
        // Capture only immutable backing/cursor facts; the original X roots
        // remain in the same complete build inventory.
        let mut tails = Vec::new();
        if tails.try_reserve_exact(arity).is_err() {
            return Ok(false);
        }
        for index in 0..arity {
            let word = task
                .interp
                .selected_call_trace_source_argument_word(request, index)?;
            let tail =
                heap_scope.with_term_ref(word, |argument| argument.prepare_match_context_source());
            match tail {
                Ok(Ok(tail)) => tails.push(tail),
                Ok(Err(dreamvm_term::RegionSetTermProjectionRejection::Allocation)) => {
                    return Ok(false);
                }
                _ => return Err(dreamvm_interp::SelectedCallTraceEmissionFailure::Publication),
            }
        }
        let plan = match PreparedTermBuildPlan::build(arity, |builder, roots| {
            let mut tail = builder.nil()?;
            for index in (0..roots.len()).rev() {
                let root = roots
                    .get(index)
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                let argument = if let Some(source) = &tails[index] {
                    builder.binary_match_tail_from_root(root, source)?
                } else {
                    builder.existing(root)?
                };
                tail = builder.cons(argument, tail)?;
            }
            builder.select_result(tail)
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
            Err(_) => return Err(dreamvm_interp::SelectedCallTraceEmissionFailure::StaleRequest),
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
                        | PreparationFailure::RootScratchAllocationFailure,
                    ) => return Ok(None),
                    Err(PreparationFailure::TermDomain(_)) => {
                        return Err(dreamvm_interp::SelectedCallTraceEmissionFailure::Publication);
                    }
                };
                let retained_zero_roots = retained_zero_roots
                    .ok_or(dreamvm_interp::SelectedCallTraceEmissionFailure::Publication)?;
                let commit = match prepared.build() {
                    Ok(commit) => commit,
                    Err(_) => return Ok(None),
                };
                let (built, _objects, _words, retirement_incident) = commit.into_parts();
                drop(retained_zero_roots);
                if retirement_incident {
                    return Err(dreamvm_interp::SelectedCallTraceEmissionFailure::Publication);
                }
                Ok(Some(built))
            },
        );
        let built = match built {
            Ok(Ok(Some(built))) => built,
            Ok(Ok(None)) | Err(_) => return Ok(false),
            Ok(Err(failure)) => return Err(failure),
        };
        task.interp
            .install_selected_call_trace_source_list(request, built)?;
        Ok(true)
    }

    fn settle_running_selected_call_trace_primitive(
        &mut self,
        task: &mut crate::Task<crate::LatencyPolicy>,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        request: &dreamvm_interp::SelectedCallTraceSourceRequest,
    ) -> Result<Option<bool>, dreamvm_interp::SelectedCallTraceEmissionFailure> {
        use dreamvm_interp::{
            ResidentStatelessBifInvocation as Invocation,
            ResidentStatelessBifStagedTerminal as Terminal,
            SelectedCallTraceEmissionFailure as Failure,
        };
        if let Some(source) = task.interp.selected_call_trace_primitive_operand(request)? {
            let built = self
                .build_running_owned_value(task, heap_scope, source)
                .map_err(|_| Failure::Publication)?;
            if built.retirement_incident {
                return Err(Failure::Publication);
            }
            task.interp
                .install_selected_call_trace_primitive_operand(request, built.built)?;
            task.interp.charge_reductions(1);
            return Ok(Some(false));
        }
        if let Some(prior) = task
            .interp
            .take_selected_call_trace_scalar_result(request)?
        {
            let result =
                match prior {
                    dreamvm_interp::SelectedCallTraceScalarResult::TraceControlWord(prior) => {
                        dreamvm_term::OwnedTerm::portable_small(i64::from(prior))
                            .map_err(|_| Failure::Publication)?
                    }
                    dreamvm_interp::SelectedCallTraceScalarResult::Boolean(value) => {
                        dreamvm_term::OwnedTerm::portable_atom(erly_symbols::Atom::known(
                            if value { "true" } else { "false" },
                        ))
                    }
                };
            task.interp
                .finish_selected_call_trace_primitive_owned(request, Ok(result))?;
            return Ok(None);
        }
        let opcode = task.interp.selected_call_trace_primitive_opcode(request)?;
        if opcode == dreamvm_ets::SelectedTraceCallOpcode::Silent {
            let value = task
                .interp
                .selected_call_trace_silent_value(request, heap_scope)?;
            let Some(value) = value else {
                task.interp.begin_selected_call_trace_special(request)?;
                task.interp.publish_selected_call_trace_scalar_result(
                    request,
                    dreamvm_interp::SelectedCallTraceScalarResult::Boolean(true),
                )?;
                return Ok(Some(false));
            };
            let (session_id, expected_generation) =
                task.interp.selected_call_trace_action_session(request)?;
            let vm = self.vm_registries.ok_or(Failure::ProgramGeneration)?;
            let pid = task.interp.pid.clone();
            use dreamvm_bif_erlang::trace::SelectedSilentTraceFailure as SilentFailure;
            let applied = dreamvm_bif_erlang::trace::apply_selected_silent(
                vm,
                session_id,
                expected_generation,
                &pid,
                value,
                |aggregate| -> Result<(), Failure> {
                    task.interp.begin_selected_call_trace_special(request)?;
                    if let Some(aggregate) = aggregate {
                        let applied = self.with_resident_ops(heap_scope, |ops| {
                            ops.with_selected_tracee_aggregate(&pid, aggregate, || {
                                task.interp
                                    .publish_selected_call_trace_scalar_result(
                                        request,
                                        dreamvm_interp::SelectedCallTraceScalarResult::Boolean(
                                            true,
                                        ),
                                    )
                                    .expect(
                                        "admitted trace action installs only its scalar terminal",
                                    );
                            })
                        });
                        if applied.is_none() {
                            return Err(Failure::Publication);
                        }
                    } else {
                        task.interp.publish_selected_call_trace_scalar_result(
                            request,
                            dreamvm_interp::SelectedCallTraceScalarResult::Boolean(true),
                        )?;
                    }
                    Ok(())
                },
            );
            match applied {
                Ok(((), Some(aggregate))) => {
                    task.interp.refresh_selected_current_trace_flags(aggregate);
                    task.interp.charge_reductions(1);
                }
                Ok(((), None)) => {}
                Err(SilentFailure::Storage) => return Ok(Some(true)),
                Err(SilentFailure::Generation) => return Err(Failure::ProgramGeneration),
                Err(SilentFailure::Publication) => return Err(Failure::Publication),
                Err(SilentFailure::Caller(failure)) => return Err(failure),
            }
            return Ok(Some(false));
        }
        if matches!(
            opcode,
            dreamvm_ets::SelectedTraceCallOpcode::GetTraceControlWord
                | dreamvm_ets::SelectedTraceCallOpcode::SetTraceControlWord
        ) {
            let vm = self.vm_registries.ok_or(Failure::ProgramGeneration)?;
            let value = if opcode == dreamvm_ets::SelectedTraceCallOpcode::SetTraceControlWord {
                let Some(value) = task
                    .interp
                    .selected_call_trace_control_word_value(request, heap_scope)?
                else {
                    task.interp.begin_selected_call_trace_special(request)?;
                    task.interp
                        .finish_selected_call_trace_primitive_owned(request, Err(()))?;
                    return Ok(None);
                };
                Some(value)
            } else {
                None
            };
            task.interp.begin_selected_call_trace_special(request)?;
            if let Some(value) = value {
                vm.system_flags.commit_trace_control_word_after(
                    value,
                    Ok::<_, Failure>,
                    |prior| {
                        task.interp
                            .publish_selected_call_trace_control_word_result(request, prior)
                    },
                )?;
            } else {
                task.interp
                    .publish_selected_call_trace_control_word_result(
                        request,
                        vm.system_flags.trace_control_word(),
                    )?;
            }
            task.interp.charge_reductions(1);
            return Ok(Some(false));
        }
        if opcode == dreamvm_ets::SelectedTraceCallOpcode::IsSequentialTrace {
            let active = self.process().has_selected_seq_trace_token();
            task.interp.begin_selected_call_trace_special(request)?;
            task.interp.finish_selected_call_trace_primitive_owned(
                request,
                Ok(dreamvm_term::OwnedTerm::portable_atom(
                    erly_symbols::Atom::known(if active { "true" } else { "false" }),
                )),
            )?;
            task.interp.charge_reductions(1);
            return Ok(None);
        }
        if matches!(
            opcode,
            dreamvm_ets::SelectedTraceCallOpcode::SetSequentialTraceToken
                | dreamvm_ets::SelectedTraceCallOpcode::GetSequentialTraceToken
        ) {
            use dreamvm_process::process_bif::SelectedSeqTraceOperation as Operation;
            let operation =
                if opcode == dreamvm_ets::SelectedTraceCallOpcode::GetSequentialTraceToken {
                    Operation::Snapshot
                } else {
                    match task
                        .interp
                        .selected_call_trace_seq_trace_operation(request, heap_scope)?
                    {
                        Ok(operation) => operation,
                        Err(
                            dreamvm_bif_traits::ExceptionSpec::SystemLimit
                            | dreamvm_bif_traits::ExceptionSpec::RustPanic,
                        ) => return Err(Failure::Publication),
                        Err(_) => {
                            task.interp.begin_selected_call_trace_special(request)?;
                            task.interp
                                .finish_selected_call_trace_primitive_owned(request, Err(()))?;
                            return Ok(None);
                        }
                    }
                };
            let snapshot = self
                .process()
                .selected_seq_trace_snapshot(heap_scope)
                .map_err(|_| Failure::Publication)?
                .map_err(|_| Failure::Publication)?;
            let replacement = if matches!(
                operation,
                Operation::SetFlag(..) | Operation::SetLabel { .. } | Operation::SetSerial { .. }
            ) {
                Some(match snapshot.as_ref() {
                    Some((_, metadata)) => metadata.clone(),
                    None => self
                        .process_mut()
                        .prepare_selected_seq_trace_default()
                        .map_err(|_| Failure::Publication)?,
                })
            } else {
                None
            };
            task.interp.begin_selected_call_trace_special(request)?;
            self.settle_running_selected_seq_trace_token(
                task,
                heap_scope,
                SelectedSeqTraceDestination::CallTrace(request),
                operation,
                snapshot,
                replacement,
            )
            .map_err(|_| Failure::Publication)?;
            task.interp.charge_reductions(1);
            return Ok(None);
        }
        use dreamvm_bif_erlang::trace::SelectedMatchTraceAction as TraceAction;
        use dreamvm_ets::SelectedTraceCallOpcode as TraceOpcode;
        let action = match opcode {
            TraceOpcode::EnableTrace => Some(TraceAction::Enable),
            TraceOpcode::EnableTraceFor => Some(TraceAction::EnableFor),
            TraceOpcode::DisableTrace => Some(TraceAction::Disable),
            TraceOpcode::DisableTraceFor => Some(TraceAction::DisableFor),
            TraceOpcode::Trace => Some(TraceAction::Trace),
            TraceOpcode::TraceFor => Some(TraceAction::TraceFor),
            _ => None,
        };
        if let Some(action) = action {
            let vm = self.vm_registries.ok_or(Failure::ProgramGeneration)?;
            let start = task
                .interp
                .selected_call_trace_action_start(request, heap_scope, vm, action)?;
            match start {
                Ok(start) => task
                    .interp
                    .install_selected_call_trace_primitive_yielding(request, start)?,
                Err(
                    dreamvm_bif_traits::ExceptionSpec::SystemLimit
                    | dreamvm_bif_traits::ExceptionSpec::RustPanic,
                ) => return Err(Failure::Publication),
                Err(_) => {
                    task.interp.begin_selected_call_trace_special(request)?;
                    task.interp
                        .finish_selected_call_trace_primitive_owned(request, Err(()))?;
                }
            }
            return Ok(None);
        }
        let invocation = match task
            .interp
            .take_selected_call_trace_primitive_plan(request)?
        {
            Some(plan) => Invocation::Synchronous {
                terminal: Terminal::ReturnBuild {
                    arguments: dreamvm_interp::ResidentBuildArgumentSelection::Explicit(Box::new(
                        [],
                    )),
                    pins: Box::new([]),
                    plan,
                },
                retained_pins: Vec::new(),
            },
            None => {
                let table = task
                    .interp
                    .bif_table
                    .clone()
                    .ok_or(Failure::ProgramGeneration)?;
                let Some(invocation) = task
                    .interp
                    .invoke_selected_call_trace_primitive(request, heap_scope, &table)?
                else {
                    return Err(Failure::Publication);
                };
                invocation
            }
        };
        let (terminal, mut retained_pins) = match invocation {
            Invocation::Synchronous {
                terminal,
                retained_pins,
            } => (terminal, retained_pins),
            Invocation::Yielding(start) => {
                task.interp
                    .install_selected_call_trace_primitive_yielding(request, start)?;
                return Ok(None);
            }
            _ => return Err(Failure::Publication),
        };
        match terminal {
            Terminal::Exception {
                spec: dreamvm_bif_traits::ExceptionSpec::SystemLimit,
                ..
            } => return Err(Failure::Publication),
            // This primitive invokes a fresh callback, never the dispatcher
            // lender that prepares an inline arithmetic tail miss.
            Terminal::ReturnPreparedBuild(_) => return Err(Failure::Publication),
            Terminal::GuardFailed | Terminal::Exception { .. } | Terminal::UserRaise { .. } => {
                task.interp
                    .finish_selected_call_trace_primitive_owned(request, Err(()))?;
            }
            Terminal::ReturnArgument(index) => {
                let source = task
                    .interp
                    .selected_call_trace_primitive_argument_source(request, index)?;
                task.interp
                    .finish_selected_call_trace_primitive_owned(request, Ok(source))?;
            }
            Terminal::ReturnAtom(atom) => {
                task.interp.finish_selected_call_trace_primitive_owned(
                    request,
                    Ok(dreamvm_term::OwnedTerm::portable_atom(atom)),
                )?;
            }
            Terminal::ReturnSmall(value) => {
                let value = dreamvm_term::OwnedTerm::portable_small(value)
                    .map_err(|_| Failure::Publication)?;
                task.interp
                    .finish_selected_call_trace_primitive_owned(request, Ok(value))?;
            }
            Terminal::ReturnNil => {
                task.interp.finish_selected_call_trace_primitive_owned(
                    request,
                    Ok(dreamvm_term::OwnedTerm::portable_nil()),
                )?;
            }
            Terminal::ReturnTerm(pin) => {
                let plan = PreparedTermBuildPlan::build(1, |builder, roots| {
                    let value = builder.existing(
                        roots
                            .first()
                            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                    )?;
                    builder.select_result(value)
                })
                .map_err(|_| Failure::Publication)?;
                let mut pins = Vec::new();
                pins.try_reserve_exact(1)
                    .map_err(|_| Failure::Publication)?;
                pins.push(pin);
                let built = self
                    .build_running_resident_stateless_term(task, heap_scope, plan, pins)
                    .map_err(|_| Failure::Publication)?;
                if built.retirement_incident {
                    return Err(Failure::Publication);
                }
                task.interp.install_selected_call_trace_primitive_result(
                    request,
                    built.built,
                    heap_scope.nil(),
                )?;
            }
            Terminal::ReturnBuild {
                arguments,
                pins,
                plan,
            } => {
                if arguments.is_empty() && pins.is_empty() {
                    match self.build_running_resident_once_rootless_term(task, heap_scope, plan) {
                        RunningResidentOnceBuild::Built {
                            built,
                            retirement_incident,
                        } => {
                            if retirement_incident {
                                return Err(Failure::Publication);
                            }
                            task.interp.install_selected_call_trace_primitive_result(
                                request,
                                built,
                                heap_scope.nil(),
                            )?;
                        }
                        RunningResidentOnceBuild::Retry(plan) => {
                            task.interp
                                .restore_selected_call_trace_primitive_plan(request, plan)?;
                            return Ok(Some(true));
                        }
                        RunningResidentOnceBuild::Fatal(_) => return Err(Failure::Publication),
                    }
                } else {
                    let mut selected = Vec::new();
                    selected
                        .try_reserve_exact(
                            arguments
                                .len()
                                .checked_add(pins.len())
                                .ok_or(Failure::Publication)?,
                        )
                        .map_err(|_| Failure::Publication)?;
                    for index in arguments.iter() {
                        selected.push(task.interp.pin_selected_call_trace_primitive_operand(
                            request, heap_scope, index,
                        )?);
                    }
                    for index in pins {
                        selected.push(
                            retained_pins
                                .get_mut(index)
                                .and_then(Option::take)
                                .ok_or(Failure::Publication)?,
                        );
                    }
                    let built = self
                        .build_running_resident_stateless_term(task, heap_scope, plan, selected)
                        .map_err(|_| Failure::Publication)?;
                    if built.retirement_incident {
                        return Err(Failure::Publication);
                    }
                    task.interp.install_selected_call_trace_primitive_result(
                        request,
                        built.built,
                        heap_scope.nil(),
                    )?;
                }
            }
        }
        Ok(None)
    }

    fn settle_running_selected_match_spec_terminal(
        &mut self,
        task: &mut crate::Task<crate::LatencyPolicy>,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        request: &dreamvm_interp::SelectedMatchSpecSourceRequest,
    ) -> Result<Option<bool>, dreamvm_interp::SelectedMatchSpecSourceFailure> {
        use dreamvm_interp::{
            ResidentStatelessBifFailure as BuildFailure, SelectedMatchSpecSourceFailure as Failure,
            SelectedMatchSpecTerminalBuildKind as Kind,
        };
        if let Some(source) = task.interp.selected_match_spec_diagnostic_source(request)? {
            let source = match source.publish_owned(self.context.state.term_domain_lease()) {
                Ok(source) => source,
                Err(dreamvm_term::OwnedTermNodePublicationRejection::Storage) => {
                    return Ok(Some(true));
                }
                Err(_) => return Err(Failure::SourceProjection),
            };
            let built = match self.build_running_owned_value(task, heap_scope, source) {
                Ok(built) => built,
                Err(BuildFailure::HolderAllocation | BuildFailure::RootInventory) => {
                    return Ok(Some(true));
                }
                Err(_) => return Err(Failure::SourceProjection),
            };
            if built.retirement_incident {
                return Err(Failure::SourceProjection);
            }
            task.interp.install_selected_match_spec_diagnostic_source(
                request,
                built.built,
                heap_scope.nil(),
            )?;
            task.interp.charge_reductions(1);
            return Ok(None);
        }
        let Some(build) = task
            .interp
            .take_selected_match_spec_terminal_build(request)?
        else {
            return Err(Failure::StaleRequest);
        };
        let kind = build.kind;
        if kind == Kind::Final {
            let mut owned = Some(build.owned);
            let mut plan = Some(build.plan);
            let result =
                self.build_running_retained_owned_plan(task, heap_scope, &mut owned, &mut plan);
            let built = match result {
                Ok(built) => built,
                Err(failure) => {
                    let owned = owned.ok_or(Failure::SourceProjection)?;
                    let plan = plan.ok_or(Failure::SourceProjection)?;
                    task.interp.restore_selected_match_spec_terminal_build(
                        request,
                        dreamvm_interp::SelectedMatchSpecTerminalBuild { kind, owned, plan },
                    )?;
                    return if matches!(
                        failure,
                        BuildFailure::HolderAllocation | BuildFailure::RootInventory
                    ) {
                        Ok(Some(true))
                    } else {
                        Err(Failure::SourceProjection)
                    };
                }
            };
            if built.retirement_incident {
                return Err(Failure::SourceProjection);
            }
            task.interp
                .install_selected_match_spec_final_result(request, built.built)?;
            task.interp.charge_reductions(1);
            return Ok(None);
        }
        let atom_table = self.context.state.arc_atom_table();
        let result = dreamvm_gc::ProcessHeap::build_off_vm_owned_plan_recoverable(
            self.context.state.term_domain_lease(),
            build.owned,
            build.plan,
            |atom: erly_symbols::Atom| atom_table.intern(atom.as_str()),
        );
        task.interp.charge_reductions(1);
        match result {
            Ok((source, false)) => {
                task.interp
                    .finish_selected_match_spec_terminal_owned(request, kind, source)?;
                Ok(None)
            }
            Ok((_, true)) => Err(Failure::SourceProjection),
            Err(dreamvm_gc::OffVmRecoverableOwnedTermBuildFailure::Retry { owned, plan }) => {
                task.interp.restore_selected_match_spec_terminal_build(
                    request,
                    dreamvm_interp::SelectedMatchSpecTerminalBuild { kind, owned, plan },
                )?;
                Ok(Some(true))
            }
            Err(dreamvm_gc::OffVmRecoverableOwnedTermBuildFailure::Fatal { .. }) => {
                Err(Failure::SourceProjection)
            }
        }
    }

    fn settle_running_selected_match_spec_primitive(
        &mut self,
        task: &mut crate::Task<crate::LatencyPolicy>,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        request: &dreamvm_interp::SelectedMatchSpecSourceRequest,
    ) -> Result<Option<bool>, dreamvm_interp::SelectedMatchSpecSourceFailure> {
        use dreamvm_interp::{
            ResidentStatelessBifFailure as BuildFailure,
            ResidentStatelessBifInvocation as Invocation,
            ResidentStatelessBifStagedTerminal as Terminal,
            SelectedMatchSpecSourceFailure as Failure,
        };
        if let Some(source) = task.interp.selected_match_spec_primitive_operand(request)? {
            let built = match self.build_running_owned_value(task, heap_scope, source) {
                Ok(built) => built,
                Err(BuildFailure::HolderAllocation | BuildFailure::RootInventory) => {
                    // The original source and `primitive.next` remain in the
                    // interpreter holder until the published word installs.
                    return Ok(Some(true));
                }
                Err(_) => return Err(Failure::SourceProjection),
            };
            if built.retirement_incident {
                return Err(Failure::SourceProjection);
            }
            task.interp
                .install_selected_match_spec_primitive_operand(request, built.built)?;
            task.interp.charge_reductions(1);
            return Ok(Some(false));
        }
        use dreamvm_ets::SelectedTraceCallOpcode as Opcode;
        let opcode = task.interp.selected_match_spec_primitive_opcode(request)?;
        if opcode == Opcode::GetTraceControlWord {
            let vm = self.vm_registries.ok_or(Failure::SourceProjection)?;
            let word = vm.system_flags.trace_control_word();
            let value = dreamvm_term::OwnedTerm::portable_small(i64::from(word))
                .map_err(|_| Failure::SourceProjection)?;
            task.interp.begin_selected_match_spec_special(request)?;
            task.interp
                .finish_selected_match_spec_primitive_owned(request, Ok(value))?;
            task.interp.charge_reductions(1);
            return Ok(None);
        }
        if opcode == Opcode::SetTraceControlWord {
            // OTP's DCOMP_FAKE_DESTRUCTIVE maps this opcode to a validator
            // that returns the current word without writing it.
            let value = task
                .interp
                .selected_match_spec_control_word_value(request, heap_scope)?;
            let prior = self
                .vm_registries
                .ok_or(Failure::SourceProjection)?
                .system_flags
                .trace_control_word();
            task.interp.begin_selected_match_spec_special(request)?;
            let result =
                value.and_then(|_| dreamvm_term::OwnedTerm::portable_small(i64::from(prior)).ok());
            task.interp
                .finish_selected_match_spec_primitive_owned(request, result.ok_or(()))?;
            task.interp.charge_reductions(1);
            return Ok(None);
        }
        if opcode == Opcode::IsSequentialTrace {
            let active = self.process().has_selected_seq_trace_token();
            task.interp.begin_selected_match_spec_special(request)?;
            task.interp.finish_selected_match_spec_primitive_owned(
                request,
                Ok(dreamvm_term::OwnedTerm::portable_atom(
                    erly_symbols::Atom::known(if active { "true" } else { "false" }),
                )),
            )?;
            task.interp.charge_reductions(1);
            return Ok(None);
        }
        if matches!(
            opcode,
            Opcode::GetSequentialTraceToken | Opcode::SetSequentialTraceToken
        ) {
            use dreamvm_process::process_bif::SelectedSeqTraceOperation as Operation;
            let operation = if opcode == Opcode::GetSequentialTraceToken {
                Operation::Snapshot
            } else {
                match task
                    .interp
                    .selected_match_spec_fake_seq_operation(request, heap_scope)?
                {
                    Ok(operation) => operation,
                    Err(
                        dreamvm_bif_traits::ExceptionSpec::SystemLimit
                        | dreamvm_bif_traits::ExceptionSpec::RustPanic,
                    ) => return Err(Failure::SourceProjection),
                    Err(_) => {
                        task.interp.begin_selected_match_spec_special(request)?;
                        task.interp
                            .finish_selected_match_spec_primitive_owned(request, Err(()))?;
                        return Ok(None);
                    }
                }
            };
            let snapshot = self
                .process()
                .selected_seq_trace_snapshot(heap_scope)
                .map_err(|_| Failure::SourceProjection)?
                .map_err(|_| Failure::SourceProjection)?;
            task.interp.begin_selected_match_spec_special(request)?;
            self.settle_running_selected_seq_trace_token(
                task,
                heap_scope,
                SelectedSeqTraceDestination::MatchSpec(request),
                operation,
                snapshot,
                None,
            )
            .map_err(|_| Failure::SourceProjection)?;
            task.interp.charge_reductions(1);
            return Ok(None);
        }
        if opcode == Opcode::Silent {
            // `match_spec_test` runs with ERTS_PAM_IGNORE_TRACE_SILENT.
            // The VM opcode leaves its evaluated operand as the expression
            // result while suppressing the flag mutation.
            let source = task
                .interp
                .selected_match_spec_primitive_argument_source(request, 0)?;
            task.interp.begin_selected_match_spec_special(request)?;
            task.interp
                .finish_selected_match_spec_primitive_owned(request, Ok(source))?;
            task.interp.charge_reductions(1);
            return Ok(None);
        }
        use dreamvm_bif_erlang::trace::SelectedMatchTraceAction as TraceAction;
        let action = match opcode {
            Opcode::EnableTrace => Some(TraceAction::Enable),
            Opcode::EnableTraceFor => Some(TraceAction::EnableFor),
            Opcode::DisableTrace => Some(TraceAction::Disable),
            Opcode::DisableTraceFor => Some(TraceAction::DisableFor),
            Opcode::Trace => Some(TraceAction::Trace),
            Opcode::TraceFor => Some(TraceAction::TraceFor),
            _ => None,
        };
        if let Some(action) = action {
            let vm = self.vm_registries.ok_or(Failure::SourceProjection)?;
            let generation = dreamvm_bif_erlang::trace::selected_trace_pattern_generation(vm);
            let start = task
                .interp
                .selected_match_spec_action_start(request, heap_scope, vm, generation, action)?;
            match start {
                Ok(start) => task
                    .interp
                    .install_selected_match_spec_primitive_yielding(request, start)?,
                Err(
                    dreamvm_bif_traits::ExceptionSpec::SystemLimit
                    | dreamvm_bif_traits::ExceptionSpec::RustPanic,
                ) => return Err(Failure::SourceProjection),
                Err(_) => {
                    task.interp.begin_selected_match_spec_special(request)?;
                    task.interp
                        .finish_selected_match_spec_primitive_owned(request, Err(()))?;
                }
            }
            return Ok(None);
        }
        let invocation = match task
            .interp
            .take_selected_match_spec_primitive_plan(request)?
        {
            Some(plan) => Invocation::Synchronous {
                terminal: Terminal::ReturnBuild {
                    arguments: dreamvm_interp::ResidentBuildArgumentSelection::Explicit(Box::new(
                        [],
                    )),
                    pins: Box::new([]),
                    plan,
                },
                retained_pins: Vec::new(),
            },
            None => {
                let table = task
                    .interp
                    .bif_table
                    .clone()
                    .ok_or(Failure::SourceProjection)?;
                task.interp
                    .invoke_selected_match_spec_primitive(request, heap_scope, &table)?
                    .ok_or(Failure::SourceProjection)?
            }
        };
        let (terminal, mut retained_pins) = match invocation {
            Invocation::Synchronous {
                terminal,
                retained_pins,
            } => (terminal, retained_pins),
            Invocation::Yielding(start) => {
                task.interp
                    .install_selected_match_spec_primitive_yielding(request, start)?;
                return Ok(None);
            }
            Invocation::NotHandled
            | Invocation::Trap(_)
            | Invocation::MailboxAwait(_)
            | Invocation::ExitBuild(_) => return Err(Failure::SourceProjection),
        };
        match terminal {
            Terminal::Exception {
                spec: dreamvm_bif_traits::ExceptionSpec::SystemLimit,
                ..
            } => return Err(Failure::SourceProjection),
            // Prepared inline misses belong to the original dispatcher holder.
            Terminal::ReturnPreparedBuild(_) => return Err(Failure::SourceProjection),
            Terminal::GuardFailed | Terminal::Exception { .. } | Terminal::UserRaise { .. } => {
                task.interp
                    .finish_selected_match_spec_primitive_owned(request, Err(()))?;
            }
            Terminal::ReturnArgument(index) => {
                let source = task
                    .interp
                    .selected_match_spec_primitive_argument_source(request, index)?;
                task.interp
                    .finish_selected_match_spec_primitive_owned(request, Ok(source))?;
            }
            Terminal::ReturnAtom(atom) => {
                task.interp.finish_selected_match_spec_primitive_owned(
                    request,
                    Ok(dreamvm_term::OwnedTerm::portable_atom(atom)),
                )?;
            }
            Terminal::ReturnSmall(value) => {
                let value = dreamvm_term::OwnedTerm::portable_small(value)
                    .map_err(|_| Failure::SourceProjection)?;
                task.interp
                    .finish_selected_match_spec_primitive_owned(request, Ok(value))?;
            }
            Terminal::ReturnNil => {
                task.interp.finish_selected_match_spec_primitive_owned(
                    request,
                    Ok(dreamvm_term::OwnedTerm::portable_nil()),
                )?;
            }
            Terminal::ReturnTerm(pin) => {
                let plan = PreparedTermBuildPlan::build(1, |builder, roots| {
                    let value = builder.existing(
                        roots
                            .first()
                            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                    )?;
                    builder.select_result(value)
                })
                .map_err(|_| Failure::SourceProjection)?;
                let mut pins = Vec::new();
                pins.try_reserve_exact(1).map_err(|_| Failure::Storage)?;
                pins.push(pin);
                let built = self
                    .build_running_resident_stateless_term(task, heap_scope, plan, pins)
                    .map_err(|_| Failure::SourceProjection)?;
                if built.retirement_incident {
                    return Err(Failure::SourceProjection);
                }
                task.interp.install_selected_match_spec_primitive_result(
                    request,
                    built.built,
                    heap_scope.nil(),
                )?;
            }
            Terminal::ReturnBuild {
                arguments,
                pins,
                plan,
            } => {
                if arguments.is_empty() && pins.is_empty() {
                    match self.build_running_resident_once_rootless_term(task, heap_scope, plan) {
                        RunningResidentOnceBuild::Built {
                            built,
                            retirement_incident,
                        } => {
                            if retirement_incident {
                                return Err(Failure::SourceProjection);
                            }
                            task.interp.install_selected_match_spec_primitive_result(
                                request,
                                built,
                                heap_scope.nil(),
                            )?;
                        }
                        RunningResidentOnceBuild::Retry(plan) => {
                            task.interp
                                .restore_selected_match_spec_primitive_plan(request, plan)?;
                            return Ok(Some(true));
                        }
                        RunningResidentOnceBuild::Fatal(_) => {
                            return Err(Failure::SourceProjection);
                        }
                    }
                } else {
                    let mut selected = Vec::new();
                    selected
                        .try_reserve_exact(
                            arguments
                                .len()
                                .checked_add(pins.len())
                                .ok_or(Failure::SourceProjection)?,
                        )
                        .map_err(|_| Failure::Storage)?;
                    for index in arguments.iter() {
                        selected.push(task.interp.pin_selected_match_spec_primitive_operand(
                            request, heap_scope, index,
                        )?);
                    }
                    for index in pins {
                        selected.push(
                            retained_pins
                                .get_mut(index)
                                .and_then(Option::take)
                                .ok_or(Failure::SourceProjection)?,
                        );
                    }
                    let built = self
                        .build_running_resident_stateless_term(task, heap_scope, plan, selected)
                        .map_err(|_| Failure::SourceProjection)?;
                    if built.retirement_incident {
                        return Err(Failure::SourceProjection);
                    }
                    task.interp.install_selected_match_spec_primitive_result(
                        request,
                        built.built,
                        heap_scope.nil(),
                    )?;
                }
            }
        }
        Ok(None)
    }

    /// Detach the original match specification and its input under the same
    /// complete running root inventory. Neither compiler nor evaluator sees
    /// a partial cohort when a source or allocation retry occurs.
    pub(crate) fn settle_running_selected_match_spec_source(
        &mut self,
        task: &mut crate::Task<crate::LatencyPolicy>,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        request: &dreamvm_interp::SelectedMatchSpecSourceRequest,
    ) -> Result<Option<bool>, dreamvm_interp::SelectedMatchSpecSourceFailure> {
        use crate::root_inventory::{
            RunningSelectedMatchSpecDetachFailure as Failure,
            RunningSelectedTracePatternDetachOutcome as Outcome,
        };
        if let Some(plan) = task.interp.take_match_spec_source_build(request)? {
            let atom_table = self.context.state.arc_atom_table();
            let built = dreamvm_gc::ProcessHeap::build_off_vm_owned_plan_recoverable(
                self.context.state.term_domain_lease(),
                Vec::new(),
                plan,
                |atom: erly_symbols::Atom| atom_table.intern(atom.as_str()),
            );
            task.interp.charge_reductions(1);
            return match built {
                Ok((source, false)) => {
                    task.interp
                        .finish_match_spec_source_build(request, source)?;
                    Ok(None)
                }
                Err(dreamvm_gc::OffVmRecoverableOwnedTermBuildFailure::Retry { owned, plan })
                    if owned.is_empty() =>
                {
                    task.interp.restore_match_spec_source_build(request, plan)?;
                    Ok(Some(true))
                }
                _ => Err(dreamvm_interp::SelectedMatchSpecSourceFailure::SourceProjection),
            };
        }
        if task.interp.selected_match_spec_terminal_pending(request)? {
            return self.settle_running_selected_match_spec_terminal(task, heap_scope, request);
        }
        if !dreamvm_interp::ProcessImpl::<crate::LatencyPolicy>::selected_match_spec_source_is_primitive_result(request)
            && task.interp.prepare_selected_match_spec_primitive(request, heap_scope.nil())?
        {
            return self.settle_running_selected_match_spec_primitive(task, heap_scope, request);
        }
        if !dreamvm_interp::ProcessImpl::<crate::LatencyPolicy>::selected_match_spec_source_is_primitive_result(request)
            && task.interp.selected_match_spec_semantic_pending(request)? {
        if let Some(retry) = task
            .interp
            .finish_selected_match_spec_expression_projection(
                request,
                self.context.state.term_domain_lease(),
            )?
        {
            task.interp.charge_reductions(1);
            return Ok(if retry { Some(true) } else { None });
        }
        if let Some(build) = task
            .interp
            .take_selected_match_spec_expression_build(request)?
        {
            let atom_table = self.context.state.arc_atom_table();
            let result = dreamvm_gc::ProcessHeap::build_off_vm_owned_plan_recoverable(
                self.context.state.term_domain_lease(),
                build.sources,
                build.plan,
                |atom: erly_symbols::Atom| atom_table.intern(atom.as_str()),
            );
            task.interp.charge_reductions(1);
            return match result {
                Ok((source, false)) => {
                    task.interp
                        .finish_selected_match_spec_expression_build(request, source)?;
                    Ok(None)
                }
                Ok((_, true)) => {
                    Err(dreamvm_interp::SelectedMatchSpecSourceFailure::SourceProjection)
                }
                Err(dreamvm_gc::OffVmRecoverableOwnedTermBuildFailure::Retry { owned, plan }) => {
                    task.interp.restore_selected_match_spec_expression_build(
                        request,
                        dreamvm_interp::SelectedMatchSpecExpressionBuild {
                            sources: owned,
                            plan,
                        },
                    )?;
                    Ok(Some(true))
                }
                Err(dreamvm_gc::OffVmRecoverableOwnedTermBuildFailure::Fatal { .. }) => {
                    Err(dreamvm_interp::SelectedMatchSpecSourceFailure::SourceProjection)
                }
            };
        }
        if let Some(retry) = task.interp.finish_selected_match_spec_map_lookup(
            request,
            self.context.state.term_domain_lease(),
        )? {
            task.interp.charge_reductions(1);
            return Ok(if retry { Some(true) } else { None });
        }
        if let Some(plan) = task.interp.take_selected_match_spec_literal_plan(request)? {
            let atom_table = self.context.state.arc_atom_table();
            let result = dreamvm_gc::ProcessHeap::build_off_vm_owned_plan_recoverable(
                self.context.state.term_domain_lease(),
                Vec::new(),
                plan,
                |atom: erly_symbols::Atom| atom_table.intern(atom.as_str()),
            );
            task.interp.charge_reductions(1);
            return match result {
                Ok((source, false)) => {
                    task.interp
                        .finish_selected_match_spec_literal_source(request, source)?;
                    Ok(None)
                }
                Ok((_, true)) => {
                    Err(dreamvm_interp::SelectedMatchSpecSourceFailure::SourceProjection)
                }
                Err(dreamvm_gc::OffVmRecoverableOwnedTermBuildFailure::Retry { owned, plan }) => {
                    if !owned.is_empty() {
                        return Err(
                            dreamvm_interp::SelectedMatchSpecSourceFailure::SourceProjection,
                        );
                    }
                    task.interp
                        .restore_selected_match_spec_literal_plan(request, plan)?;
                    Ok(Some(true))
                }
                Err(dreamvm_gc::OffVmRecoverableOwnedTermBuildFailure::Fatal { .. }) => {
                    Err(dreamvm_interp::SelectedMatchSpecSourceFailure::SourceProjection)
                }
            };
        }
        return Err(dreamvm_interp::SelectedMatchSpecSourceFailure::SourceProjection);
        }
        let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
        let plan = RootCountPlan::running(
            self.process(),
            &task.interp,
            x_extent,
            y_extent,
            task.parked_apply_task(),
        );
        let result =
            self.with_running_root_inventory(task, x_extent, y_extent, plan, |lease, inventory| {
                inventory.advance_selected_match_spec_detach(heap_scope, lease, request)
            });
        match result {
            Ok(Ok(Outcome::SourceReady { work_charged })) => {
                task.interp
                    .charge_reductions(u32::try_from(work_charged).unwrap_or(u32::MAX));
                Ok(None)
            }
            Ok(Ok(Outcome::Retry { work_charged })) => {
                task.interp
                    .charge_reductions(u32::try_from(work_charged).unwrap_or(u32::MAX));
                Ok(Some(false))
            }
            Ok(Err(Failure::Request(failure))) => Err(failure),
            Ok(Err(Failure::Source {
                failure,
                work_charged,
                retry_safe,
            })) => {
                task.interp
                    .charge_reductions(u32::try_from(work_charged).unwrap_or(u32::MAX));
                let _ = failure;
                if retry_safe {
                    Ok(Some(true))
                } else {
                    Err(dreamvm_interp::SelectedMatchSpecSourceFailure::SourceProjection)
                }
            }
            Err(_) => Err(dreamvm_interp::SelectedMatchSpecSourceFailure::SourceProjection),
        }
    }

    /// Advance argument preparation before matching or publishing any route.
    /// `Some` reports whether a retry needs allocation; `None` is ready.
    pub(crate) fn settle_running_selected_call_trace_source(
        &mut self,
        task: &mut crate::Task<crate::LatencyPolicy>,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        request: &dreamvm_interp::SelectedCallTraceSourceRequest,
    ) -> Result<Option<bool>, dreamvm_interp::SelectedCallTraceEmissionFailure> {
        use crate::root_inventory::{
            RunningSelectedCallTraceSourceFailure as Failure,
            RunningSelectedTracePatternDetachOutcome as Outcome,
        };
        if !dreamvm_interp::ProcessImpl::<crate::LatencyPolicy>::selected_call_trace_source_is_primitive_result(request)
            && task.interp.prepare_selected_call_trace_primitive(request, heap_scope.nil())? {
            return self.settle_running_selected_call_trace_primitive(task, heap_scope, request);
        }
        if let Some(retry) = task
            .interp
            .finish_selected_call_trace_expression_projection(
                request,
                self.context.state.term_domain_lease(),
            )?
        {
            task.interp.charge_reductions(1);
            return Ok(if retry { Some(true) } else { None });
        }
        if let Some((sources, plan)) = task
            .interp
            .take_selected_call_trace_expression_build(request)?
        {
            let atom_table = self.context.state.arc_atom_table();
            let result = dreamvm_gc::ProcessHeap::build_off_vm_owned_plan_recoverable(
                self.context.state.term_domain_lease(),
                sources,
                plan,
                |atom: erly_symbols::Atom| atom_table.intern(atom.as_str()),
            );
            task.interp.charge_reductions(1);
            return match result {
                Ok((source, false)) => {
                    task.interp
                        .finish_selected_call_trace_expression_build(request, source)?;
                    Ok(None)
                }
                Ok((_, true)) => Err(dreamvm_interp::SelectedCallTraceEmissionFailure::Publication),
                Err(dreamvm_gc::OffVmRecoverableOwnedTermBuildFailure::Retry { owned, plan }) => {
                    task.interp
                        .restore_selected_call_trace_expression_build(request, owned, plan)?;
                    Ok(Some(true))
                }
                Err(dreamvm_gc::OffVmRecoverableOwnedTermBuildFailure::Fatal { .. }) => {
                    Err(dreamvm_interp::SelectedCallTraceEmissionFailure::Publication)
                }
            };
        }
        if let Some(retry) = task.interp.finish_selected_call_trace_map_lookup(
            request,
            self.context.state.term_domain_lease(),
        )? {
            task.interp.charge_reductions(1);
            return Ok(if retry { Some(true) } else { None });
        }
        if let Some(plan) = task.interp.take_selected_call_trace_literal_plan(request)? {
            let atom_table = self.context.state.arc_atom_table();
            let result = dreamvm_gc::ProcessHeap::build_off_vm_owned_plan_recoverable(
                self.context.state.term_domain_lease(),
                Vec::new(),
                plan,
                |atom: erly_symbols::Atom| atom_table.intern(atom.as_str()),
            );
            task.interp.charge_reductions(1);
            return match result {
                Ok((source, false)) => {
                    task.interp
                        .finish_selected_call_trace_literal_source(request, source)?;
                    Ok(None)
                }
                Ok((_, true)) => Err(dreamvm_interp::SelectedCallTraceEmissionFailure::Publication),
                Err(dreamvm_gc::OffVmRecoverableOwnedTermBuildFailure::Retry { owned, plan }) => {
                    if !owned.is_empty() {
                        return Err(dreamvm_interp::SelectedCallTraceEmissionFailure::Publication);
                    }
                    task.interp
                        .restore_selected_call_trace_literal_plan(request, plan)?;
                    Ok(Some(true))
                }
                Err(dreamvm_gc::OffVmRecoverableOwnedTermBuildFailure::Fatal { .. }) => {
                    Err(dreamvm_interp::SelectedCallTraceEmissionFailure::Publication)
                }
            };
        }
        if !self.prepare_running_selected_call_trace_source(task, heap_scope, request)? {
            return Ok(Some(true));
        }
        let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
        let plan = RootCountPlan::running(
            self.process(),
            &task.interp,
            x_extent,
            y_extent,
            task.parked_apply_task(),
        );
        let result =
            self.with_running_root_inventory(task, x_extent, y_extent, plan, |lease, inventory| {
                inventory.advance_selected_call_trace_source_detach(heap_scope, lease, request)
            });
        match result {
            Ok(Ok(Outcome::SourceReady { work_charged })) => {
                task.interp
                    .charge_reductions(u32::try_from(work_charged).unwrap_or(u32::MAX));
                Ok(None)
            }
            Ok(Ok(Outcome::Retry { work_charged })) => {
                task.interp
                    .charge_reductions(u32::try_from(work_charged).unwrap_or(u32::MAX));
                Ok(Some(false))
            }
            Ok(Err(Failure::Request(failure))) => Err(failure),
            Ok(Err(Failure::Source {
                failure,
                work_charged,
                retry_safe,
            })) => {
                task.interp
                    .charge_reductions(u32::try_from(work_charged).unwrap_or(u32::MAX));
                let _ = failure;
                if retry_safe {
                    Ok(Some(true))
                } else {
                    Err(dreamvm_interp::SelectedCallTraceEmissionFailure::Publication)
                }
            }
            Err(_) => Err(dreamvm_interp::SelectedCallTraceEmissionFailure::Publication),
        }
    }

    pub(crate) fn advance_selected_ordinary_port_trace(
        mut event: crate::task::PendingSelectedPortTrace,
    ) -> RunningOrdinarySendTraceAdvance {
        use crate::task::{PendingResidentOrdinarySendTrace as Trace, SelectedPortTraceAdvance};
        match event.advance(4_096) {
            SelectedPortTraceAdvance::Ready { work_charged } => {
                RunningOrdinarySendTraceAdvance::Ready(Trace::Port(event), work_charged)
            }
            SelectedPortTraceAdvance::Pending {
                work_charged,
                disposition,
            } => RunningOrdinarySendTraceAdvance::Retry(
                Trace::Port(event),
                work_charged,
                disposition,
            ),
            SelectedPortTraceAdvance::Fatal { .. } => RunningOrdinarySendTraceAdvance::Unsupported,
        }
    }

    pub(crate) fn settle_running_selected_rootless_trace(
        &mut self,
        task: &mut crate::Task<crate::LatencyPolicy>,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        mut pending: PendingSelectedRootlessTrace,
    ) -> RunningResidentMaterialization<
        PendingSelectedRootlessTrace,
        dreamvm_interp::ResidentStatelessBifFailure,
    > {
        if matches!(
            pending.port_trace_phase,
            SelectedPortBirthTracePhase::AwaitStartOut { .. }
        ) {
            return RunningResidentMaterialization::Retry(pending);
        }
        if pending.port_trace_phase == SelectedPortBirthTracePhase::StartComplete {
            let start = pending
                .port_start
                .as_mut()
                .expect("original completed start");
            if start.host_panicked {
                // Terminal task withdrawal retires the same original source,
                // including its earlier callback/host incident, offloan.
                task.pending_resident_materialization.set(Some(
                    crate::task::PendingResidentMaterialization::RootlessTrace(pending),
                ));
                return RunningResidentMaterialization::Fatal(
                    dreamvm_interp::ResidentStatelessBifFailure::TerminalInstall,
                );
            }
            let atom = if let Some(error) = start.error {
                let reason = error.atom();
                match self.context.state.atom_table().intern(reason.as_str()) {
                    Ok(atom) => Some(atom),
                    Err(_) => return RunningResidentMaterialization::Retry(pending),
                }
            } else {
                None
            };
            let armed = start.armed.take().expect("one original armed start");
            let finished = match atom {
                Some(atom) => task
                    .interp
                    .finish_direct_port_open_error(armed, heap_scope, &atom),
                None => task.interp.finish_direct_port_open_result(armed),
            };
            if let Err((failure, armed)) = finished {
                start.armed = Some(armed);
                task.pending_resident_materialization.set(Some(
                    crate::task::PendingResidentMaterialization::RootlessTrace(pending),
                ));
                return RunningResidentMaterialization::Fatal(failure);
            }
            pending.port_trace_phase = SelectedPortBirthTracePhase::StartFinalizing;
            pending.complete = true;
            pending.retired = false;
            // Publication consumed only the original continuation. Remaining
            // source owners stay here until existing postlease retirement.
            return RunningResidentMaterialization::Retry(pending);
        }
        if !pending.complete {
            return RunningResidentMaterialization::Retry(pending);
        }
        if pending.relationship_revoked {
            // Immediate owns the terminal. The original call/input holder is
            // conserved; postlease advancement retires unpublished sources.
            return RunningResidentMaterialization::Retry(pending);
        }
        if pending.relationship_call.is_some() && !pending.relationship_settled {
            let observer = self.process().pid.clone();
            let vm = self.vm_registries;
            let mut sessions = vm.map(|vm| {
                vm.trace
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
            });
            let committed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                self.commit_running_selected_link_with_call(
                    task,
                    heap_scope,
                    pending
                        .relationship
                        .as_mut()
                        .expect("the original sender relationship"),
                    &observer,
                    &mut sessions,
                    pending.lifecycle.as_ref(),
                    &mut pending.relationship_call,
                    pending
                        .relationship_result
                        .as_ref()
                        .expect("the admitted true return"),
                )
            }))
            .and_then(|result| result);
            drop(sessions);
            match committed {
                Ok(SelectedCallerLinkPublication::Committed) => pending.relationship_settled = true,
                Ok(SelectedCallerLinkPublication::Retry) => {}
                Ok(SelectedCallerLinkPublication::Revoked) => pending.relationship_revoked = true,
                Err(incident) => {
                    pending.terminal_incident = Some(incident);
                    pending.relationship_settled = true;
                }
            }
            return RunningResidentMaterialization::Retry(pending);
        }
        if pending.relationship_settled {
            if !pending.retired {
                return RunningResidentMaterialization::Retry(pending);
            }
            debug_assert!(pending.relationship.is_none());
            return RunningResidentMaterialization::Installed;
        }
        if let Some(relationship) = pending.relationship.take() {
            let observer = self.process().pid.clone();
            let vm = self.vm_registries;
            let mut sessions = vm.map(|vm| {
                vm.trace
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
            });
            let committed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                self.commit_running_selected_relationship(
                    relationship,
                    &observer,
                    sessions.as_deref_mut(),
                )
            }))
            .and_then(|result| result);
            drop(sessions);
            if let Err(incident) = committed {
                pending.terminal_incident = Some(incident);
            }
            return RunningResidentMaterialization::Retry(pending);
        }
        if !pending.retired {
            return RunningResidentMaterialization::Retry(pending);
        }
        if let Some(call) = pending.port_call.take() {
            task.interp
                .park_direct_port_request(call)
                .expect("effect-free trace refusal retains its exact original Port call");
        }
        // Postlease advancement has already retired every callback/source cohort.
        debug_assert!(pending.cohorts.iter().all(Option::is_none));
        RunningResidentMaterialization::Installed
    }

    /// Admit the exact print event before advancing its sole token counter.
    #[allow(
        clippy::too_many_arguments,
        reason = "the caller transaction joins trace providers with separately validated label and message ordinals"
    )]
    fn settle_running_selected_seq_trace_print(
        &mut self,
        task: &mut crate::Task<crate::LatencyPolicy>,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        process_table: &dreamvm_bif_erlang::ProcessBifTable,
        port_table: &mut dreamvm_port::PortTable,
        call: dreamvm_interp::ResidentProcessBifCall,
        match_label_argument: Option<usize>,
        message_argument: usize,
    ) -> Result<RunningSelectedProcessBifSettlement, dreamvm_interp::ResidentStatelessBifFailure>
    {
        use dreamvm_interp::{
            ResidentStatelessBifFailure as Failure, ResidentStatelessBifInvocation,
            ResidentStatelessBifStagedTerminal,
        };
        fn projection_failure(
            rejection: dreamvm_term::RegionSetTermProjectionRejection,
        ) -> Failure {
            match rejection {
                dreamvm_term::RegionSetTermProjectionRejection::Allocation => {
                    Failure::HolderAllocation
                }
                _ => Failure::ForeignOperand,
            }
        }
        fn detach_failure(rejection: dreamvm_gc::ProcessOwnedTermCohortDetachFailure) -> Failure {
            use dreamvm_gc::ProcessOwnedTermCohortDetachFailure as Detach;
            use dreamvm_term::{
                FragmentBuildRejection as Build, OwnedTermPublicationRejection as Publication,
                RegionSetFragmentDetachRejection as Fragment,
                SharedRootPublicationRejection as Roots,
                StructuralFragmentSealRejection as Structural,
            };
            match rejection {
                Detach::Scratch
                | Detach::Cohort(dreamvm_term::OwnedTermCohortRejection::Storage)
                | Detach::Projection {
                    rejection: dreamvm_term::RegionSetTermProjectionRejection::Allocation,
                    ..
                }
                | Detach::Fragment(Fragment::AllocationFailure | Fragment::Capacity)
                | Detach::Fragment(Fragment::Structural(
                    Structural::TemporaryAllocation | Structural::CounterOverflow,
                ))
                | Detach::Fragment(Fragment::Fragment(
                    Build::ManifestStorage | Build::GenerationExhausted | Build::AccountingOverflow,
                ))
                | Detach::Fragment(Fragment::Fragment(Build::ManifestDomain(
                    dreamvm_term::external_manifest::ManifestDomainError::GenerationExhausted,
                )))
                | Detach::Publication(Publication::Roots(
                    Roots::Storage | Roots::AccountingOverflow,
                )) => Failure::HolderAllocation,
                Detach::Source { .. }
                | Detach::Projection { .. }
                | Detach::PortableImmediate { .. } => Failure::ForeignOperand,
                _ => Failure::Dispatch,
            }
        }
        let admitted = (|| -> Result<_, Failure> {
            let snapshot = self
                .process()
                .selected_seq_trace_snapshot(heap_scope)
                .map_err(|_| Failure::ForeignOperand)?
                .map_err(projection_failure)?;
            let Some((label, _)) = snapshot else {
                return Ok(None);
            };
            if let Some(index) = match_label_argument
                && !task
                    .interp
                    .exact_equal_direct_process_bif_pinned_argument(
                        &call, heap_scope, &label, index,
                    )?
                    .map_err(|_| Failure::ForeignOperand)?
                    .map_err(projection_failure)?
            {
                return Ok(None);
            }
            let Some(prepared) = self.process().prepare_selected_seq_trace_print() else {
                return Ok(None);
            };
            let metadata = prepared.selected_metadata();
            let tracer = if metadata.selected_flag(dreamvm_process::SeqTraceFlag::Print) {
                let vm = self.vm_registries.ok_or(Failure::HolderAllocation)?;
                vm.system_seq_tracer
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .clone()
            } else {
                None
            };
            let request = if let Some(tracer) = tracer {
                if let Some(route) = self
                    .context
                    .state
                    .prepare_selected_seq_trace_print_route(&tracer)
                    .map_err(|rejection| match rejection {
                        dreamvm_process::SelectedOwnerExitRoutePrepareError::Storage => {
                            Failure::HolderAllocation
                        }
                        dreamvm_process::SelectedOwnerExitRoutePrepareError::Unavailable => {
                            Failure::Dispatch
                        }
                    })?
                {
                    let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
                    let plan = RootCountPlan::running(
                        self.process(),
                        &task.interp,
                        x_extent,
                        y_extent,
                        task.parked_apply_task(),
                    );
                    let (message, label) = self
                        .with_running_root_inventory(
                            task,
                            x_extent,
                            y_extent,
                            plan,
                            |lease, inventory| {
                                inventory.detach_direct_process_bif_seq_trace_print_roles(
                                    heap_scope,
                                    lease,
                                    &call,
                                    message_argument,
                                    &prepared,
                                )
                            },
                        )
                        .map_err(|_| Failure::RootInventory)??
                        .map_err(detach_failure)?;
                    let recipe = dreamvm_bif_erlang::seq_trace::prepare_selected_print_event(
                        &self.process().pid,
                        tracer,
                        message,
                        label,
                        &metadata,
                        prepared.event_generation(),
                    );
                    match recipe {
                        Some((_, recipe)) => Some(
                            route
                                .prepare_seq_trace_receive(recipe)
                                .map_err(|_| Failure::HolderAllocation)?,
                        ),
                        None => None,
                    }
                } else {
                    None
                }
            } else {
                None
            };
            let containment = if request.is_some() {
                Some(self.prepare_running_process_bif_postpublication_containment()?)
            } else {
                None
            };
            Ok(Some((prepared, request, containment)))
        })();
        let admitted = match admitted {
            Ok(admitted) => admitted,
            Err(Failure::HolderAllocation) => {
                return self.settle_running_direct_process_bif(
                    task,
                    heap_scope,
                    process_table,
                    port_table,
                    call,
                    ResidentStatelessBifInvocation::Synchronous {
                        terminal: ResidentStatelessBifStagedTerminal::Exception {
                            spec: dreamvm_bif_traits::ExceptionSpec::SystemLimit,
                            value: None,
                        },
                        retained_pins: Vec::new(),
                    },
                    None,
                );
            }
            Err(failure) => return Err(failure),
        };
        let result = self
            .context
            .state
            .atom_table()
            .intern(if admitted.is_some() { "true" } else { "false" })
            .map_err(|_| dreamvm_interp::ResidentStatelessBifFailure::TerminalInstall)?;
        task.interp
            .prepare_direct_process_bif_return_atom(heap_scope, &call, &result)?;
        task.interp
            .finish_direct_process_bif_return_atom(heap_scope, call, &result)?;
        let Some((prepared, request, containment)) = admitted else {
            return Ok(RunningSelectedProcessBifSettlement::Continue);
        };
        self.process_mut().commit_selected_seq_trace_print(prepared);
        if let Some(request) = request {
            let mut containment =
                containment.expect("admitted print event retains terminal containment");
            let publication = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                dreamvm_process::commit_prepared_resident_signal_delivery(
                    &mut self.context,
                    request,
                )
            }))
            .and_then(|publication| publication);
            retain_first_panic(
                publication.map(|_| ()),
                &mut containment.terminal.holder_drop_panic,
            );
            if containment.terminal.holder_drop_panic.is_some() {
                return Ok(
                    RunningSelectedProcessBifSettlement::PostpublicationIncident(containment),
                );
            }
        }
        Ok(RunningSelectedProcessBifSettlement::Continue)
    }

    /// Install the prior token value before replacing the active label.
    pub(crate) fn settle_running_selected_seq_trace(
        &mut self,
        task: &mut crate::Task<crate::LatencyPolicy>,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        process_table: &dreamvm_bif_erlang::ProcessBifTable,
        port_table: &mut dreamvm_port::PortTable,
        call: dreamvm_interp::ResidentProcessBifCall,
        operation: dreamvm_process::process_bif::SelectedSeqTraceOperation,
    ) -> Result<RunningSelectedProcessBifSettlement, dreamvm_interp::ResidentStatelessBifFailure>
    {
        use dreamvm_interp::ResidentStatelessBifFailure as Failure;
        use dreamvm_process::process_bif::{
            SelectedSeqTraceItem as Item, SelectedSeqTraceOperation as Operation,
        };
        if let Operation::Print {
            match_label_argument,
            message_argument,
        } = operation
        {
            return self.settle_running_selected_seq_trace_print(
                task,
                heap_scope,
                process_table,
                port_table,
                call,
                match_label_argument,
                message_argument,
            );
        }
        let snapshot = match self
            .process()
            .selected_seq_trace_snapshot(heap_scope)
            .map_err(|_| Failure::ForeignOperand)?
        {
            Ok(snapshot) => snapshot,
            Err(dreamvm_term::RegionSetTermProjectionRejection::Allocation) => {
                return self.settle_running_direct_process_bif(
                    task,
                    heap_scope,
                    process_table,
                    port_table,
                    call,
                    dreamvm_interp::ResidentStatelessBifInvocation::Synchronous {
                        terminal: dreamvm_interp::ResidentStatelessBifStagedTerminal::Exception {
                            spec: dreamvm_bif_traits::ExceptionSpec::SystemLimit,
                            value: None,
                        },
                        retained_pins: Vec::new(),
                    },
                    None,
                );
            }
            Err(_) => return Err(Failure::ForeignOperand),
        };
        if matches!(operation, Operation::Info(Item::Spawn)) && snapshot.is_some() {
            return self.settle_running_direct_process_bif(
                task,
                heap_scope,
                process_table,
                port_table,
                call,
                dreamvm_interp::ResidentStatelessBifInvocation::Synchronous {
                    terminal: dreamvm_interp::ResidentStatelessBifStagedTerminal::Exception {
                        spec: dreamvm_bif_traits::ExceptionSpec::Badarg,
                        value: None,
                    },
                    retained_pins: Vec::new(),
                },
                None,
            );
        }
        let writes_token = matches!(
            operation,
            Operation::SetFlag(..) | Operation::SetLabel { .. } | Operation::SetSerial { .. }
        );
        let replacement = if writes_token {
            Some(match snapshot.as_ref() {
                Some((_, metadata)) => metadata.clone(),
                None => match self.process_mut().prepare_selected_seq_trace_default() {
                    Ok(default) => default,
                    Err(()) => {
                        return self.settle_running_direct_process_bif(
                            task,
                            heap_scope,
                            process_table,
                            port_table,
                            call,
                            dreamvm_interp::ResidentStatelessBifInvocation::Synchronous {
                                terminal:
                                    dreamvm_interp::ResidentStatelessBifStagedTerminal::Exception {
                                        spec: dreamvm_bif_traits::ExceptionSpec::SystemLimit,
                                        value: None,
                                    },
                                retained_pins: Vec::new(),
                            },
                            None,
                        );
                    }
                },
            })
        } else {
            None
        };
        self.settle_running_selected_seq_trace_token(
            task,
            heap_scope,
            SelectedSeqTraceDestination::Direct(call),
            operation,
            snapshot,
            replacement,
        )?;
        Ok(RunningSelectedProcessBifSettlement::Continue)
    }

    /// Share the existing prior-value and token commit across exact destinations.
    fn settle_running_selected_seq_trace_token(
        &mut self,
        task: &mut crate::Task<crate::LatencyPolicy>,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        destination: SelectedSeqTraceDestination<'_>,
        operation: dreamvm_process::process_bif::SelectedSeqTraceOperation,
        snapshot: Option<(
            RegionSetPinnedTerm,
            dreamvm_process::inbox::ResidentSeqTraceMetadata,
        )>,
        mut replacement: Option<dreamvm_process::inbox::ResidentSeqTraceMetadata>,
    ) -> Result<(), dreamvm_interp::ResidentStatelessBifFailure> {
        use dreamvm_interp::ResidentStatelessBifFailure as Failure;
        use dreamvm_process::process_bif::{
            SelectedSeqTraceItem as Item, SelectedSeqTraceOperation as Operation,
        };
        let writes_token = replacement.is_some();
        fn bool_value<'build>(
            builder: &mut dreamvm_term::TermBuilder<'build>,
            value: bool,
        ) -> Result<dreamvm_term::BuiltTerm<'build>, RegionSetTermBuildRejection> {
            builder.atom(erly_symbols::Atom::known(if value {
                "true"
            } else {
                "false"
            }))
        }
        let prior_metadata = replacement
            .clone()
            .or_else(|| snapshot.as_ref().map(|(_, metadata)| metadata.clone()));
        if let Some(metadata) = replacement.as_mut() {
            match operation {
                Operation::SetFlag(flag, value) => metadata.selected_replace_flag(flag, value),
                Operation::SetSerial { previous, current } => {
                    metadata.selected_replace_serial(previous, current)
                }
                _ => {}
            }
        }
        let mut pins = Vec::new();
        pins.try_reserve_exact(2)
            .map_err(|_| Failure::TerminalInstall)?;
        let label_index = snapshot.map(|(label, _)| {
            pins.push(label);
            0
        });
        let new_label_index = if let Operation::SetLabel { value_argument } = operation {
            let pin = match &destination {
                SelectedSeqTraceDestination::Direct(call) => task
                    .interp
                    .pin_direct_process_bif_argument(call, heap_scope, value_argument)?,
                SelectedSeqTraceDestination::CallTrace(request) => task
                    .interp
                    .pin_selected_call_trace_primitive_operand(request, heap_scope, value_argument)
                    .map_err(|_| Failure::TerminalInstall)?,
                SelectedSeqTraceDestination::MatchSpec(request) => task
                    .interp
                    .pin_selected_match_spec_primitive_operand(request, heap_scope, value_argument)
                    .map_err(|_| Failure::TerminalInstall)?,
            };
            let index = pins.len();
            pins.push(pin);
            Some(index)
        } else {
            label_index
        };
        let owner = &self.process().pid;
        let present = label_index.is_some();
        let fake_info = matches!(&destination, SelectedSeqTraceDestination::MatchSpec(_));
        let plan = PreparedTermBuildPlan::build(pins.len(), move |builder, roots| {
            let flag_name = |flag| match flag {
                dreamvm_process::SeqTraceFlag::Send => "send",
                dreamvm_process::SeqTraceFlag::Receive => "receive",
                dreamvm_process::SeqTraceFlag::Print => "print",
                dreamvm_process::SeqTraceFlag::Timestamp => "timestamp",
                dreamvm_process::SeqTraceFlag::MonotonicTimestamp => "monotonic_timestamp",
                dreamvm_process::SeqTraceFlag::StrictMonotonicTimestamp => {
                    "strict_monotonic_timestamp"
                }
            };
            let serial_pair = prior_metadata
                .as_ref()
                .map_or((0, 0), |metadata| metadata.selected_serial_pair());
            let prior = match operation {
                Operation::Print { .. } => {
                    unreachable!("print settles through its event admission")
                }
                Operation::SetFlag(flag, _) => bool_value(
                    builder,
                    prior_metadata
                        .as_ref()
                        .is_some_and(|metadata| metadata.selected_flag(flag)),
                )?,
                Operation::SetLabel { .. } => match label_index {
                    Some(index) => builder.existing(
                        roots
                            .get(index)
                            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                    )?,
                    None => builder.small(0)?,
                },
                Operation::SetSerial { .. } => {
                    let previous = builder.signed_integer(serial_pair.0)?;
                    let current = builder.signed_integer(serial_pair.1)?;
                    builder.tuple(&[previous, current])?
                }
                Operation::Clear | Operation::Snapshot => match (&prior_metadata, label_index) {
                    (Some(metadata), Some(index)) => {
                        let flags = builder.small(metadata.selected_flag_bits())?;
                        let label = builder.existing(
                            roots
                                .get(index)
                                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                        )?;
                        let serial = builder.signed_integer(serial_pair.1)?;
                        let sender = match metadata.selected_sender(owner) {
                            dreamvm_resources::SeqTraceSender::Pid(pid) => builder.pid(pid)?,
                            dreamvm_resources::SeqTraceSender::Node(node) => builder.atom(node)?,
                        };
                        let previous = builder.signed_integer(serial_pair.0)?;
                        builder.tuple(&[flags, label, serial, sender, previous])?
                    }
                    _ => builder.nil()?,
                },
                Operation::Info(item) => match item {
                    Item::Flag(flag) => {
                        let value = bool_value(
                            builder,
                            prior_metadata
                                .as_ref()
                                .is_some_and(|metadata| metadata.selected_flag(flag)),
                        )?;
                        if fake_info {
                            value
                        } else {
                            let key = builder.atom(erly_symbols::Atom::known(flag_name(flag)))?;
                            builder.tuple(&[key, value])?
                        }
                    }
                    Item::Spawn => {
                        let value = bool_value(builder, false)?;
                        if fake_info {
                            value
                        } else {
                            let key = builder.atom(erly_symbols::Atom::known("spawn"))?;
                            builder.tuple(&[key, value])?
                        }
                    }
                    Item::Label if present => {
                        let value = builder.existing(
                            roots
                                .get(label_index.unwrap())
                                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                        )?;
                        if fake_info {
                            value
                        } else {
                            let key = builder.atom(erly_symbols::Atom::known("label"))?;
                            builder.tuple(&[key, value])?
                        }
                    }
                    Item::Serial if present => {
                        let previous = builder.signed_integer(serial_pair.0)?;
                        let current = builder.signed_integer(serial_pair.1)?;
                        let value = builder.tuple(&[previous, current])?;
                        if fake_info {
                            value
                        } else {
                            let key = builder.atom(erly_symbols::Atom::known("serial"))?;
                            builder.tuple(&[key, value])?
                        }
                    }
                    Item::Label | Item::Serial => builder.nil()?,
                },
            };
            let result = if writes_token {
                let label = match new_label_index {
                    Some(index) => builder.existing(
                        roots
                            .get(index)
                            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                    )?,
                    None => builder.small(0)?,
                };
                builder.tuple(&[prior, label])?
            } else {
                prior
            };
            builder.select_result(result)
        })
        .map_err(|_| Failure::TerminalInstall)?;
        let built = self.build_running_resident_stateless_term(task, heap_scope, plan, pins)?;
        if matches!(
            &destination,
            SelectedSeqTraceDestination::CallTrace(_) | SelectedSeqTraceDestination::MatchSpec(_)
        ) && built.retirement_incident
        {
            return Err(Failure::TerminalInstall);
        }

        let result = if let Some(metadata) = replacement {
            let [prior, label] = heap_scope
                .split_built_pair(built.built)
                .map_err(|_| Failure::TerminalInstall)?;
            match destination {
                SelectedSeqTraceDestination::Direct(call) => task
                    .interp
                    .finish_direct_process_bif_return_build(call, prior)?,
                SelectedSeqTraceDestination::CallTrace(request) => task
                    .interp
                    .install_selected_call_trace_primitive_result(request, prior, heap_scope.nil())
                    .map_err(|_| Failure::TerminalInstall)?,
                SelectedSeqTraceDestination::MatchSpec(_) => return Err(Failure::TerminalInstall),
            }
            self.process_mut().commit_selected_seq_trace_token(
                label,
                metadata,
                heap_scope.nil(),
                matches!(operation, Operation::SetSerial { .. }),
            );
            Ok(())
        } else {
            let result = match destination {
                SelectedSeqTraceDestination::Direct(call) => task
                    .interp
                    .finish_direct_process_bif_return_build(call, built.built),
                SelectedSeqTraceDestination::CallTrace(request) => task
                    .interp
                    .install_selected_call_trace_primitive_result(
                        request,
                        built.built,
                        heap_scope.nil(),
                    )
                    .map_err(|_| Failure::TerminalInstall),
                SelectedSeqTraceDestination::MatchSpec(request) => task
                    .interp
                    .install_selected_match_spec_primitive_result(
                        request,
                        built.built,
                        heap_scope.nil(),
                    )
                    .map_err(|_| Failure::TerminalInstall),
            };
            result.map(|()| {
                if matches!(operation, Operation::Clear) {
                    self.process_mut().clear_selected_seq_trace_token();
                }
            })
        };
        report_running_resident_stateless_build_retirement(
            built.retirement_incident,
            "sequential-token-terminal",
        );
        result?;
        Ok(())
    }

    /// Admit every owner fence before advancing the exact VM reset generation.
    pub(crate) fn settle_running_selected_seq_trace_reset(
        &mut self,
        task: &mut crate::Task<crate::LatencyPolicy>,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        process_table: &dreamvm_bif_erlang::ProcessBifTable,
        port_table: &mut dreamvm_port::PortTable,
        call: dreamvm_interp::ResidentProcessBifCall,
    ) -> Result<RunningSelectedProcessBifSettlement, dreamvm_interp::ResidentStatelessBifFailure>
    {
        let requester = self.process().pid.clone();
        let admitted = (|| -> Result<_, ()> {
            let targets = self.context.state.try_live_pids().map_err(|_| ())?;
            let mut requests = Vec::new();
            let mut waits = Vec::new();
            requests.try_reserve_exact(targets.len()).map_err(|_| ())?;
            waits.try_reserve_exact(targets.len()).map_err(|_| ())?;
            for target in targets {
                let Some(route) = self
                    .context
                    .state
                    .prepare_resident_delivery_route(&target)?
                else {
                    continue;
                };
                let (ack, wait) = dreamvm_resources::ProcessLivenessAck::channel();
                let reply = self
                    .context
                    .state
                    .prepare_transferable_resident_delivery_route(&requester)?
                    .ok_or(())?
                    .prepare_process_liveness_reply(ack)?;
                requests.push(route.prepare_reset_seq_trace_request(reply)?);
                waits.push(wait);
            }
            Ok((requests, waits))
        })();
        let (requests, waits) = match admitted {
            Ok(batch) => batch,
            Err(()) => {
                return self.settle_running_direct_process_bif(
                    task,
                    heap_scope,
                    process_table,
                    port_table,
                    call,
                    dreamvm_interp::ResidentStatelessBifInvocation::Synchronous {
                        terminal: dreamvm_interp::ResidentStatelessBifStagedTerminal::Exception {
                            spec: dreamvm_bif_traits::ExceptionSpec::SystemLimit,
                            value: None,
                        },
                        retained_pins: Vec::new(),
                    },
                    None,
                );
            }
        };
        let containment = self.prepare_running_process_bif_postpublication_containment()?;
        let activated = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let recipe = Box::new(SelectedSeqTraceResetResumeRecipe {
            activated: activated.clone(),
        });
        let future: dreamvm_error::TrapFuture = Box::pin(async move {
            for wait in waits {
                let _ = wait.await;
            }
            dreamvm_error::TrapCompletion::Resume(recipe)
        });
        let effect = PreparedSelectedProcessBifEffect {
            request: None,
            failure_reply: None,
            pg_request: None,
            trace_delivered: None,
            relationship: Some(PreparedSelectedProcessBifRelationship::ResetSeqTrace {
                generation: self.context.state.seq_trace_generation(),
                activated,
                requests,
            }),
        };
        Ok(RunningSelectedProcessBifSettlement::Trap {
            call,
            future,
            publication: Some(PreparedSelectedProcessBifPublication {
                effect,
                containment,
            }),
        })
    }
}
