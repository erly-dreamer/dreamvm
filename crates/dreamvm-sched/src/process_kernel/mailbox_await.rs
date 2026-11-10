//! Rust-side mailbox await: preparation, install and drive.

use crate::process_kernel::*;

#[cfg(feature = "beam")]
impl<'scope> ActiveBeamKernelResidentScope<'scope> {
    /// Admit one selected `dreamvm_native:get_state` mailbox await before its
    /// common send becomes visible. Every refusal reconstructs the seed with
    /// the same lexical call, recipe, alias, monitor, and timeout identities.
    pub(crate) fn prepare_running_selected_mailbox_await_start(
        &mut self,
        pending: crate::task::PendingResidentMailboxAwaitSeed,
    ) -> RunningResidentMailboxAwaitStartSettlement {
        use crate::task::{
            PendingResidentMailboxAwaitMonitor as Monitor, PendingResidentMailboxAwaitSeed as Seed,
            PendingResidentMailboxAwaitStart, PendingResidentSend,
        };
        use dreamvm_process::{DistMonitorTarget, PendingDistDemonitor, PendingDistMonitor};

        let (
            call,
            target,
            timeout_ms,
            recipe,
            reply_alias,
            monitor_ref,
            timeout_ref,
            timeout_deadline,
        ) = pending.into_parts();
        let retry = |call, target, recipe| {
            RunningResidentMailboxAwaitStartSettlement::Retry(Seed::new(
                call,
                target,
                timeout_ms,
                recipe,
                reply_alias.clone(),
                monitor_ref.clone(),
                timeout_ref.clone(),
                timeout_deadline,
            ))
        };
        let caller = self.process().pid.clone();
        if target == caller
            || reply_alias.local_parts(self.identity_domain()).is_none()
            || monitor_ref.local_parts(self.identity_domain()).is_none()
        {
            drop((call, recipe));
            return RunningResidentMailboxAwaitStartSettlement::Fatal;
        }

        let envelope_source = SelectedMailboxAwaitEnvelope {
            caller: caller.clone(),
            reply_alias: reply_alias.clone(),
        };
        let envelope = match dreamvm_nif::EncodeRecipe::try_from_borrowed(&envelope_source) {
            Ok(envelope) => envelope,
            Err(failure) => {
                let (roles, _rejection, incident) = failure.into_parts();
                let retirement = retire_selected_send_values(roles);
                if let Some(incident) = incident {
                    crate::host_attachment::retire_panic_contained(incident);
                }
                if retirement.is_none() {
                    return retry(call, target, recipe);
                }
                if let Some(incident) = retirement {
                    crate::host_attachment::retire_panic_contained(incident);
                }
                drop((call, recipe));
                return RunningResidentMailboxAwaitStartSettlement::Fatal;
            }
        };

        let alias = match self
            .context
            .state
            .reserve_selected_process_alias(reply_alias.clone(), caller.clone())
        {
            Ok(alias) => alias,
            Err(_) => {
                drop(envelope);
                return retry(call, target, recipe);
            }
        };
        if self
            .process_mut()
            .try_reserve_selected_process_monitor_origin()
            .is_err()
        {
            drop((alias, envelope));
            return retry(call, target, recipe);
        }

        let remote = target.local_parts(self.identity_domain()).is_none();
        let disconnected = remote && !self.context.state.has_distribution_identity();
        let noproc = if !remote {
            match self.prepare_running_selected_fiber_monitor_noproc(&caller, &monitor_ref, &target)
            {
                Ok(delivery) => Some(delivery),
                Err(SelectedFiberRelationshipPreparationFailure::Retry) => {
                    drop((alias, envelope));
                    return retry(call, target, recipe);
                }
                Err(SelectedFiberRelationshipPreparationFailure::Fatal) => {
                    drop((alias, envelope, call, recipe));
                    return RunningResidentMailboxAwaitStartSettlement::Fatal;
                }
            }
        } else {
            None
        };

        let monitor = if !remote {
            let target_reservation = self.context.write_process(&target, |process| {
                process.map(|process| process.try_reserve_selected_process_monitor_target(false))
            });
            match target_reservation {
                Some(Ok(())) => Monitor::Resident { noproc },
                Some(Err(_)) => {
                    drop((noproc, alias, envelope));
                    return retry(call, target, recipe);
                }
                None => {
                    let monitor_route =
                        match self.context.state.prepare_resident_delivery_route(&target) {
                            Ok(route) => route,
                            Err(()) => {
                                drop((noproc, alias, envelope));
                                return retry(call, target, recipe);
                            }
                        };
                    let demonitor_route =
                        match self.context.state.prepare_resident_delivery_route(&target) {
                            Ok(route) => route,
                            Err(()) => {
                                drop((monitor_route, noproc, alias, envelope));
                                return retry(call, target, recipe);
                            }
                        };
                    let monitor = match monitor_route {
                        Some(route) => match route
                            .prepare_process_monitor(monitor_ref.clone(), caller.clone())
                        {
                            Ok(delivery) => Some(delivery),
                            Err(()) => {
                                drop((demonitor_route, noproc, alias, envelope));
                                return retry(call, target, recipe);
                            }
                        },
                        None => None,
                    };
                    let demonitor = match demonitor_route {
                        Some(route) => match route.prepare_process_demonitor(monitor_ref.clone()) {
                            Ok(delivery) => Some(delivery),
                            Err(()) => {
                                drop((monitor, noproc, alias, envelope));
                                return retry(call, target, recipe);
                            }
                        },
                        None => None,
                    };
                    Monitor::Routed {
                        monitor,
                        demonitor,
                        noproc,
                    }
                }
            }
        } else {
            if erly_symbols::NodeName::parse(target.node_atom().as_str()).is_err() {
                drop((alias, envelope, call, recipe));
                return RunningResidentMailboxAwaitStartSettlement::Fatal;
            }
            if disconnected {
                let down = match self.prepare_running_selected_fiber_monitor_down(
                    &caller,
                    &monitor_ref,
                    &target,
                    erly_symbols::Atom::known("noconnection"),
                ) {
                    Ok(delivery) => delivery,
                    Err(SelectedFiberRelationshipPreparationFailure::Retry) => {
                        drop((alias, envelope));
                        return retry(call, target, recipe);
                    }
                    Err(SelectedFiberRelationshipPreparationFailure::Fatal) => {
                        drop((alias, envelope, call, recipe));
                        return RunningResidentMailboxAwaitStartSettlement::Fatal;
                    }
                };
                Monitor::Routed {
                    monitor: None,
                    demonitor: None,
                    noproc: Some(down),
                }
            } else {
                let monitor =
                    match self
                        .context
                        .state
                        .prepare_selected_dist_monitor(PendingDistMonitor {
                            connection_epoch: None,
                            watcher: caller.clone(),
                            target: DistMonitorTarget::Pid(target.clone()),
                            ref_: monitor_ref.clone(),
                        }) {
                        Ok(monitor) => monitor,
                        Err(_) => {
                            drop((alias, envelope));
                            return retry(call, target, recipe);
                        }
                    };
                let demonitor =
                    match self
                        .context
                        .state
                        .prepare_selected_dist_demonitor(PendingDistDemonitor {
                            watcher: caller.clone(),
                            target: DistMonitorTarget::Pid(target.clone()),
                            ref_: monitor_ref.clone(),
                        }) {
                        Ok(demonitor) => demonitor,
                        Err(_) => {
                            drop((monitor, alias, envelope));
                            return retry(call, target, recipe);
                        }
                    };
                Monitor::Distributed {
                    monitor: Some(monitor),
                    demonitor: Some(demonitor),
                }
            }
        };

        let admission = match self.process().prepare_selected_mailbox_await(
            reply_alias.clone(),
            monitor_ref.clone(),
            target.clone(),
            timeout_ref.clone(),
            recipe,
        ) {
            Ok(admission) => admission,
            Err(failure) => {
                let (_reason, recipe) = failure.into_parts();
                drop((monitor, alias, envelope));
                return retry(call, target, recipe);
            }
        };
        let completion = PendingResidentMailboxAwaitStart {
            call: Some(call),
            admission: Some(admission),
            alias: Some(alias),
            monitor,
            target: target.clone(),
            reply_alias: reply_alias.clone(),
            monitor_ref,
            timeout_ref,
            timeout_deadline,
            generation: None,
        };
        RunningResidentMailboxAwaitStartSettlement::Send(PendingResidentSend::mailbox_await(
            target,
            reply_alias,
            envelope,
            completion,
            remote,
            disconnected,
        ))
    }

