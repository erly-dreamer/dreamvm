//! Native, local and distribution spawn and beam birth.

use crate::process_kernel::*;

impl ProcessKernel {
    /// Reserve one private parentless process for active publication.
    ///
    /// RESIDENT-AWARE, and the differing arity is the tell: the state method of
    /// the same name reserves the `+P` seat and builds the process, and nothing
    /// more. Three obligations belong to whichever owner will seat the
    /// resident, and only that owner can discharge them.
    ///
    /// A standalone `ProcessTable` discharges them by growing the resident map and the
    /// pending-work-limited set BEFORE `+P` admission, so a retained seat
    /// cannot be stranded by a later allocation failure; by deriving the
    /// physical resident home from its own routing rather than from the
    /// caller; and by binding the reservation to its unforgeable seat
    /// authority, so a sibling table cannot seat it.
    ///
    /// A store-backed owner owes the same three and answers each differently:
    /// its slot and limited-set capacity is retained by the seat preparation
    /// AFTER admission rather than before, which is equivalent only because the
    /// admission lives in a move-only reservation whose drop releases it; its
    /// home is the store's own; and `ReservedProcess::into_runtime_admission`
    /// refuses a reservation that still carries a table seat, which is the
    /// store's counterpart of the seat authority.
    pub(crate) fn reserve_direct_process(
        &mut self,
        opts: SpawnOpts,
    ) -> Result<dreamvm_process::ReservedProcess, dreamvm_process::SpawnLimitError> {
        if opts
            .scheduler_binding
            .is_some_and(|binding| binding.get() != self.residents.home() + 1)
        {
            return Err(dreamvm_process::SpawnLimitError);
        }
        #[cfg(feature = "beam")]
        let _scope = self.vm_registries.as_ref().map(|vm| {
            vm.memory_accounting
                .context(dreamvm_alloc::AllocationCategory::Processes)
                .enter()
        });
        self.state
            .reserve_direct_process(opts, self.residents.home())
    }

    /// Reserve one private child process for `PendingSpawn` publication.
    ///
    /// RESIDENT-AWARE for the same three reasons as
    /// [`Self::reserve_direct_process`]; only the publication phase differs.
    /// The child transaction publishes the candidate as `PendingSpawn` once its
    /// execution payload is prepared, then activates the same directory
    /// generation once its scheduler attachment is seated.
    pub(crate) fn reserve_child_process(
        &mut self,
        opts: SpawnOpts,
    ) -> Result<dreamvm_process::ReservedProcess, dreamvm_process::SpawnLimitError> {
        if opts
            .scheduler_binding
            .is_some_and(|binding| binding.get() != self.residents.home() + 1)
        {
            return Err(dreamvm_process::SpawnLimitError);
        }
        #[cfg(feature = "beam")]
        let _scope = self.vm_registries.as_ref().map(|vm| {
            vm.memory_accounting
                .context(dreamvm_alloc::AllocationCategory::Processes)
                .enter()
        });
        self.state
            .reserve_child_process(opts, self.residents.home())
    }

    /// Register one admitted child's name while retaining the collision owner.
    ///
    /// RESIDENT-AWARE, and again the arity is the tell. The registry itself is
    /// resident-independent state, but the liveness question is resident work:
    /// a process that is already `Exiting`, or that holds a queued fatal exit,
    /// is still in the live set, and OTP answers `notalive` for exactly those
    /// (`erts_register_name` sets `c_p->fvalue = am_notalive`). So this owner
    /// asks its residents first and hands the observation to the state half,
    /// rather than letting the registry re-derive a weaker answer from the live
    /// set alone.
    ///
    /// The observation is taken before the registry write lock, as the startup
    /// terminal has always taken it. The lock-ordered variant is
    /// `register_name`, whose serialization against exit cleanup is documented
    /// at its own definition.
    pub(crate) fn register_child_name(
        &mut self,
        name: AtomIndex,
        pid: DreamPid,
    ) -> Result<(), dreamvm_process::NameRegistrationFailure> {
        let observed_alive = self.with_resident_ops(|residents| residents.is_alive_observed(&pid));
        self.state_mut()
            .register_child_name(name, pid, observed_alive)
    }

    /// Build original request and label roles before private child admission.
    /// Refusal leaves the immutable inbox event available for its exact retry.
    #[cfg(feature = "beam")]
    pub(crate) fn prepare_selected_inbound_dist_spawn_trace_roles(
        &self,
        trace: &dreamvm_resources::SelectedInboundDistSpawnTrace,
        parent: &DreamPid,
        group_leader: &DreamPid,
        reference: &DreamRef,
    ) -> Result<SelectedInboundDistSpawnTraceRoles, SelectedInboundExitRoleBuildFailure> {
        use SelectedInboundExitRoleBuildFailure as Failure;
        let (label, mut metadata) = trace.token.clone().into_parts();
        let (label, label_incident) = self.build_selected_inbound_exit_role(&label)?;
        if label_incident {
            if let Some(incident) = retire_selected_send_values(label) {
                crate::host_attachment::retire_panic_contained(incident);
            }
            return Err(Failure::Fatal);
        }
        let options = match self.build_selected_inbound_exit_role(&trace.options) {
            Ok((options, false)) => options,
            Ok((options, true)) => {
                if let Some(incident) = retire_selected_send_values((label, options)) {
                    crate::host_attachment::retire_panic_contained(incident);
                }
                return Err(Failure::Fatal);
            }
            Err(failure) => {
                if let Some(incident) = retire_selected_send_values(label) {
                    crate::host_attachment::retire_panic_contained(incident);
                    return Err(Failure::Fatal);
                }
                return Err(failure);
            }
        };
        let request = build_selected_dist_spawn_trace_header(
            &self.state,
            parent.clone(),
            group_leader.clone(),
            reference.clone(),
            trace.module.clone(),
            trace.function.clone(),
            trace.arity,
            &options,
        );
        let option_incident = retire_selected_send_values(options);
        match (request, option_incident) {
            (Ok(request), None) => {
                metadata.admit_destination(&self.state.seq_trace_generation());
                Ok(SelectedInboundDistSpawnTraceRoles {
                    request,
                    label,
                    metadata,
                })
            }
            (request, incident) => {
                let retry = matches!(
                    request,
                    Err(dreamvm_interp::ResidentStatelessBifFailure::HolderAllocation)
                ) && incident.is_none();
                if let Some(incident) = incident {
                    crate::host_attachment::retire_panic_contained(incident);
                }
                if let Some(incident) = retire_selected_send_values((request, label)) {
                    crate::host_attachment::retire_panic_contained(incident);
                    return Err(Failure::Fatal);
                }
                Err(if retry {
                    Failure::Retry
                } else {
                    Failure::Fatal
                })
            }
        }
    }