    /// Freeze every protocol identity for one selected mailbox await before
    /// the first fallible admission pass.
    pub(crate) fn seed_running_selected_mailbox_await_start(
        &mut self,
        call: dreamvm_interp::ResidentProcessBifCall,
        start: dreamvm_error::MailboxAwaitStart,
    ) -> crate::task::PendingResidentMailboxAwaitSeed {
        self.seed_selected_mailbox_await_start(
            crate::task::PendingResidentMailboxAwaitCall::Process(call),
            start,
        )
    }

    pub(crate) fn seed_selected_mailbox_await_start(
        &mut self,
        call: crate::task::PendingResidentMailboxAwaitCall,
        start: dreamvm_error::MailboxAwaitStart,
    ) -> crate::task::PendingResidentMailboxAwaitSeed {
        let (target, timeout_ms, recipe) = start.into_parts();
        let reply_alias = self
            .context
            .state
            .identity_domain()
            .mint_process_alias(&self.process().pid)
            .expect("the mailbox await owner belongs to its VM");
        let monitor_ref = self.context.state.mint_ref();
        let timeout_ref = timeout_ms.map(|_| self.context.state.reserve_selected_timer_ref());
        let timeout_deadline =
            timeout_ms.map(|delay| dreamvm_timer::now_ms().saturating_add(delay));
        crate::task::PendingResidentMailboxAwaitSeed::new(
            call,
            target,
            timeout_ms,
            recipe,
            reply_alias,
            monitor_ref,
            timeout_ref,
            timeout_deadline,
        )
    }

    pub(crate) fn commit_selected_mailbox_await_prepublication(
        &mut self,
        task: &mut crate::Task,
        completion: &mut crate::task::PendingResidentMailboxAwaitStart,
    ) -> SelectedNativeFiberPrepublication {
        use crate::task::PendingResidentMailboxAwaitMonitor as Monitor;
        use dreamvm_interp::SelectedSendFailure as Failure;

        if completion.generation.is_some() {
            return SelectedNativeFiberPrepublication::Continue;
        }
        if completion.timeout_ref.is_some()
            && self
                .context
                .state
                .reserve_selected_timer_insertion()
                .is_err()
        {
            return SelectedNativeFiberPrepublication::Retry;
        }

        let Some(call) = completion.call.take() else {
            return SelectedNativeFiberPrepublication::Fatal(Failure::StaleRequest);
        };
        match call {
            crate::task::PendingResidentMailboxAwaitCall::Process(call) => {
                if let Err((_failure, call)) = task.interp.arm_direct_process_bif_trap(call) {
                    drop(call);
                    return SelectedNativeFiberPrepublication::Fatal(Failure::StaleRequest);
                }
            }
            crate::task::PendingResidentMailboxAwaitCall::Stateless(target) => {
                if task
                    .interp
                    .arm_resident_stateless_bif_mailbox_await(target)
                    .is_err()
                {
                    return SelectedNativeFiberPrepublication::Fatal(Failure::StaleRequest);
                }
            }
        }

        let caller = self.process().pid.clone();
        let target = &completion.target;
        let mut publish_noproc = None;
        let established = match &mut completion.monitor {
            Monitor::Resident { noproc } => {
                let established = ResidentCallbackContext::monitor(
                    &mut self.context,
                    &caller,
                    target,
                    completion.monitor_ref.clone(),
                    None,
                )
                .is_some();
                if !established {
                    publish_noproc = noproc.take();
                }
                established
            }
            Monitor::Routed {
                monitor,
                demonitor: _,
                noproc,
            } => match monitor.take() {
                None => {
                    self.process_mut().commit_selected_process_monitor_origin(
                        completion.monitor_ref.clone(),
                        completion.target.clone(),
                    );
                    publish_noproc = noproc.take();
                    false
                }
                Some(delivery) => {
                    self.process_mut().commit_selected_process_monitor_origin(
                        completion.monitor_ref.clone(),
                        completion.target.clone(),
                    );
                    match dreamvm_process::commit_prepared_resident_signal_delivery(
                        &mut self.context,
                        delivery,
                    ) {
                        Ok(true) => true,
                        Ok(false) => {
                            self.process_mut()
                                .take_selected_process_monitor_origin(&completion.monitor_ref);
                            publish_noproc = noproc.take();
                            false
                        }
                        Err(incident) => {
                            crate::host_attachment::retire_panic_contained(incident);
                            self.process_mut()
                                .take_selected_process_monitor_origin(&completion.monitor_ref);
                            let _ = task.interp.abort_parked_direct_process_bif_trap();
                            return SelectedNativeFiberPrepublication::Fatal(Failure::Publication);
                        }
                    }
                }
            },
            Monitor::Distributed {
                monitor,
                demonitor: _,
            } => {
                let Some(admission) = monitor.take() else {
                    let _ = task.interp.abort_parked_direct_process_bif_trap();
                    return SelectedNativeFiberPrepublication::Fatal(Failure::StaleRequest);
                };
                self.process_mut().commit_selected_process_monitor_origin(
                    completion.monitor_ref.clone(),
                    completion.target.clone(),
                );
                self.context.state.commit_selected_dist_monitor(admission);
                true
            }
        };

        let Some(admission) = completion.admission.take() else {
            let _ = task.interp.abort_parked_direct_process_bif_trap();
            return SelectedNativeFiberPrepublication::Fatal(Failure::StaleRequest);
        };
        let generation = self.process_mut().commit_selected_mailbox_await(admission);
        completion.generation = Some(generation);

        let Some(alias) = completion.alias.take() else {
            let _ = task.interp.abort_parked_direct_process_bif_trap();
            return SelectedNativeFiberPrepublication::Fatal(Failure::StaleRequest);
        };
        if !alias.commit() {
            let _ = self
                .process_mut()
                .take_selected_mailbox_await_cleanup(generation);
            let _ = task.interp.abort_parked_direct_process_bif_trap();
            return SelectedNativeFiberPrepublication::Fatal(Failure::StaleRequest);
        }

        if let (Some(timer_ref), Some(deadline)) =
            (completion.timeout_ref.take(), completion.timeout_deadline)
        {
            let timer = self
                .context
                .state
                .timers_mut()
                .commit_selected_resident_deadline(
                    timer_ref,
                    deadline,
                    caller,
                    dreamvm_timer::DeliveryKind::AwaitTimeout,
                );
            assert!(
                timer.is_ok(),
                "a selected mailbox timer commit follows its exact storage reservation"
            );
        }
        self.process_mut().trap_wants_mailbox = true;
        self.process_mut().status = dreamvm_process::ProcessStatus::TrapWaiting;

        if !established {
            let Some(delivery) = publish_noproc else {
                return SelectedNativeFiberPrepublication::Fatal(Failure::Publication);
            };
            match dreamvm_process::commit_prepared_resident_signal_delivery(
                &mut self.context,
                delivery,
            ) {
                Ok(true) => {}
                Ok(false) => {
                    return SelectedNativeFiberPrepublication::Fatal(Failure::Publication);
                }
                Err(incident) => {
                    crate::host_attachment::retire_panic_contained(incident);
                    return SelectedNativeFiberPrepublication::Fatal(Failure::Publication);
                }
            }
        }
        SelectedNativeFiberPrepublication::Continue
    }

    pub(crate) fn abort_selected_mailbox_await_send(
        &mut self,
        interp: &mut dreamvm_interp::ProcessImpl,
        completion: &mut crate::task::PendingResidentMailboxAwaitStart,
    ) {
        use crate::task::PendingResidentMailboxAwaitMonitor as Monitor;

        if let Some(generation) = completion.generation.take()
            && let Some(cleanup) = self
                .process_mut()
                .take_selected_mailbox_await_cleanup(generation)
        {
            self.context.state.remove_alias(&cleanup.reply_alias);
            if let Some(timer) = cleanup.timeout_ref {
                self.context.cancel_receive_timer_ref(&timer);
            }
        }
        let caller = self.process().pid.clone();
        match &mut completion.monitor {
            Monitor::Resident { noproc } => {
                drop(noproc.take());
                let _ = ResidentCallbackContext::commit_selected_process_demonitor(
                    &mut self.context,
                    &caller,
                    Some(&completion.target),
                    &completion.monitor_ref,
                );
            }
            Monitor::Routed {
                monitor,
                demonitor,
                noproc,
            } => {
                drop((monitor.take(), noproc.take()));
                if let Some(delivery) = demonitor.take()
                    && let Err(incident) = dreamvm_process::commit_prepared_resident_signal_delivery(
                        &mut self.context,
                        delivery,
                    )
                {
                    crate::host_attachment::retire_panic_contained(incident);
                }
                self.process_mut()
                    .take_selected_process_monitor_origin(&completion.monitor_ref);
            }
            Monitor::Distributed { monitor, demonitor } => {
                drop(monitor.take());
                let _ = self.context.state.cancel_pending_owned_mailbox_await(
                    &caller,
                    &completion.target,
                    &completion.monitor_ref,
                    &completion.reply_alias,
                );
                if let Some(demonitor) = demonitor.take() {
                    self.context.state.commit_selected_dist_demonitor(demonitor);
                }
                self.process_mut()
                    .take_selected_process_monitor_origin(&completion.monitor_ref);
            }
        }
        self.process_mut()
            .flush_selected_materialized_monitor_messages(&completion.monitor_ref);
        self.process_mut().trap_wants_mailbox = false;
        let _ = interp.abort_parked_direct_process_bif_trap();
    }