    /// Advance the parent completion after its exact resident loan ends.
    /// The same cold task seat retains the final acknowledgement until the
    /// existing target lane accepts it or target teardown seals the lane.
    #[cfg(feature = "beam")]
    pub(crate) fn advance_selected_native_spawn(
        &mut self,
        pid: &DreamPid,
        environment: &crate::Environment,
    ) -> Option<std::thread::Result<bool>> {
        use crate::selected_native_spawn::{
            NativeSpawnFailure as Failure, NativeSpawnPhase as Phase, NativeSpawnPreparation,
        };
        use crate::task::PendingResidentMaterialization as Purpose;
        if self.resident_has_pending_owner_exit(pid) {
            return Some(Ok(false));
        }
        let generation = self
            .state
            .pid_directory_handle()
            .directory_generation(pid)?;
        let mut pending = self.with_beam_task_mut(pid, |task| {
            let Some(Purpose::NativeSpawn(pending)) =
                task.pending_resident_materialization.as_ref()
            else {
                return None;
            };
            if pending.generation != generation
                || (pending.call.is_some() && task.interp.ip != pending.resume_ip)
            {
                return None;
            }
            match task.pending_resident_materialization.take() {
                Some(Purpose::NativeSpawn(pending)) => Some(pending),
                _ => unreachable!("same native spawn task purpose"),
            }
        })??;
        // Resolve arbitrary factory runtime code while the original argument
        // graph is still retained by the same task purpose.
        let preparing = matches!(pending.phase, Phase::Preparation(_));
        let existing_name = if preparing {
            self.state
                .whereis_name(&AtomIndex::pack(pending.request.name.clone(), 0, 0))
        } else {
            None
        };
        let factory_source = if preparing && existing_name.is_none() {
            if let Some(factories) = environment.compiled_native_child_factories.get().cloned() {
                let runtime = {
                    let _caught = dreamvm_resources::CaughtDispatch::new();
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| factories.runtime()))
                };
                match runtime {
                    Ok(runtime) => Some((factories, runtime)),
                    Err(incident) => {
                        self.with_beam_task_mut(pid, |task| {
                            task.pending_resident_materialization
                                .set(Some(Purpose::NativeSpawn(pending)))
                        })
                        .expect("native factory runtime panic restores its original task");
                        return Some(Err(incident));
                    }
                }
            } else {
                None
            }
        } else {
            None
        };
        let phase = std::mem::replace(&mut pending.phase, Phase::Ready);
        match phase {
            Phase::Published(outcome) => {
                pending.phase = Phase::Published(outcome);
                let retired = pending.retire();
                if retired.is_ok() {
                    // The completed native call owns its executable continuation
                    // even after its pending holder has retired.
                    self.with_rescheduled_resident_mut(pid, |process| {
                        if process.status == ProcessStatus::Waiting {
                            process.status = ProcessStatus::Runnable;
                        }
                    });
                }
                return Some(retired.map(|()| true));
            }
            Phase::Preparation(arguments) => {
                if let Some(existing) = existing_name {
                    // Name precedence is observed before factory side effects.
                    // ChildPlan admission still requalifies races at publication.
                    pending.phase = Phase::Complete(Err(Failure::AlreadyStarted {
                        arguments,
                        owner: existing,
                    }));
                } else if let Some((factories, runtime)) = factory_source {
                    let directory = self.state.pid_directory_handle();
                    let key = LocalPidKey::validated(self.state.identity_domain(), pid)
                        .expect("exact original native child requester");
                    let spawner = crate::ResidentChildSpawner::new(
                        self.spawn_child_sender(),
                        pid.clone(),
                        key,
                        generation,
                        directory,
                    );
                    let completion = dreamvm_node_substrate::ResidentHostEffects::bind(
                        self.host_op_sender_for_resident(pid)
                            .expect("original requester ingress"),
                        pid.clone(),
                        generation,
                    );
                    pending.start(NativeSpawnPreparation {
                        arguments,
                        factories,
                        runtime,
                        spawner,
                        completion,
                    });
                } else {
                    // Keep the original graph through error publication and postlease retirement.
                    pending.phase = Phase::Complete(Err(Failure::Unavailable(arguments)));
                }
            }
            Phase::Running { mut result } => match result.try_recv() {
                Ok(outcome) => pending.phase = Phase::Complete(outcome),
                Err(tokio::sync::oneshot::error::TryRecvError::Empty) => {
                    pending.phase = Phase::Running { result }
                }
                Err(tokio::sync::oneshot::error::TryRecvError::Closed) => {
                    pending.phase = Phase::Complete(Err(Failure::Child(
                        crate::SelectedNativeChildFailure::Interrupted,
                    )))
                }
            },
            phase => pending.phase = phase,
        }
        if pending.ready_failure.is_none()
            && let Phase::Complete(Ok(claim)) = &mut pending.phase
            && let Err(error) = claim.prepare_selected_release()
        {
            pending.ready_failure = Some(error);
        }
        let mut selectable = false;
        if let Phase::Complete(outcome) = &pending.phase {
            if pending.output_plan.is_none() {
                let recipe = {
                    let _caught = dreamvm_resources::CaughtDispatch::new();
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        crate::selected_native_spawn::prepare_native_spawn_output(
                            outcome,
                            pending.ready_failure.as_ref(),
                            &pending.request,
                            environment
                                .bifs
                                .process_bif_table
                                .entry_view(
                                    pending
                                        .call
                                        .as_ref()
                                        .expect("original native call")
                                        .bif()
                                        .slot(),
                                )
                                .expect("original registered native BIF")
                                .arity as usize,
                        )
                    }))
                };
                let recipe = match recipe {
                    Ok(recipe) => recipe,
                    Err(incident) => {
                        self.with_beam_task_mut(pid, |task| {
                            task.pending_resident_materialization
                                .set(Some(Purpose::NativeSpawn(pending)))
                        })
                        .expect("native output panic restores its original task");
                        return Some(Err(incident));
                    }
                };
                match recipe {
                    Ok(recipe) => {
                        let (owned, plan) = recipe.into_parts();
                        pending.output_owned = Some(owned);
                        pending.output_plan = Some(plan);
                    }
                    Err(failure) => {
                        // The original outcome retains every graph owner. Temporary recipe clones retire offlease.
                        if let Err(incident) =
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(failure)))
                        {
                            self.with_beam_task_mut(pid, |task| {
                                task.pending_resident_materialization
                                    .set(Some(Purpose::NativeSpawn(pending)))
                            });
                            return Some(Err(incident));
                        }
                        selectable = true;
                    }
                }
            }
            selectable |= pending.output_plan.is_some();
        }
        self.with_beam_task_mut(pid, |task| {
            task.pending_resident_materialization
                .set(Some(Purpose::NativeSpawn(pending)))
        })
        .expect("native child purpose restores to its exact original task");
        if !selectable {
            let mut lease = self
                .residents
                .lease_pid(pid)
                .expect("native requester seat")
                .expect("live native requester");
            lease.process_mut().status = ProcessStatus::TrapWaiting;
            lease.finish_parked();
        }
        Some(Ok(selectable))
    }

    #[cfg(feature = "beam")]
    pub(crate) fn accept_selected_native_child_wake(
        &mut self,
        caller: DreamPid,
        generation: dreamvm_process::DirectoryGeneration,
        resume_ip: usize,
    ) {
        if self
            .state
            .pid_directory_handle()
            .directory_generation(&caller)
            != Some(generation)
        {
            return;
        }
        if let Ok(Some(mut lease)) = self.residents.lease_pid(&caller) {
            let accepted = lease.with_active_beam_state(|scope| {
                let (task, _encode_fenced, resident) = scope.into_parts();
                if resident.process().status != ProcessStatus::TrapWaiting || task.interp.ip != resume_ip { return false; }
                matches!(task.pending_resident_materialization.as_ref(),
                    Some(crate::task::PendingResidentMaterialization::NativeSpawn(pending))
                    if pending.generation == generation && pending.resume_ip == resume_ip
                    && matches!(pending.phase, crate::selected_native_spawn::NativeSpawnPhase::Running { .. }))
            }).unwrap_or(false);
            if accepted {
                lease.process_mut().status = ProcessStatus::Runnable;
                let _ = lease.finish_queued(false);
            } else {
                lease
                    .restore_origin()
                    .expect("rejected source-free native wake restores original seat");
            }
        }
    }

    #[cfg(feature = "beam")]
    pub(crate) fn advance_selected_local_spawn(
        &mut self,
        pid: &DreamPid,
        port_table: &mut dreamvm_port::PortTable,
    ) -> Option<std::thread::Result<bool>> {
        use crate::task::{
            PendingResidentLocalSpawnPhase as Phase,
            PendingResidentMaterialization as Materialization,
        };
        let mut pending = self.with_beam_task_mut(pid, |task| {
            if !matches!(
                task.pending_resident_materialization.as_ref(),
                Some(Materialization::LocalSpawn(_))
            ) {
                return None;
            }
            match task.pending_resident_materialization.take() {
                Some(Materialization::LocalSpawn(pending)) => Some(pending),
                _ => unreachable!("the exact local birth completion remains retained"),
            }
        })??;
        let phase = std::mem::replace(&mut pending.phase, Phase::Ready);
        let mut first = None;
        let complete = match phase {
            Phase::Published {
                mut receipt,
                mut traces,
            } => {
                let mut traces_complete = true;
                if let Some(trace) = traces.take() {
                    self.with_beam_task_mut(pid, |task| {
                        assert!(task.pending_resident_materialization.is_none());
                        task.pending_resident_materialization
                            .set(Some(Materialization::RootlessTrace(trace)));
                    })
                    .expect("postlease trace retains its parent task");
                    match self.advance_selected_rootless_trace(pid, port_table) {
                        Some(Ok(done)) => traces_complete = done,
                        Some(Err(incident)) => {
                            first = Some(incident);
                            traces_complete = false;
                        }
                        None => {
                            unreachable!("the installed rootless cohort retains its exact parent")
                        }
                    }
                    traces = self
                        .with_beam_task_mut(pid, |task| {
                            match task.pending_resident_materialization.take() {
                                Some(Materialization::RootlessTrace(trace)) => Some(trace),
                                _ => unreachable!(
                                    "the same rootless cohort returns before another slot"
                                ),
                            }
                        })
                        .expect("callbacks cannot withdraw their parent task");
                }
                if traces_complete && first.is_none() && receipt.try_release() {
                    if let Some(trace) = traces {
                        retain_first_panic(trace.retire(), &mut first);
                    }
                    retain_first_panic(
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(receipt))),
                        &mut first,
                    );
                    true
                } else {
                    pending.phase = Phase::Published { receipt, traces };
                    false
                }
            }
            Phase::CompletedRefusal(source) => {
                retain_first_panic(
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(source))),
                    &mut first,
                );
                true
            }
            Phase::Revoked { receipt, sources } => {
                retain_first_panic(sources.retire(), &mut first);
                retain_first_panic(
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(receipt))),
                    &mut first,
                );
                true
            }
            Phase::Ready => true,
            phase => {
                pending.phase = phase;
                false
            }
        };
        self.with_beam_task_mut(pid, |task| {
            assert!(task.pending_resident_materialization.is_none());
            task.pending_resident_materialization
                .set(Some(Materialization::LocalSpawn(pending)));
        })
        .expect("the completion returns to its exact parent task");
        Some(first.map_or(Ok(complete), Err))
    }

    /// Bind one admitted request once, before any outbound phase advances.
    #[cfg(feature = "beam")]
    #[doc(hidden)]
    pub fn bind_selected_dist_spawn_connection_epoch(
        &mut self,
        requester: &DreamPid,
        request_ref: &DreamRef,
        epoch: &dreamvm_term::VmNodeConnectionEpoch,
    ) -> SelectedDistSpawnConnectionBinding {
        use SelectedDistSpawnConnectionBinding as Binding;
        if self
            .state
            .dist_spawn_request_bound_elsewhere(requester, request_ref, epoch)
        {
            return Binding::Changed;
        }
        let binding = self
            .with_resident_mut(requester, |process| {
                let Some(state) = process
                    .rare_opt_mut()
                    .and_then(|rare| rare.dist_spawn_reply_state.get_mut(request_ref))
                else {
                    return Binding::Retired;
                };
                match state.connection_epoch.as_ref() {
                    Some(original) if original != epoch => Binding::Changed,
                    Some(_) => Binding::Bound,
                    None => {
                        state.connection_epoch = Some(epoch.clone());
                        Binding::Bound
                    }
                }
            })
            .unwrap_or(Binding::Retired);
        if binding == Binding::Bound {
            self.state
                .bind_dist_spawn_request_epoch(requester, request_ref, epoch);
        }
        binding
    }

    /// Install existing owner-lane endpoints before driving resident births.
    #[cfg(feature = "beam")]
    pub(crate) fn install_selected_beam_birth_routes(
        &mut self,
        routes: Arc<[crate::spawn_child::SelectedBeamBirthRoute]>,
    ) {
        assert!(self.beam_birth_routes.is_none());
        self.beam_birth_routes = Some(routes);
    }

    /// Clone the scheduler-thread child-spawn sender.
    #[must_use]
    pub fn spawn_child_sender(&self) -> crate::spawn_child::ChildRequestSender {
        let sender = crate::spawn_child::ChildRequestSender::new(
            self.spawn_child_tx.clone(),
            self.selected_ingress_gate.clone(),
        )
        .with_owner_wake(Arc::clone(&self.external_ingress_notify));
        match &self.scheduler_doorbell {
            Some(doorbell) => sender.with_doorbell(Arc::clone(doorbell)),
            None => sender,
        }
    }

    #[cfg(feature = "beam")]
    pub(crate) fn admit_selected_beam_birth(
        &mut self,
        source: crate::spawn_child::SelectedBeamBirthSource,
        sender: crate::spawn_child::ChildRequestSender,
    ) -> crate::spawn_child::SelectedBeamBirthReply {
        self.residents
            .admit_selected_beam_birth(&mut self.state, source, sender)
    }

    #[cfg(feature = "beam")]
    pub(crate) fn selected_beam_birth_gate_matches(
        &mut self,
        pid: &DreamPid,
        generation: dreamvm_process::DirectoryGeneration,
        gate: &crate::spawn_child::ChildDriveGate,
    ) -> bool {
        let Ok(Some(lease)) = self.residents.lease_pid(pid) else {
            return false;
        };
        let matches = lease.pending_child_gate_matches(
            pid,
            generation,
            crate::spawn_child::ChildExecutionKind::BeamIntent,
            gate,
        );
        let _ = lease.restore_origin();
        matches
    }

    #[cfg(feature = "beam")]
    pub(crate) fn release_selected_beam_birth(
        &mut self,
        pid: &DreamPid,
        generation: dreamvm_process::DirectoryGeneration,
        gate: &crate::spawn_child::ChildDriveGate,
        acknowledgement: &mut Option<crate::spawn_child::SelectedBeamBirthAcknowledgement>,
    ) -> bool {
        self.residents
            .release_selected_beam_birth(pid, generation, gate, acknowledgement)
            .expect("birth admission reserves spawn discovery before publication")
    }

    #[cfg(not(feature = "beam"))]
    pub(crate) fn release_child_startup_wait(
        &mut self,
        pid: &DreamPid,
        generation: dreamvm_process::DirectoryGeneration,
    ) -> bool {
        if self
            .state()
            .pid_directory_handle()
            .directory_generation(pid)
            != Some(generation)
        {
            return false;
        }
        let Some(fiber) = self.fibers.get_mut(pid) else {
            return false;
        };
        let park = std::mem::replace(&mut fiber.park, NativeFiberPark::Ready);
        match park {
            NativeFiberPark::StartupWaiting => {
                fiber.park = NativeFiberPark::StartupReleased;
                true
            }
            other => {
                fiber.park = other;
                false
            }
        }
    }

    pub(crate) fn take_one_spawn_child_request(&mut self) -> Option<SpawnChildRequest> {
        #[cfg(not(feature = "beam"))]
        {
            let Ok(request) = self.spawn_child_rx.try_recv() else {
                return None;
            };
            Some(request)
        }
        #[cfg(feature = "beam")]
        {
            loop {
                let request = if self.retained_spawn_child_request.is_some() {
                    self.retained_spawn_child_request
                        .take()
                        .expect("an observed child request stays owned")
                } else {
                    let Ok(request) = self.spawn_child_rx.try_recv() else {
                        return None;
                    };
                    request
                };
                let Some((pid, generation)) = request.beam_owner_target() else {
                    return Some(request);
                };
                let route = match self.state.pid_directory_handle().resolve_route(pid) {
                    Ok(route) if route.key().directory_generation() == generation => route,
                    _ => return Some(request),
                };
                let home = match route.state() {
                    dreamvm_process::ResolvedPidRouteState::Active { home }
                    | dreamvm_process::ResolvedPidRouteState::PendingSpawn { home } => home,
                    dreamvm_process::ResolvedPidRouteState::Moving { .. } => {
                        self.retained_spawn_child_request = Some(request);
                        return None;
                    }
                };
                if home == self.residents.home() {
                    if self.contains_resident(pid) {
                        return Some(request);
                    }
                    self.retained_spawn_child_request = Some(request);
                    return None;
                }
                let Some(route) = self
                    .beam_birth_routes
                    .as_ref()
                    .and_then(|routes| routes.get(home))
                else {
                    self.retained_spawn_child_request = Some(request);
                    return None;
                };
                if let Err(error) = route.sender.forward_admitted(request) {
                    self.retained_spawn_child_request = Some(error);
                    return None;
                }
            }
        }
    }

    /// Consume one exact owner-claimed startup close on the native scheduler.
    /// The selected terminal retains the ticket until the resident seat is
    /// closed; an encoded source enters the same FIFO reason holder as BEAM.
    #[cfg(not(feature = "beam"))]
    fn finish_native_selected_owner_child_close(
        &mut self,
        pid: &DreamPid,
        generation: DirectoryGeneration,
        close: crate::spawn_child::OwnerChildClose,
    ) {
        let (reason, ticket) = close.into_parts();
        let reason = match reason {
            crate::spawn_child::ChildCloseReason::Source(source) => {
                self.accept_selected_native_exit_source(
                    pid.clone(),
                    generation,
                    source,
                    Some((None, ticket)),
                );
                return;
            }
            reason => reason,
        };
        let terminal = self
            .select_claimed_startup_close_request(pid, generation, reason, &ticket)
            .expect("an exact claimed child close retains terminal authority");
        match terminal {
            ResidentTerminalStart::Ready(selected) => {
                self.finish_selected_resident_terminal(selected)
            }
            ResidentTerminalStart::Prepared(prepared) => {
                self.finish_prepared_selected_resident_terminal(prepared)
            }
            ResidentTerminalStart::Deferred | ResidentTerminalStart::Missing => {}
        }
    }

    /// Select one unclaimed close before its ticket can complete. A source
    /// keeps that ticket with the retained off-VM reason transaction.
    #[cfg(not(feature = "beam"))]
    fn finish_native_selected_child_close_request(
        &mut self,
        pid: DreamPid,
        generation: DirectoryGeneration,
        kind: crate::spawn_child::ChildExecutionKind,
        reason: crate::spawn_child::ChildCloseReason,
        ticket: Arc<crate::spawn_child::StartupCloseTicket>,
    ) {
        let terminal = match reason {
            crate::spawn_child::ChildCloseReason::Kill => self.select_owned_startup_close_request(
                &pid,
                generation,
                kind,
                dreamvm_process::SelectedStartupCloseReason::from_owned(OwnedTerm::portable_atom(
                    erly_symbols::Atom::known("killed"),
                )),
                &ticket,
            ),
            crate::spawn_child::ChildCloseReason::Owned(reason) => {
                self.select_owned_startup_close_request(&pid, generation, kind, reason, &ticket)
            }
            crate::spawn_child::ChildCloseReason::Source(source) => {
                self.accept_selected_native_exit_source(
                    pid,
                    generation,
                    source,
                    Some((Some(kind), ticket)),
                );
                return;
            }
        }
        .expect("an exact child close retains terminal authority");
        match terminal {
            ResidentTerminalStart::Ready(selected) => {
                self.finish_selected_resident_terminal(selected)
            }
            ResidentTerminalStart::Prepared(prepared) => {
                self.finish_prepared_selected_resident_terminal(prepared)
            }
            ResidentTerminalStart::Deferred | ResidentTerminalStart::Missing => {}
        }
    }

    #[cfg(not(feature = "beam"))]
    pub(crate) fn drain_spawn_requests(&mut self) -> bool {
        let mut progressed = false;

        let cleanup = self.spawn_child_sender();
        loop {
            let request = {
                let Some(request) = (!self.selected_host_op_cutoff_active())
                    .then(|| self.take_one_spawn_child_request())
                    .flatten()
                else {
                    break;
                };
                progressed = true;
                request
            };
            match request.into_kind() {
                crate::spawn_child::SpawnChildRequestKind::Admit(admit) => {
                    let crate::spawn_child::AdmitChildRequest {
                        opts,
                        builder,
                        runtime_receiver,
                        ready_link,
                        ready_link_witness,
                        requester,
                        reply,
                    } = *admit;
                    let Ok(reply) = reply.try_accept() else {
                        continue;
                    };
                    let ready_link = match crate::spawn_child::resolve_child_request_link(
                        self,
                        requester.as_deref(),
                        ready_link,
                        ready_link_witness,
                    ) {
                        Ok(ready_link) => ready_link,
                        Err(error) => {
                            let _ = reply.send(Err(Box::new(error)));
                            continue;
                        }
                    };
                    let mut admission = match crate::ChildAdmission::new(
                        self,
                        opts,
                        ready_link,
                        requester.as_deref(),
                    ) {
                        Ok(admission) => admission,
                        Err(error) => {
                            let _ = reply.send(Err(Box::new(error)));
                            continue;
                        }
                    };
                    let built = {
                        let _caught = dreamvm_resources::CaughtDispatch::new();
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            builder(&mut admission, runtime_receiver)
                        }))
                    };
                    let result = match built {
                        Ok(Ok(seat)) => admission.accept(seat, cleanup.clone()),
                        Ok(Err(error)) => {
                            admission.abort();
                            drop(admission);
                            Err(error)
                        }
                        Err(payload) => {
                            admission.abort();
                            drop(admission);
                            let message = payload
                                .downcast_ref::<&str>()
                                .map(|s| (*s).to_owned())
                                .or_else(|| payload.downcast_ref::<String>().cloned())
                                .unwrap_or_else(|| "non-string panic payload".to_owned());
                            let message =
                                dreamvm_resources::truncate_panic_message(&message).to_owned();
                            Err(Box::new(crate::ChildFactoryPanic::new(message))
                                as crate::ChildSpawnError)
                        }
                    };
                    if let Err(result) = reply.send(result)
                        && let Ok(receipt) = *result
                    {
                        let (pid, generation, close) = receipt.disarm_for_immediate_close();

                        self.finish_native_selected_owner_child_close(&pid, generation, close);
                    }
                }
                crate::spawn_child::SpawnChildRequestKind::Close {
                    retired_release,
                    pid,
                    generation,
                    kind,
                    reason,
                    ticket,
                } => {
                    let _retired_release = retired_release;
                    self.finish_native_selected_child_close_request(
                        pid, generation, kind, reason, ticket,
                    );
                    continue;
                }
                crate::spawn_child::SpawnChildRequestKind::Activate {
                    pid,
                    generation,
                    kind,
                    drive_gate,
                    runtime_slot,
                    reply,
                } => {
                    let mut owner_close = if reply.is_closed() {
                        runtime_slot
                            .claim_close_for_owner(crate::spawn_child::ChildCloseReason::Kill)
                    } else {
                        let result = match runtime_slot.run_while_armed(|| {
                            crate::spawn_child::activate_child(
                                self,
                                &pid,
                                generation,
                                kind,
                                &drive_gate,
                            )
                        }) {
                            Some(Ok(())) => Ok(crate::spawn_child::ChildActivationClaim::new(
                                pid.clone(),
                                generation,
                                kind,
                                drive_gate,
                                runtime_slot.clone(),
                            )),
                            Some(Err(_)) => Err(crate::ChildReadyError::ActivationFailed),
                            None => Err(crate::ChildReadyError::StartupTerminated),
                        };
                        let mut close = result
                            .is_err()
                            .then(|| {
                                runtime_slot.claim_close_for_owner(
                                    crate::spawn_child::ChildCloseReason::Kill,
                                )
                            })
                            .flatten();
                        match reply.send(result) {
                            Ok(()) => {}
                            Err(Ok(mut claim)) => {
                                close = claim.disarm_for_immediate_close().or(close);
                            }
                            Err(Err(_)) => {}
                        }
                        close
                    };
                    if let Some(close) = owner_close.take() {
                        self.finish_native_selected_owner_child_close(&pid, generation, close);
                    }
                }
                crate::spawn_child::SpawnChildRequestKind::ReleaseDrive {
                    pid,
                    generation,
                    kind,
                    drive_gate,
                } => {
                    if drive_gate.is_released() {
                        let _ = crate::spawn_child::release_child_drive(
                            self,
                            &pid,
                            generation,
                            kind,
                            &drive_gate,
                        );
                    } else if crate::spawn_child::child_drive_gate_matches(
                        self,
                        &pid,
                        generation,
                        kind,
                        &drive_gate,
                    ) {
                        let _ = cleanup.send(SpawnChildRequest::release_drive(
                            pid, generation, kind, drive_gate,
                        ));
                    }
                }
                release @ crate::spawn_child::SpawnChildRequestKind::ReleaseStartupWait {
                    ..
                } => {
                    let _ = crate::spawn_child::serve_child_startup_release(
                        self,
                        crate::SpawnChildRequest::from_kind(release),
                    );
                }
                crate::spawn_child::SpawnChildRequestKind::FinishReady {
                    pid,
                    generation,
                    link_to,
                    runtime_slot,
                    reply,
                } => {
                    if reply.is_closed() {
                        if let Some(close) = runtime_slot
                            .claim_close_for_owner(crate::spawn_child::ChildCloseReason::Kill)
                        {
                            self.finish_native_selected_owner_child_close(&pid, generation, close);
                        }
                        continue;
                    }
                    let mut terminal = crate::spawn_child::finish_child_ready(
                        self,
                        pid.clone(),
                        generation,
                        link_to,
                        runtime_slot,
                    );
                    if let Some(close) = terminal.take_failure_close() {
                        self.finish_native_selected_owner_child_close(&pid, generation, close);
                    }
                    if let Some(close) = terminal.acknowledge(reply) {
                        self.finish_native_selected_owner_child_close(&pid, generation, close);
                    }
                }
            }
        }
        progressed
    }

    /// Import one exact selected MFA intent into its unpublished child heap,
    /// seat its task, then publish the already-prepared external activation.
    #[cfg(feature = "beam")]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn activate_selected_pending_beam<'activation>(
        &mut self,
        pid: &DreamPid,
        expected_module: &AtomIndex,
        expected_function: &AtomIndex,
        expected_arity: usize,
        module: Arc<dreamvm_code_server::ActivatedExecutionModule>,
        callable: Option<dreamvm_code_server::CallableGenerationLease>,
        entry_ip: usize,
        activation: dreamvm_process::PendingSpawnActivation<'activation>,
        publish_external: impl FnOnce(
            dreamvm_process::PendingSpawnActivation<'activation>,
            &ProcessStatus,
        ),
    ) -> SelectedPendingBeamActivation {
        use dreamvm_gc::{
            ProcessRecoverableOwnedTermInstallFailure,
            ProcessRegionOwnedTermTermBuildPreparationFailure as PreparationFailure,
        };

        let (state, residents, absence) = match self.split_resident_gc_owner(pid) {
            Ok(parts) => parts,
            Err(_) => return SelectedPendingBeamActivation::Stale,
        };
        let term_lease = state.term_domain_lease();
        let state_roots = state.gc_root_authorities();
        let atom_table = state.atom_table();
        let Some(mut lease) = residents
            .lease_pending_activation(pid, &activation)
            .ok()
            .flatten()
        else {
            return SelectedPendingBeamActivation::Stale;
        };
        if lease.execution_kind() != ResidentExecutionKind::PendingSpawn {
            let _ = lease.restore_origin_pinned_activation(&activation);
            return SelectedPendingBeamActivation::Stale;
        }
        // Admit the final Task allocation before taking the intent or writing
        // its imported arguments. The successful commit only fills this exact
        // allocation; refusal leaves the pending birth unchanged.
        let mut task_storage = Vec::new();
        if task_storage.try_reserve_exact(1).is_err() || task_storage.capacity() != 1 {
            let _ = lease.restore_origin_pinned_activation(&activation);
            return SelectedPendingBeamActivation::Retry;
        }
        let mut claim = lease
            .claim_pending_beam_intent()
            .expect("an exact pending-spawn lease claims its current FIFO front");
        let intent = claim.take_intent();
        if let dreamvm_process::SpawnIntent::FastMfa {
            module: intent_module,
            function: intent_function,
            args: fast_args,
        } = intent
        {
            if &intent_module != expected_module
                || &intent_function != expected_function
                || fast_args.len() != expected_arity
            {
                claim.restore_intent(dreamvm_process::SpawnIntent::FastMfa {
                    module: intent_module,
                    function: intent_function,
                    args: fast_args,
                });
                drop(claim);
                let _ = lease.restore_origin_pinned_activation(&activation);
                return SelectedPendingBeamActivation::Stale;
            }
            let restored_status = claim.process().status.clone();
            if !matches!(
                restored_status,
                ProcessStatus::Created | ProcessStatus::Runnable | ProcessStatus::Suspended
            ) || claim.process().spawn_intent.is_some()
            {
                claim.restore_intent(dreamvm_process::SpawnIntent::FastMfa {
                    module: intent_module,
                    function: intent_function,
                    args: fast_args,
                });
                drop(claim);
                let _ = lease.restore_origin_pinned_activation(&activation);
                return SelectedPendingBeamActivation::Stale;
            }
            let inherited = claim.take_seq_trace();
            if inherited.is_none() && expected_arity <= 8 {
                let build = claim.with_heap_scope_pinned_activation(
                    &activation,
                    |_process, mut heap_scope, _store| {
                        let Some(mut interp) =
                            dreamvm_interp::ProcessImpl::prepare_selected_spawn_in_term_scope(
                                pid.clone(),
                                &heap_scope,
                                expected_arity,
                            )
                        else {
                            return SelectedPendingBeamBuild::Retry;
                        };
                        let mut direct_words = [heap_scope.nil(); 8];
                        for (slot, arg) in direct_words[..expected_arity]
                            .iter_mut()
                            .zip(fast_args.as_slice().iter())
                        {
                            *slot = match arg {
                                dreamvm_process::FastSpawnArg::Nil => heap_scope.nil(),
                                dreamvm_process::FastSpawnArg::EmptyTuple => {
                                    heap_scope.empty_tuple()
                                }
                                dreamvm_process::FastSpawnArg::Small(val) => {
                                    match heap_scope.small(*val) {
                                        Ok(w) => w,
                                        Err(_) => return SelectedPendingBeamBuild::Fatal,
                                    }
                                }
                                dreamvm_process::FastSpawnArg::Atom(atom) => {
                                    let Ok(atom_idx) = atom_table.intern(atom.as_str()) else {
                                        return SelectedPendingBeamBuild::Fatal;
                                    };
                                    match heap_scope.atom(&atom_idx) {
                                        Ok(w) => w,
                                        Err(_) => return SelectedPendingBeamBuild::Fatal,
                                    }
                                }
                                dreamvm_process::FastSpawnArg::LocalPid(local_pid) => {
                                    match heap_scope.local_pid(local_pid) {
                                        Ok(w) => w,
                                        Err(_) => return SelectedPendingBeamBuild::Fatal,
                                    }
                                }
                                dreamvm_process::FastSpawnArg::LocalZeroEnvFun(fun) => {
                                    match heap_scope.try_alloc_local_fun(
                                        dreamvm_term::LocalFunAllocationInput {
                                            module: fun.module.clone(),
                                            function: fun.function.clone(),
                                            creator: fun.creator.clone(),
                                            env: &[],
                                            new_uniq: fun.new_uniq,
                                            arity: fun.arity,
                                            fun_label: fun.fun_label,
                                            index: fun.index,
                                            old_index: fun.old_index,
                                            old_uniq: fun.old_uniq,
                                        },
                                    ) {
                                        Ok(Some(w)) => w,
                                        Ok(None)
                                        | Err(
                                            RegionSetTermBuildRejection::Allocation
                                            | RegionSetTermBuildRejection::Capacity
                                            | RegionSetTermBuildRejection::EncodeFenced,
                                        ) => return SelectedPendingBeamBuild::Retry,
                                        Err(_) => return SelectedPendingBeamBuild::Fatal,
                                    }
                                }
                            };
                        }
                        interp
                            .with_selected_spawn_argument_slots(expected_arity, |slots| {
                                slots.copy_from_slice(&direct_words[..expected_arity]);
                            })
                            .expect(
                                "selected spawn register capacity was reserved before source transit",
                            );
                        interp.ip = entry_ip;
                        SelectedPendingBeamBuild::Ready {
                            interp,
                            literal_area_admissions:
                                dreamvm_gc::ProcessLiteralAreaAdmissionCustody::Empty,
                            retirement_incident: false,
                        }
                    },
                );
                return match build {
                    SelectedPendingBeamBuild::Retry => {
                        claim.restore_intent(dreamvm_process::SpawnIntent::FastMfa {
                            module: intent_module,
                            function: intent_function,
                            args: fast_args,
                        });
                        drop(claim);
                        let _ = lease.restore_origin_pinned_activation(&activation);
                        SelectedPendingBeamActivation::Retry
                    }
                    SelectedPendingBeamBuild::Fatal => {
                        drop(fast_args);
                        claim.commit_taskless();
                        lease.finish_parked_pinned_activation(&activation);
                        SelectedPendingBeamActivation::Fatal
                    }
                    SelectedPendingBeamBuild::Ready {
                        mut interp,
                        literal_area_admissions,
                        retirement_incident,
                    } => {
                        drop(fast_args);
                        if let Some(callable) = callable {
                            interp
                                .seed_callable_dispatch_module(Arc::clone(&module), callable)
                                .expect("fresh spawn retains its exact admitted generation");
                        }
                        let arity = u32::try_from(expected_arity)
                            .expect("a loaded BEAM arity fits the bytecode arity field");
                        if claim.process().initial_call.is_none() {
                            claim.process_mut().initial_call =
                                Some((intent_module, intent_function, arity));
                        }
                        claim.process_mut().status = if claim.process().has_suspend_hold() {
                            ProcessStatus::Suspended
                        } else {
                            ProcessStatus::Runnable
                        };
                        let task = Task::new(pid.clone(), interp, module);
                        claim.commit(crate::resident_store::BeamTaskOwner::refill(
                            task_storage,
                            task,
                        ));
                        drop(literal_area_admissions);
                        publish_external(activation, &lease.process().status);
                        if lease.process().status == ProcessStatus::Suspended {
                            lease.finish_parked();
                        } else {
                            let _ = lease.finish_queued(true);
                        }
                        SelectedPendingBeamActivation::Activated {
                            retirement_incident,
                        }
                    }
                };
            }
            claim.restore_seq_trace(inherited);
            claim.restore_intent(dreamvm_process::SpawnIntent::FastMfa {
                module: intent_module,
                function: intent_function,
                args: fast_args,
            });
            drop(claim);
            let _ = lease.restore_origin_pinned_activation(&activation);
            return SelectedPendingBeamActivation::Stale;
        }
        let dreamvm_process::SpawnIntent::Mfa {
            module: intent_module,
            function: intent_function,
            mut args,
        } = intent
        else {
            claim.restore_intent(intent);
            drop(claim);
            let _ = lease.restore_origin_pinned_activation(&activation);
            return SelectedPendingBeamActivation::Stale;
        };
        if &intent_module != expected_module
            || &intent_function != expected_function
            || args.len() != expected_arity
        {
            claim.restore_intent(dreamvm_process::SpawnIntent::Mfa {
                module: intent_module,
                function: intent_function,
                args,
            });
            drop(claim);
            let _ = lease.restore_origin_pinned_activation(&activation);
            return SelectedPendingBeamActivation::Stale;
        }
        let restored_status = claim.process().status.clone();
        if !matches!(
            restored_status,
            ProcessStatus::Created | ProcessStatus::Runnable | ProcessStatus::Suspended
        ) || claim.process().spawn_intent.is_some()
        {
            claim.restore_intent(dreamvm_process::SpawnIntent::Mfa {
                module: intent_module,
                function: intent_function,
                args,
            });
            drop(claim);
            let _ = lease.restore_origin_pinned_activation(&activation);
            return SelectedPendingBeamActivation::Stale;
        }

        let mut inherited = claim.take_seq_trace();
        let fast_inline_args = inherited.is_none()
            && expected_arity <= 8
            && args.iter().all(|arg| {
                arg.as_portable_small().is_some()
                    || arg.is_portable_nil()
                    || arg.is_portable_empty_tuple()
                    || arg.as_portable_atom().is_some()
            });
        let mut plan = if fast_inline_args {
            None
        } else if inherited.is_some() {
            let extended = expected_arity.checked_add(1);
            let prepared = extended
                .ok_or(RegionSetTermBuildRejection::Capacity)
                .and_then(|count| {
                    PreparedTermBuildPlan::build(count, move |builder, roots| {
                        let mut arguments = Vec::new();
                        arguments
                            .try_reserve_exact(expected_arity)
                            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                        for ordinal in 0..expected_arity {
                            let root = roots
                                .get(ordinal)
                                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                            arguments.push(builder.existing(root)?);
                        }
                        let arguments = builder.tuple(&arguments)?;
                        let label = builder.existing(
                            roots
                                .get(expected_arity)
                                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                        )?;
                        let pair = builder.tuple(&[arguments, label])?;
                        builder.select_result(pair)
                    })
                });
            match prepared {
                Ok(prepared) if args.try_reserve_exact(1).is_ok() => Some(prepared),
                Ok(_) | Err(_) => {
                    claim.restore_seq_trace(inherited);
                    claim.restore_intent(dreamvm_process::SpawnIntent::Mfa {
                        module: intent_module,
                        function: intent_function,
                        args,
                    });
                    drop(claim);
                    let _ = lease.restore_origin_pinned_activation(&activation);
                    return SelectedPendingBeamActivation::Retry;
                }
            }
        } else {
            let prepared = PreparedTermBuildPlan::build(expected_arity, move |builder, roots| {
                let mut arguments = Vec::new();
                arguments
                    .try_reserve_exact(expected_arity)
                    .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                for ordinal in 0..expected_arity {
                    let root = roots
                        .get(ordinal)
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                    arguments.push(builder.existing(root)?);
                }
                let arguments = builder.tuple(&arguments)?;
                builder.select_result(arguments)
            });
            match prepared {
                Ok(prepared) => Some(prepared),
                Err(_) => {
                    claim.restore_intent(dreamvm_process::SpawnIntent::Mfa {
                        module: intent_module,
                        function: intent_function,
                        args,
                    });
                    drop(claim);
                    let _ = lease.restore_origin_pinned_activation(&activation);
                    return SelectedPendingBeamActivation::Retry;
                }
            }
        };
        let inherited_counters = inherited.as_ref().map(|token| token.counters);
        let mut inherited_metadata = inherited.take().map(|token| {
            args.push(token.label);
            token.metadata
        });
        let mut owned = Some(args);
        let build = claim.with_heap_scope_pinned_activation(
            &activation,
            |process, mut heap_scope, store| {
                let Some(mut interp) =
                    dreamvm_interp::ProcessImpl::prepare_selected_spawn_in_term_scope(
                        pid.clone(),
                        &heap_scope,
                        expected_arity,
                    )
                else {
                    return SelectedPendingBeamBuild::Retry;
                };
                if inherited_metadata.is_some()
                    && process.prepare_selected_seq_trace_default().is_err()
                {
                    return SelectedPendingBeamBuild::Retry;
                }
                if fast_inline_args {
                    let mut direct_words = [heap_scope.nil(); 8];
                    let args = owned
                        .as_ref()
                        .expect("fast inline spawn retains its argument vector");
                    for (slot, arg) in direct_words[..expected_arity].iter_mut().zip(args.iter()) {
                        *slot = if let Some(small) = arg.as_portable_small() {
                            match heap_scope.small(small) {
                                Ok(w) => w,
                                Err(_) => return SelectedPendingBeamBuild::Fatal,
                            }
                        } else if arg.is_portable_nil() {
                            heap_scope.nil()
                        } else if arg.is_portable_empty_tuple() {
                            heap_scope.empty_tuple()
                        } else if let Some(atom) = arg.as_portable_atom() {
                            let atom_idx = match atom_table.intern(atom.as_str()) {
                                Ok(idx) => idx,
                                Err(_) => return SelectedPendingBeamBuild::Fatal,
                            };
                            match heap_scope.atom(&atom_idx) {
                                Ok(w) => w,
                                Err(_) => return SelectedPendingBeamBuild::Fatal,
                            }
                        } else {
                            return SelectedPendingBeamBuild::Fatal;
                        };
                    }
                    let _ = owned.take();
                    interp
                        .with_selected_spawn_argument_slots(expected_arity, |slots| {
                            slots.copy_from_slice(&direct_words[..expected_arity]);
                        })
                        .expect(
                            "selected spawn register capacity was reserved before source transit",
                        );
                    interp.ip = entry_ip;
                    return SelectedPendingBeamBuild::Ready {
                        interp,
                        literal_area_admissions:
                            dreamvm_gc::ProcessLiteralAreaAdmissionCustody::Empty,
                        retirement_incident: false,
                    };
                }
                let root_plan = RootCountPlan::taskless(process);
                let authorities = TasklessResidentRootAuthorities {
                    state: state_roots,
                    store,
                };
                let scope = RootScope::split_taskless(
                    process,
                    authorities,
                    TasklessNativeOwnerAuthority { absence },
                );
                let inventory = RunningRootInventory::new(scope, root_plan);
                let mut retained_zero_roots = None;
                let installer = match heap_scope.prepare_guarded_owned_term_term_build(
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
                ) {
                    Ok(installer) => installer,
                    Err(
                        PreparationFailure::Inventory(_)
                        | PreparationFailure::RootScratchAllocationFailure
                        | PreparationFailure::EncodeFenced,
                    ) => return SelectedPendingBeamBuild::Retry,
                    Err(PreparationFailure::TermDomain(_) | PreparationFailure::Build(_)) => {
                        return SelectedPendingBeamBuild::Fatal;
                    }
                };
                let commit = match installer.install_recoverable() {
                    Ok(commit) => commit,
                    Err(ProcessRecoverableOwnedTermInstallFailure {
                        owned: retry_owned,
                        plan: retry_plan,
                        failure: _,
                    }) => {
                        owned = Some(retry_owned);
                        plan = Some(retry_plan);
                        return SelectedPendingBeamBuild::Retry;
                    }
                };
                let (built, _objects, _words, retirement_incident) = commit.into_parts();
                let (built, label) = if inherited_metadata.is_some() {
                    match heap_scope.split_built_pair(built) {
                        Ok([arguments, label]) => (arguments, Some(label)),
                        Err(_) => return SelectedPendingBeamBuild::Fatal,
                    }
                } else {
                    (built, None)
                };
                let projection = interp
                    .with_selected_spawn_argument_slots(expected_arity, |slots| {
                        heap_scope.unpack_built_tuple_into_slice(built, slots)
                    })
                    .expect("selected spawn register capacity was reserved before source transit");
                drop(retained_zero_roots);
                let literal_area_admissions = match projection {
                    Ok(admissions) => admissions,
                    Err(_) => return SelectedPendingBeamBuild::Fatal,
                };
                if let Some(label) = label {
                    let metadata = inherited_metadata
                        .take()
                        .expect("one imported child label retains its exact metadata");
                    let received =
                        matches!(inherited_counters,
                    Some(crate::resident_store::PendingBeamSeqTraceCounters::DistributedSpawn))
                        .then(|| metadata.clone());
                    process.commit_selected_spawn_seq_trace(label, metadata, heap_scope.nil());
                    if let Some(received) = received {
                        // The wire token keeps its original LastCnt, while the
                        // consumed argument receive advances the child's counters.
                        process.commit_selected_spawn_reply_counters(&received);
                    }
                }
                interp.ip = entry_ip;
                SelectedPendingBeamBuild::Ready {
                    interp,
                    literal_area_admissions,
                    retirement_incident,
                }
            },
        );

        match build {
            SelectedPendingBeamBuild::Retry => {
                let mut args = owned.expect("a retry retains every selected spawn argument");
                let token = inherited_metadata.take().map(|metadata| {
                    crate::resident_store::PendingBeamSeqTrace {
                        label: args
                            .pop()
                            .expect("a retry retains the appended inherited label"),
                        metadata,
                        counters: inherited_counters
                            .expect("a retained label keeps its counter purpose"),
                    }
                });
                claim.restore_seq_trace(token);
                drop(plan);
                claim.restore_intent(dreamvm_process::SpawnIntent::Mfa {
                    module: intent_module,
                    function: intent_function,
                    args,
                });
                drop(claim);
                let _ = lease.restore_origin_pinned_activation(&activation);
                SelectedPendingBeamActivation::Retry
            }
            SelectedPendingBeamBuild::Fatal => {
                if let Some(incident) =
                    retire_selected_send_values((owned, plan, inherited_metadata))
                {
                    crate::host_attachment::retire_panic_contained(incident);
                    report_running_resident_stateless_build_retirement(
                        true,
                        "spawn inherited source refusal",
                    );
                }
                claim.commit_taskless();
                lease.finish_parked_pinned_activation(&activation);
                SelectedPendingBeamActivation::Fatal
            }
            SelectedPendingBeamBuild::Ready {
                mut interp,
                literal_area_admissions,
                retirement_incident,
            } => {
                if let Some(callable) = callable {
                    interp
                        .seed_callable_dispatch_module(Arc::clone(&module), callable)
                        .expect("fresh spawn retains its exact admitted generation");
                }
                debug_assert!(owned.is_none());
                debug_assert!(plan.is_none());
                let arity = u32::try_from(expected_arity)
                    .expect("a loaded BEAM arity fits the bytecode arity field");
                if claim.process().initial_call.is_none() {
                    claim.process_mut().initial_call =
                        Some((intent_module, intent_function, arity));
                }
                claim.process_mut().status = if claim.process().has_suspend_hold() {
                    ProcessStatus::Suspended
                } else {
                    ProcessStatus::Runnable
                };
                let task = Task::new(pid.clone(), interp, module);
                claim.commit(crate::resident_store::BeamTaskOwner::refill(
                    task_storage,
                    task,
                ));
                drop(literal_area_admissions);
                publish_external(activation, &lease.process().status);
                if lease.process().status == ProcessStatus::Suspended {
                    lease.finish_parked();
                } else {
                    let _ = lease.finish_queued(true);
                }
                SelectedPendingBeamActivation::Activated {
                    retirement_incident,
                }
            }
        }
    }

    /// Admit one bare resident under this owner, panicking at the `+P` limit.
    ///
    /// This is the low-level admission a composition test uses when it wants a
    /// resident and nothing else: no task, no execution payload, no host, no
    /// placement. Production admission reserves and publishes instead, because
    /// it must seat execution and publish the directory cell in the same
    /// transaction that takes `+P`.
    #[cfg(any(test, feature = "beam"))]
    pub(crate) fn spawn_resident(&mut self, opts: SpawnOpts) -> DreamPid {
        self.try_spawn_resident(opts)
            .expect("test resident admission")
    }

    /// Admit one bare resident under this owner, enforcing the `+P` limit.
    ///
    /// The fallible counterpart of [`Self::spawn_resident`], for a test that
    /// drives the limit itself.
    #[cfg(any(test, feature = "beam"))]
    pub(crate) fn try_spawn_resident(
        &mut self,
        opts: SpawnOpts,
    ) -> Result<DreamPid, dreamvm_process::SpawnLimitError> {
        #[cfg(feature = "beam")]
        let scheduler_count = self.vm_registries.as_ref().map_or(1, |vm| {
            vm.total_schedulers
                .load(std::sync::atomic::Ordering::Relaxed)
        });
        #[cfg(not(feature = "beam"))]
        let scheduler_count = 1;
        if opts.scheduler_binding.is_some_and(|binding| {
            binding.get() > scheduler_count || binding.get() != self.residents.home() + 1
        }) {
            return Err(dreamvm_process::SpawnLimitError);
        }
        #[cfg(feature = "beam")]
        let _scope = self.vm_registries.as_ref().map(|vm| {
            vm.memory_accounting
                .context(dreamvm_alloc::AllocationCategory::Processes)
                .enter()
        });
        let reserved = self
            .state
            .reserve_direct_process(opts, self.residents.home())?;
        let (candidate, mut publication) = reserved
            .into_runtime_admission()
            .map_err(|_| dreamvm_process::SpawnLimitError)?;
        let pid = candidate.pid().clone();
        let seat = self
            .residents
            .prepare_runtime_seat(
                candidate,
                &publication,
                ResidentExecution::Active(ActiveExecution::Taskless),
                InitialMembership::Parked,
            )
            .map_err(|_| dreamvm_process::SpawnLimitError)?;
        if !seat.install().try_publish(&mut publication) {
            return Err(dreamvm_process::SpawnLimitError);
        }
        Ok(pid)
    }

    /// Detach proc_lib's inherited ancestry from the actual requester heap.
    pub(crate) fn child_startup_ancestors(
        &mut self,
        pid: &DreamPid,
    ) -> Result<OwnedTerm, crate::spawn_child::ChildAdmissionError> {
        use crate::spawn_child::ChildAdmissionError as Error;
        fn detach(
            dictionary: &dreamvm_term::ResidentProcessDictionary,
            heap: &mut dreamvm_gc::ProcessTermScope<'_>,
            term_lease: &dreamvm_term::SchedulerTermLease,
            retirement: &mut Option<dreamvm_gc::ProcessOwnedTermCohortDetachCancellation>,
        ) -> Result<OwnedTerm, Error> {
            let mut pairs = Vec::new();
            pairs
                .try_reserve_exact(dictionary.len())
                .map_err(|_| Error::StartupMetadata)?;
            heap.visit_process_dictionary_pairs(dictionary, |_, key, value| {
                pairs.push((key, value));
                Ok::<_, core::convert::Infallible>(())
            })
            .map_err(|_| Error::StartupMetadata)?;
            for (key, value) in pairs {
                let matches = heap
                    .with_term_ref(key, |term| term.atom_name_is("$ancestors"))
                    .map_err(|_| Error::StartupMetadata)?
                    .map_err(|_| Error::StartupMetadata)?;
                if matches {
                    let class = heap
                        .with_term_ref(value, |term| term.class())
                        .map_err(|_| Error::StartupMetadata)?
                        .map_err(|_| Error::StartupMetadata)?;
                    return if matches!(
                        class,
                        dreamvm_term::LexicalTermClass::Nil
                            | dreamvm_term::LexicalTermClass::ListCell
                    ) {
                        heap.detach_owned_term(term_lease, value, retirement)
                            .result
                            .map_err(|_| Error::StartupMetadata)
                    } else {
                        Ok(OwnedTerm::portable_nil())
                    };
                }
            }
            Ok(OwnedTerm::portable_nil())
        }
        fn finish_detach(
            result: Result<OwnedTerm, Error>,
            retirement: Option<dreamvm_gc::ProcessOwnedTermCohortDetachCancellation>,
        ) -> Result<OwnedTerm, Error> {
            if retirement.is_some_and(|cancellation| cancellation.retire().is_err()) {
                return Err(Error::StartupMetadata);
            }
            result
        }
        let generation = self
            .state
            .pid_directory_handle()
            .directory_generation(pid)
            .ok_or(Error::RequesterGone)?;
        self.release_runtime_host_gate_for_effect(pid, generation);
        #[cfg(feature = "beam")]
        if let Some((directory, key)) = self.host_attachments.active_identity(pid) {
            let (state, residents, _owner) = self
                .split_rust_host_gc_owner(pid, directory, RustHostEffectPurpose::Live)
                .map_err(|_| Error::RequesterGone)?;
            let mut lease = residents
                .lease_pid(pid)
                .map_err(|_| Error::RequesterGone)?
                .ok_or(Error::RequesterGone)?;
            let mut retirement = None;
            let result = lease
                .with_rust_host_gc_scope(key, |process, mut heap, _store| {
                    match process.native_process_dictionary() {
                        Some(dictionary) => detach(
                            dictionary,
                            &mut heap,
                            state.term_domain_lease(),
                            &mut retirement,
                        ),
                        None => Ok(OwnedTerm::portable_nil()),
                    }
                })
                .map_err(|_| Error::StartupMetadata)
                .and_then(core::convert::identity);
            let restored = lease.restore_origin();
            let result = finish_detach(result, retirement);
            restored.map_err(|_| Error::RequesterGone)?;
            return result;
        }
        #[cfg(feature = "beam")]
        {
            let (state, residents, _absence) = self
                .split_resident_gc_owner(pid)
                .map_err(|_| Error::RequesterGone)?;
            let mut lease = residents
                .lease_pid(pid)
                .map_err(|_| Error::RequesterGone)?
                .ok_or(Error::RequesterGone)?;
            let mut retirement = None;
            let result = lease
                .with_active_beam(|scope| {
                    let (task, mut heap, _store, _resident) = scope.into_parts();
                    detach(
                        task.interp.process_dictionary_for_home(),
                        &mut heap,
                        state.term_domain_lease(),
                        &mut retirement,
                    )
                })
                .map_err(|_| Error::StartupMetadata)
                .and_then(core::convert::identity);
            let restored = lease.restore_origin();
            let result = finish_detach(result, retirement);
            restored.map_err(|_| Error::RequesterGone)?;
            result
        }
        #[cfg(not(feature = "beam"))]
        {
            let state = &self.state;
            let mut lease = self
                .residents
                .lease_pid(pid)
                .map_err(|_| Error::RequesterGone)?
                .ok_or(Error::RequesterGone)?;
            let mut retirement = None;
            let result = lease
                .with_native_selected_action_gc_scope(|process, mut heap, _store, _action| {
                    match process.native_process_dictionary() {
                        Some(dictionary) => detach(
                            dictionary,
                            &mut heap,
                            state.term_domain_lease(),
                            &mut retirement,
                        ),
                        None => Ok(OwnedTerm::portable_nil()),
                    }
                })
                .map_err(|_| Error::StartupMetadata)
                .and_then(core::convert::identity);
            let restored = lease.restore_origin();
            let result = finish_detach(result, retirement);
            restored.map_err(|_| Error::RequesterGone)?;
            result
        }
    }

    /// Commit one reply-producing refusal with its original node-attributed
    /// trace events prepared before the existing reply-seat publication.
    #[cfg(feature = "beam")]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn commit_selected_inbound_dist_spawn_rejection(
        &mut self,
        admission: dreamvm_process::SelectedDistSpawnReplyAdmission,
        peer_node: erly_symbols::NodeName,
        parent: DreamPid,
        reference: DreamRef,
        reason: erly_symbols::Atom,
        trace: Option<&SelectedInboundDistSpawnTraceRoles>,
    ) -> Result<(), SelectedInboundExitRoleBuildFailure> {
        use SelectedInboundExitRoleBuildFailure as Failure;
        let prepared = if let Some(trace) = trace {
            let Some(vm) = self.vm_registries.as_deref() else {
                return Err(Failure::Fatal);
            };
            let receiver = dreamvm_resources::SeqTraceSender::Node(
                self.state.identity_domain().wire_identity().atom().clone(),
            );
            match prepare_selected_inbound_dist_spawn_trace(
                &mut self.state,
                vm,
                trace,
                receiver,
                &parent,
                &reference,
                Err(&reason),
                None,
            ) {
                Ok(prepared) => Some(prepared),
                Err(dreamvm_interp::ResidentStatelessBifFailure::HolderAllocation) => {
                    return Err(Failure::Retry);
                }
                Err(_) => return Err(Failure::Fatal),
            }
        } else {
            None
        };
        let (events, trace_token) = match prepared {
            Some(prepared) => (Some(prepared.events), Some(prepared.reply_token)),
            None => (None, None),
        };
        let reply = admission.fill(dreamvm_process::PendingDistSpawnReply {
            peer_node,
            to: parent,
            request_id: reference,
            result: None,
            error_reason: reason,
            link_setup: false,
            monitor_setup: false,
            trace_token,
        });
        self.state.commit_selected_dist_spawn_reply(reply);
        if let Some(events) = events {
            let incident = self
                .with_resident_owner(|owner| {
                    publish_selected_relationship_trace(owner, None, events)
                })
                .err();
            if let Some(incident) = incident {
                crate::host_attachment::retire_panic_contained(incident);
                return Err(Failure::Fatal);
            }
        }
        Ok(())
    }

    /// Publish one configured inbound distributed-spawn child and its
    /// allocation-complete reply seat through the same owner transaction.
    #[cfg(feature = "beam")]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn admit_selected_dist_spawn_child(
        &mut self,
        opts: SpawnOpts,
        intent: dreamvm_process::SpawnIntent,
        peer_node: erly_symbols::NodeName,
        remote_parent: DreamPid,
        group_leader: DreamPid,
        request_ref: DreamRef,
        link: bool,
        monitor: bool,
        reply: dreamvm_process::SelectedDistSpawnReplyAdmission,
        trace: Option<(&SelectedInboundDistSpawnTraceRoles, &OwnedTerm)>,
    ) -> Result<DreamPid, crate::resident_store::SelectedDistSpawnAdmissionFailure> {
        let vm = self.vm_registries.clone();
        self.with_resident_owner(|owner| {
            owner.admit_selected_dist_spawn_child(
                opts,
                intent,
                peer_node,
                remote_parent,
                group_leader,
                request_ref,
                link,
                monitor,
                reply,
                trace,
                vm.as_deref(),
            )
        })
    }

    /// Retire child-side distributed-spawn relationships after its reply lost
    /// the peer before frame installation.
    #[cfg(feature = "beam")]
    pub(crate) fn rollback_selected_dist_spawn_reply(
        &mut self,
        child: &DreamPid,
        remote_parent: &DreamPid,
        request_ref: &DreamRef,
        link: bool,
        monitor: bool,
    ) {
        let _ = self.with_resident_mut(child, |process| {
            process.rollback_selected_dist_spawn_relationships(
                remote_parent,
                request_ref,
                link,
                monitor,
            );
        });
    }
}