    fn prepare_selected_mailbox_await_demonitor(
        &mut self,
        cleanup: &dreamvm_process::SelectedMailboxAwaitCleanupSnapshot,
    ) -> Result<PreparedSelectedMailboxAwaitDemonitor, ()> {
        let active = self
            .process()
            .rare_opt()
            .is_some_and(|rare| rare.monitors_out.contains_key(&cleanup.monitor));
        if cleanup.target.local_parts(self.identity_domain()).is_none() {
            if !active {
                return Ok(PreparedSelectedMailboxAwaitDemonitor::Distributed(None));
            }
            let admission = self
                .context
                .state
                .prepare_selected_dist_demonitor(dreamvm_process::PendingDistDemonitor {
                    watcher: self.process().pid.clone(),
                    target: dreamvm_process::DistMonitorTarget::Pid(cleanup.target.clone()),
                    ref_: cleanup.monitor.clone(),
                })
                .map_err(|_| ())?;
            return Ok(PreparedSelectedMailboxAwaitDemonitor::Distributed(Some(
                admission,
            )));
        }
        if !active {
            return Ok(PreparedSelectedMailboxAwaitDemonitor::Routed(None));
        }
        if self
            .context
            .read_process(&cleanup.target, |process| process.is_some())
        {
            return Ok(PreparedSelectedMailboxAwaitDemonitor::Resident);
        }
        let delivery = match self
            .context
            .state
            .prepare_resident_delivery_route(&cleanup.target)
            .map_err(|_| ())?
        {
            Some(route) => Some(
                route
                    .prepare_process_demonitor(cleanup.monitor.clone())
                    .map_err(|_| ())?,
            ),
            None => None,
        };
        Ok(PreparedSelectedMailboxAwaitDemonitor::Routed(delivery))
    }

    fn commit_selected_mailbox_await_cleanup(
        &mut self,
        cleanup: dreamvm_process::SelectedMailboxAwaitCleanup,
        demonitor: PreparedSelectedMailboxAwaitDemonitor,
    ) -> Option<crate::host_attachment::HostPanic> {
        let caller = self.process().pid.clone();
        self.context.state.remove_alias(&cleanup.reply_alias);
        if let Some(timer) = cleanup.timeout_ref.as_ref() {
            self.context.cancel_receive_timer_ref(timer);
        }
        let incident = match demonitor {
            PreparedSelectedMailboxAwaitDemonitor::Resident => {
                let _ = ResidentCallbackContext::commit_selected_process_demonitor(
                    &mut self.context,
                    &caller,
                    Some(&cleanup.target),
                    &cleanup.monitor,
                );
                None
            }
            PreparedSelectedMailboxAwaitDemonitor::Routed(delivery) => {
                let incident = delivery.and_then(|delivery| {
                    dreamvm_process::commit_prepared_resident_signal_delivery(
                        &mut self.context,
                        delivery,
                    )
                    .err()
                });
                let _ = ResidentCallbackContext::commit_selected_process_demonitor(
                    &mut self.context,
                    &caller,
                    None,
                    &cleanup.monitor,
                );
                incident
            }
            PreparedSelectedMailboxAwaitDemonitor::Distributed(demonitor) => {
                let cancelled = self.context.state.cancel_pending_owned_mailbox_await(
                    &caller,
                    &cleanup.target,
                    &cleanup.monitor,
                    &cleanup.reply_alias,
                );
                let incident = match cancelled {
                    Some(send) => retire_selected_send_values((send, demonitor)),
                    None => {
                        if let Some(demonitor) = demonitor {
                            self.context.state.commit_selected_dist_demonitor(demonitor);
                        }
                        None
                    }
                };
                let _ = ResidentCallbackContext::commit_selected_process_demonitor(
                    &mut self.context,
                    &caller,
                    None,
                    &cleanup.monitor,
                );
                incident
            }
        };
        self.process_mut()
            .flush_selected_materialized_monitor_messages(&cleanup.monitor);
        incident
    }

    fn prepare_selected_mailbox_await_return(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        generation: core::num::NonZeroU64,
        terminal: dreamvm_error::MailboxResumeTerminal,
    ) -> SelectedMailboxAwaitReturnPreparation {
        use dreamvm_error::{ResumeFailure, ResumeFailureKind};
        use dreamvm_interp::ResidentStatelessBifFailure as BuildFailure;

        let mut pins = Vec::new();
        let plan =
            match terminal {
                dreamvm_error::MailboxResumeTerminal::MessageRole(path) => {
                    if pins.try_reserve_exact(1).is_err() {
                        return SelectedMailboxAwaitReturnPreparation::Retry;
                    }
                    let terms = dreamvm_process::ProcessTermContext::new(heap_scope);
                    let pin = terms.with_selected_mailbox_await_message(
                        self.process(),
                        generation,
                        |message| selected_mailbox_pin_at(message, path.as_slice()),
                    );
                    let pin = match pin {
                        Ok(Ok(Some(pin))) => pin,
                        Ok(Ok(None)) | Ok(Err(_)) | Err(_) => {
                            return SelectedMailboxAwaitReturnPreparation::Fatal(
                                ResumeFailure::new(ResumeFailureKind::Build, false),
                            );
                        }
                    };
                    pins.push(pin);
                    PreparedTermBuildPlan::build(1, |builder, roots| {
                        let value = builder.existing(
                            roots
                                .first()
                                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                        )?;
                        builder.select_result(value)
                    })
                }
                dreamvm_error::MailboxResumeTerminal::MessageRoleBuild { path, build } => {
                    if pins.try_reserve_exact(1).is_err() {
                        return SelectedMailboxAwaitReturnPreparation::Retry;
                    }
                    let terms = dreamvm_process::ProcessTermContext::new(heap_scope);
                    let pin = terms.with_selected_mailbox_await_message(
                        self.process(),
                        generation,
                        |message| selected_mailbox_pin_at(message, path.as_slice()),
                    );
                    let pin = match pin {
                        Ok(Ok(Some(pin))) => pin,
                        Ok(Ok(None)) | Ok(Err(_)) | Err(_) => {
                            return SelectedMailboxAwaitReturnPreparation::Fatal(
                                ResumeFailure::new(ResumeFailureKind::Build, false),
                            );
                        }
                    };
                    pins.push(pin);
                    PreparedTermBuildPlan::build(1, build)
                }
                dreamvm_error::MailboxResumeTerminal::RootlessBuild { build } => {
                    PreparedTermBuildPlan::build(0, build)
                }
            };
        let plan = match plan {
            Ok(plan) => plan,
            Err(RegionSetTermBuildRejection::Allocation) => {
                return SelectedMailboxAwaitReturnPreparation::Retry;
            }
            Err(_) => {
                return SelectedMailboxAwaitReturnPreparation::Fatal(ResumeFailure::new(
                    ResumeFailureKind::Build,
                    false,
                ));
            }
        };
        match self.build_running_resident_stateless_term(task, heap_scope, plan, pins) {
            Ok(built) => SelectedMailboxAwaitReturnPreparation::Built(built),
            Err(BuildFailure::RootInventory | BuildFailure::TerminalInstall) => {
                SelectedMailboxAwaitReturnPreparation::Retry
            }
            Err(_) => SelectedMailboxAwaitReturnPreparation::Fatal(ResumeFailure::new(
                ResumeFailureKind::Build,
                false,
            )),
        }
    }

    pub(crate) fn install_selected_mailbox_await_return(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        generation: core::num::NonZeroU64,
        request: dreamvm_error::MailboxResumeRequest,
    ) -> Result<(), dreamvm_error::MailboxResumeRejection> {
        use dreamvm_error::{
            MailboxResumeRejection as Rejection, ResumeFailure, ResumeFailureKind,
        };

        #[cfg(feature = "test-observability")]
        TEST_SELECTED_MAILBOX_AWAIT_TERMINAL_ATTEMPTS.with(|attempts| {
            attempts.set(attempts.get().saturating_add(1));
        });

        let cleanup_snapshot = self
            .process()
            .selected_mailbox_await_cleanup_snapshot(generation)
            .ok_or_else(|| {
                Rejection::Failed(ResumeFailure::new(
                    ResumeFailureKind::DestinationUnavailable,
                    false,
                ))
            })?;
        let demonitor = match self.prepare_selected_mailbox_await_demonitor(&cleanup_snapshot) {
            Ok(demonitor) => demonitor,
            Err(()) => return Err(Rejection::Retry(request)),
        };
        let terminal = *request.terminal();
        let built = match self
            .prepare_selected_mailbox_await_return(task, heap_scope, generation, terminal)
        {
            SelectedMailboxAwaitReturnPreparation::Built(built) => built,
            SelectedMailboxAwaitReturnPreparation::Retry => {
                return Err(Rejection::Retry(request));
            }
            SelectedMailboxAwaitReturnPreparation::Fatal(failure) => {
                return Err(Rejection::Failed(failure));
            }
        };

        #[cfg(feature = "test-observability")]
        if take_test_selected_mailbox_await_prepublication_refusal() {
            report_running_resident_stateless_build_retirement(
                built.retirement_incident,
                "selected mailbox-await refused return",
            );
            return Err(Rejection::Retry(request));
        }

        let (flush, retirement) = match self.with_resident_ops(heap_scope, |residents| {
            residents.prepare_exact_current_mailbox_await_monitor_flush(generation)
        }) {
            Ok(prepared) => prepared,
            Err(()) => return Err(Rejection::Retry(request)),
        };
        task.interp
            .retain_deferred_monitor_flush_retirement(retirement);

        let pending_trace = task.pending_mailbox_await_trace.take();
        let mut trace_delivery = None;
        let mut publication_incident = None;
        if let Some(trace) = pending_trace {
            let (trace, shell) = trace.into_parts();
            let (tracer, recipe) = trace.into_parts();
            match self.context.state.prepare_resident_delivery_route(&tracer) {
                Ok(Some(route)) => match route.prepare_seq_trace_receive(recipe) {
                    Ok(delivery) => trace_delivery = Some(delivery),
                    Err(failure) => {
                        task.pending_mailbox_await_trace =
                            Some(crate::task::ColdTaskBox::from_parts(
                                crate::task::PendingResidentReceiveTrace::new(
                                    tracer,
                                    failure.into_recipe(),
                                ),
                                shell,
                            ));
                        return Err(Rejection::Retry(request));
                    }
                },
                Ok(None) => {
                    publication_incident =
                        crate::task::PendingResidentReceiveTrace::new(tracer, recipe)
                            .retire_with_incident();
                }
                Err(()) => {
                    task.pending_mailbox_await_trace = Some(crate::task::ColdTaskBox::from_parts(
                        crate::task::PendingResidentReceiveTrace::new(tracer, recipe),
                        shell,
                    ));
                    return Err(Rejection::Retry(request));
                }
            }
        }

        let stateless_return = match task
            .interp
            .validate_parked_direct_process_bif_return_prepublication()
        {
            Ok(true) => false,
            Ok(false)
                if task
                    .interp
                    .validate_resident_stateless_mailbox_return_prepublication()
                    .ok()
                    == Some(true) =>
            {
                true
            }
            _ => {
                return Err(Rejection::Failed(ResumeFailure::new(
                    ResumeFailureKind::DestinationUnavailable,
                    false,
                )));
            }
        };

        if let Some(delivery) = trace_delivery
            && let Err(incident) = dreamvm_process::commit_prepared_resident_signal_delivery(
                &mut self.context,
                delivery,
            )
        {
            publication_incident = publication_incident.or(Some(incident));
        }
        let cleanup = task
            .interp
            .with_deferred_monitor_flush_retirement(|retirement| {
                self.with_resident_ops(heap_scope, |residents| {
                    residents.commit_exact_current_mailbox_await_monitor_flush(
                        generation, flush, retirement,
                    )
                })
            });
        let cleanup = cleanup.expect(
            "validated mailbox-await destination commits its exact generation after trace publication",
        );
        debug_assert_eq!(cleanup.reply_alias, cleanup_snapshot.reply_alias);
        debug_assert_eq!(cleanup.monitor, cleanup_snapshot.monitor);
        debug_assert_eq!(cleanup.target, cleanup_snapshot.target);
        debug_assert_eq!(cleanup.timeout_ref, cleanup_snapshot.timeout_ref);
        let cleanup_incident = self.commit_selected_mailbox_await_cleanup(cleanup, demonitor);
        if let Some(incident) = cleanup_incident {
            if publication_incident.is_none() {
                publication_incident = Some(incident);
            } else {
                crate::host_attachment::retire_panic_contained(incident);
            }
        }

        if stateless_return {
            task.interp
                .publish_resident_stateless_mailbox_return(built.built);
        } else {
            task.interp.publish_parked_trap_return_build(built.built);
            let _ = task.interp.finish_parked_direct_process_bif_resume();
        }
        report_running_resident_stateless_build_retirement(
            built.retirement_incident,
            "selected mailbox-await return",
        );
        self.process_mut().trap_wants_mailbox = false;
        self.process_mut().status = ProcessStatus::Runnable;
        #[cfg(feature = "test-observability")]
        TEST_SELECTED_MAILBOX_AWAIT_TERMINAL_COMMITS.with(|commits| {
            commits.set(commits.get().saturating_add(1));
        });
        let (retirement, _) = request.into_parts();
        if let Some(incident) = retire_selected_send_values(retirement) {
            if publication_incident.is_none() {
                publication_incident = Some(incident);
            } else {
                crate::host_attachment::retire_panic_contained(incident);
            }
        }
        if let Some(incident) = publication_incident {
            crate::host_attachment::retire_panic_contained(incident);
        }
        Ok(())
    }

    /// Advance one selected native mailbox await under this exact run lease.
    pub(crate) fn drive_selected_mailbox_await(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'scope>,
    ) -> SelectedMailboxAwaitDrive {
        use dreamvm_error::{MailboxMessageResumeContext, MailboxResumeContext};
        use dreamvm_process::{
            ResidentMailboxAwaitPreparation as Preparation,
            ResidentMailboxAwaitPreparationFailure as PreparationFailure,
            ResidentMailboxAwaitReceiveTracePreparationFailure as TraceFailure,
            SelectedMailboxAwaitPhase as Phase, SelectedMailboxAwaitResumeEvent as Event,
        };

        let Some((generation, mut phase)) = self.process().selected_mailbox_await_status() else {
            return SelectedMailboxAwaitDrive::Absent;
        };
        if self.process().status != ProcessStatus::TrapWaiting
            || self.process().pending_trap.is_some()
        {
            return SelectedMailboxAwaitDrive::Fatal { incident: None };
        }

        if phase == Phase::Interrupted {
            let Some(recipe) = self
                .process_mut()
                .take_selected_mailbox_await_recipe(generation, Event::Interrupted)
            else {
                return SelectedMailboxAwaitDrive::Fatal { incident: None };
            };
            let (outcome, terminal) = {
                let mut destination = RunningMailboxResumeDestination {
                    resident: self,
                    task,
                    heap_scope,
                    generation,
                };
                let mut context = MailboxResumeContext::new(&mut destination);
                let outcome = recipe.resume_interrupted(&mut context);
                (outcome, context.into_terminal())
            };
            return self.finish_selected_mailbox_await_resume(task, generation, outcome, terminal);
        }

        if phase == Phase::Scanning {
            let (preparation, timed_out) = {
                let term_context = dreamvm_process::ProcessTermContext::new(heap_scope);
                let ResidentAccess::Current(resident) = &mut self.context.residents else {
                    unreachable!("a mailbox-await service owns its current resident")
                };
                match term_context
                    .prepare_next_selected_mailbox_await(resident.process_mut(), generation)
                {
                    Ok((prepared, timed_out)) => (Ok(prepared), timed_out),
                    // The scalar is unused on the unchanged fatal path.
                    Err(failure) => (Err(failure), false),
                }
            };
            match preparation {
                Ok(Preparation::Advanced) => return SelectedMailboxAwaitDrive::Progress,
                Ok(Preparation::Matched { .. }) => phase = Phase::Matched,
                Ok(Preparation::Empty) if !timed_out => {
                    return SelectedMailboxAwaitDrive::Parked;
                }
                Ok(Preparation::Empty) => {}
                Err(PreparationFailure::Candidate(_))
                | Err(PreparationFailure::Term(_))
                | Err(PreparationFailure::Projection(_)) => {
                    return SelectedMailboxAwaitDrive::Fatal { incident: None };
                }
            }
        }

        if phase == Phase::Matched {
            let mut detach_retirement = None;
            let trace = {
                let term_context = dreamvm_process::ProcessTermContext::new(heap_scope);
                let lease = self.context.state.term_domain_lease();
                let ResidentAccess::Current(resident) = &mut self.context.residents else {
                    unreachable!("a mailbox-await service owns its current resident")
                };
                term_context.prepare_selected_mailbox_await_receive_trace(
                    resident.process_mut(),
                    lease,
                    generation,
                    &mut detach_retirement,
                )
            };
            if let Some(cancellation) = detach_retirement.take() {
                task.interp.retain_resident_code_mutation_retirement(
                    dreamvm_interp::ResidentCodeMutationRetirement::DetachCancellation(
                        cancellation,
                    ),
                );
            }
            let trace = {
                let _physical_work_performed = trace.work_performed;
                trace.result
            };
            match trace {
                Ok(Some((message, token))) => {
                    let vm = self
                        .vm_registries
                        .expect("a selected mailbox await retains exact VM registries");
                    task.pending_mailbox_await_trace =
                        dreamvm_bif_erlang::seq_trace::prepare_selected_receive_event(
                            vm,
                            &self.process().pid,
                            message,
                            token,
                        )
                        .map(|(tracer, recipe)| {
                            crate::task::ColdTaskBox::new_boxed(
                                crate::task::PendingResidentReceiveTrace::new(tracer, recipe),
                            )
                        });
                }
                Ok(None) => {}
                Err(TraceFailure::Detach(_)) => return SelectedMailboxAwaitDrive::Retry,
                Err(TraceFailure::Candidate(_)) => {
                    return SelectedMailboxAwaitDrive::Fatal { incident: None };
                }
            }
            let Some(recipe) = self
                .process_mut()
                .take_selected_mailbox_await_recipe(generation, Event::Message)
            else {
                return SelectedMailboxAwaitDrive::Fatal { incident: None };
            };
            let (outcome, terminal) = {
                let mut destination = RunningMailboxResumeDestination {
                    resident: self,
                    task,
                    heap_scope,
                    generation,
                };
                let mut context = MailboxMessageResumeContext::new(&mut destination);
                let outcome = recipe.resume_message(&mut context);
                (outcome, context.into_terminal())
            };
            return self.finish_selected_mailbox_await_resume(task, generation, outcome, terminal);
        }

        if phase == Phase::PreparedTerminal {
            let Some(request) = self
                .process_mut()
                .take_selected_mailbox_await_request(generation)
            else {
                return SelectedMailboxAwaitDrive::Fatal { incident: None };
            };
            let (outcome, terminal) = {
                let mut destination = RunningMailboxResumeDestination {
                    resident: self,
                    task,
                    heap_scope,
                    generation,
                };
                let mut context = MailboxResumeContext::new(&mut destination);
                let outcome = context.resume_request(request);
                (outcome, context.into_terminal())
            };
            return self.finish_selected_mailbox_await_resume(task, generation, outcome, terminal);
        }

        if phase == Phase::SelectingTerminal {
            return SelectedMailboxAwaitDrive::Fatal { incident: None };
        }

        let Some(recipe) = self
            .process_mut()
            .take_selected_mailbox_await_recipe(generation, Event::TimedOut)
        else {
            return SelectedMailboxAwaitDrive::Fatal { incident: None };
        };
        let (outcome, terminal) = {
            let mut destination = RunningMailboxResumeDestination {
                resident: self,
                task,
                heap_scope,
                generation,
            };
            let mut context = MailboxResumeContext::new(&mut destination);
            let outcome = recipe.resume_timed_out(&mut context);
            (outcome, context.into_terminal())
        };
        self.finish_selected_mailbox_await_resume(task, generation, outcome, terminal)
    }

    fn finish_selected_mailbox_await_resume(
        &mut self,
        task: &mut crate::Task,
        generation: core::num::NonZeroU64,
        outcome: Result<dreamvm_error::MailboxResumeDisposition, dreamvm_error::ResumeFailure>,
        terminal: dreamvm_error::ResumeContextTerminal,
    ) -> SelectedMailboxAwaitDrive {
        match outcome {
            Ok(disposition) if disposition.returned() => {
                if terminal == dreamvm_error::ResumeContextTerminal::Returned {
                    SelectedMailboxAwaitDrive::Installed
                } else {
                    SelectedMailboxAwaitDrive::Fatal {
                        incident: task
                            .pending_mailbox_await_trace
                            .take()
                            .and_then(|boxed| boxed.into_inner().retire_with_incident()),
                    }
                }
            }
            Ok(disposition) => {
                let Some(request) = disposition.into_retry() else {
                    return SelectedMailboxAwaitDrive::Fatal {
                        incident: task
                            .pending_mailbox_await_trace
                            .take()
                            .and_then(|boxed| boxed.into_inner().retire_with_incident()),
                    };
                };
                match self
                    .process_mut()
                    .restore_selected_mailbox_await_request(generation, request)
                {
                    Ok(()) => SelectedMailboxAwaitDrive::Retry,
                    Err(request) => {
                        drop(request);
                        SelectedMailboxAwaitDrive::Fatal {
                            incident: task
                                .pending_mailbox_await_trace
                                .take()
                                .and_then(|boxed| boxed.into_inner().retire_with_incident()),
                        }
                    }
                }
            }
            Err(failure) => {
                if failure.retirement_incident() {
                    tracing::error!(
                        target: "dreamvm_sched::mailbox_await",
                        "mailbox-await terminal retired after a contained owner panic"
                    );
                }
                SelectedMailboxAwaitDrive::Fatal {
                    incident: task
                        .pending_mailbox_await_trace
                        .take()
                        .and_then(|boxed| boxed.into_inner().retire_with_incident()),
                }
            }
        }
    }
}

impl ProcessKernel {
    /// Refuse one fully prepared selected mailbox-await terminal before its
    /// receive trace, mailbox removal, cleanup, or return can publish.
    #[cfg(all(feature = "beam", feature = "test-observability"))]
    #[doc(hidden)]
    pub fn test_force_next_selected_mailbox_await_prepublication_refusal() {
        assert!(
            !TEST_SELECTED_MAILBOX_AWAIT_PREPUBLICATION_REFUSAL.replace(true),
            "the mailbox-await prepublication refusal seam is armed once"
        );
    }

    /// Take purpose-specific mailbox-await terminal attempts and commits from
    /// this scheduler thread.
    #[cfg(all(feature = "beam", feature = "test-observability"))]
    #[doc(hidden)]
    pub fn test_take_selected_mailbox_await_terminal_observation() -> (usize, usize) {
        let attempts = TEST_SELECTED_MAILBOX_AWAIT_TERMINAL_ATTEMPTS.replace(0);
        let commits = TEST_SELECTED_MAILBOX_AWAIT_TERMINAL_COMMITS.replace(0);
        (attempts, commits)
    }

    pub(crate) fn settle_selected_mailbox_await_timeout(
        &mut self,
        target: &DreamPid,
        timer_ref: &DreamRef,
    ) -> bool {
        if let Some(settled) = self.route_selected_resident_timer_expiry(target, || {
            dreamvm_resources::cross_sched::CrossSchedSignal::SelectedMailboxAwaitTimeout {
                target: target.clone(),
                timer_ref: timer_ref.clone(),
            }
        }) {
            return settled;
        }
        let Some(generation) = self
            .with_resident(target, |process| {
                Self::observe_selected_mailbox_await_timeout(process, timer_ref)
            })
            .flatten()
        else {
            return true;
        };

        match self.nominate_pending_receive_removal_service(target, 0, dreamvm_timer::now_ms()) {
            Ok(()) => {}
            Err(ResidentSeatError::StaleDirectory | ResidentSeatError::ForeignPid) => return true,
            Err(_) => return false,
        }

        let present = self.contains_resident(target);
        match self.with_rescheduled_resident_mut(target, |process| {
            process.mark_selected_mailbox_await_timed_out(generation, timer_ref)
        }) {
            Some(_) => true,
            None => !present,
        }
    }

    /// Observe one original deadline without taking cleanup or timer custody.
    /// The expiry consumer retains all route, admission and mutation authority.
    fn observe_selected_mailbox_await_timeout(
        process: &dreamvm_process::Process,
        timer_ref: &DreamRef,
    ) -> Option<core::num::NonZeroU64> {
        process.selected_mailbox_await_timeout_generation(timer_ref)
    }

    /// Drive one parked selected native mailbox await under its exact BEAM
    /// resident lease. The holder, message root, trace recipe, and direct BIF
    /// destination remain co-owned for the whole bounded pass.
    #[cfg(feature = "beam")]
    pub(crate) fn drive_selected_mailbox_await_for(
        &mut self,
        pid: &DreamPid,
    ) -> SelectedMailboxAwaitDrive {
        if self.residents.claim_current_thread().is_err() {
            return SelectedMailboxAwaitDrive::Fatal { incident: None };
        }
        // This outer owner outlives the RunLease on every return and unwind.
        let mut retirement = None;
        let Some(mut lease) = (match self.residents.lease_pid(pid) {
            Ok(lease) => lease,
            Err(_) => return SelectedMailboxAwaitDrive::Fatal { incident: None },
        }) else {
            return SelectedMailboxAwaitDrive::Absent;
        };
        let state = &mut self.state;
        let services = &self.services;
        let hosts = &mut self.host_attachments;
        let fibers = &mut self.fibers;
        let vm_registries = self.vm_registries.as_deref();
        let persistent_term_table = self.persistent_term_table.as_deref();
        let query_router = self.query_router.as_ref();
        let query_sender = &self.query_tx;
        let query_wake = &self.external_ingress_notify;
        let mut terminal = None;
        let driven = lease.with_active_beam(|scope| {
            let (task, mut heap_scope, store_roots, resident) = scope.into_parts();
            let slot_requests = resident.slot_requests();
            let context = ResidentCallbackContext {
                state,
                residents: ResidentAccess::Current(resident),
                current_disposition: &Cell::new(CurrentLeaseDisposition::Restore),
                pending_selected_timer_delivery: None,
            };
            let mut resident = ActiveBeamKernelResidentScope {
                native_executor: None,
                arrival_retirement: None,
                port_birth_trace_head: None,
                native_quiet_pending: None,
                tracer_scheduler_id: None,
                tracer_runtime: None,
                dist_buf_busy_limit: None,
                query_router,
                beam_birth_routes: None,
                beam_birth_cursor: &Cell::new(0),
                online_transitions: None,
                migration_home: None,
                classic_datagram_home: None,
                monitor_ingress_active: None,
                host_op_router: None,
                query_sender,
                query_wake,
                context,
                slot_requests,
                store_roots,
                services,
                hosts,
                fibers,
                vm_registries,
                persistent_term_table,
                code_server: None,
                terminal: &mut terminal,
            };
            let outcome = resident.drive_selected_mailbox_await(task, &mut heap_scope);
            retirement = task.interp.take_resident_code_mutation_retirement();
            outcome
        });
        let outcome = match driven {
            Ok(outcome) => outcome,
            Err(_) => SelectedMailboxAwaitDrive::Fatal { incident: None },
        };
        let restored = lease.restore_origin().is_ok();
        if let Some(retirement) = retirement
            && let Err(incident) = retirement.retire()
        {
            if let Some(later) = retire_selected_send_values(outcome) {
                crate::host_attachment::retire_panic_contained(later);
            }
            return SelectedMailboxAwaitDrive::Fatal {
                incident: Some(incident),
            };
        }
        if !restored {
            return SelectedMailboxAwaitDrive::Fatal { incident: None };
        }
        outcome
    }
}
