//! Exit, halt and terminal selection, owner-exit retry and shutdown.

use crate::process_kernel::*;

impl ProcessKernel {
    #[cfg(feature = "beam")]
    pub(crate) fn activate_embedded_shutdown_authority(&mut self) {
        assert_eq!(
            self.shutdown_authority,
            KernelShutdownAuthority::Standalone,
            "a ProcessKernel embeds into one scheduler exactly once"
        );
        self.shutdown_authority = KernelShutdownAuthority::EmbeddedActive;
    }

    #[cfg(feature = "beam")]
    pub(crate) fn consume_embedded_shutdown_authority(&mut self) -> EmbeddedKernelShutdown<'_> {
        assert_eq!(
            self.shutdown_authority,
            KernelShutdownAuthority::EmbeddedActive,
            "scheduler shutdown consumes one active embedded kernel"
        );
        self.shutdown_authority = KernelShutdownAuthority::EmbeddedConsumed;
        EmbeddedKernelShutdown { kernel: self }
    }

    /// Restore the exact membership saved by one unwind-abandoned lease.
    ///
    /// Shutdown is an owner-entry boundary just like the run loop. It must
    /// settle recovery before enumerating residents because ordinary leasing
    /// deliberately fails closed while a recovery marker is armed.
    pub(crate) fn settle_resident_recovery(&mut self) -> Result<(), ResidentSeatError> {
        if self.residents.is_empty() && self.host_attachments.is_vacant() && self.fibers.is_empty()
        {
            return Ok(());
        }
        self.residents.claim_current_thread()?;
        while self.residents.restore_one_recovery()? {}
        Ok(())
    }

    /// Halt every resident while containing each independent terminal panic.
    pub(crate) fn shutdown_residents_contained(&mut self) -> std::thread::Result<()> {
        self.retire_selected_shutdown_ingress();
        // A unit-test fixture may move a completely drained Scheduler back to
        // its joiner after its claimed owner thread has finished. There is no
        // resident or exact attachment left to destroy in that state, so the
        // old owner need not be consulted. Any nonempty graph still enters the
        // ordinary home-checked shutdown path and fails closed on WrongHome.
        if self.residents.is_empty() && self.host_attachments.is_vacant() && self.fibers.is_empty()
        {
            return Ok(());
        }
        let mut first = None;
        let recovered = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.settle_resident_recovery()
                .expect("shutdown restores the exact unwind-abandoned resident")
        }));
        retain_first_panic(recovered, &mut first);
        let pids =
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.resident_pids())) {
                Ok(pids) => pids,
                Err(payload) => {
                    retain_first_panic(Err(payload), &mut first);
                    Vec::new()
                }
            };
        for pid in pids {
            let closed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                match self
                    .select_resident_halt(&pid)
                    .expect("a shutdown resident retains exact terminal authority")
                {
                    ResidentHaltStart::Ready(selected) => {
                        self.finish_selected_halt_terminal(selected);
                    }

                    ResidentHaltStart::Missing => {}
                }
            }));
            retain_first_panic(closed, &mut first);
        }
        first.map_or(Ok(()), Err)
    }

    /// Stop accepting external work while admitted residents finish cleanup.
    ///
    /// Accepted queues remain available to the ordinary drive loop. Resident
    /// effects retain their generation-checked lane until terminal retirement.
    #[doc(hidden)]
    pub fn begin_cooperative_shutdown(&mut self) {
        self.selected_ingress_gate.close();
        self.bounded_rx.close();
    }

    /// Retire selected ingress which cannot outlive this scheduler owner.
    ///
    /// Semantic-source destructors run inside explicit containment. A startup
    /// waiter receives either the already-built exact reason or a typed
    /// interruption before its ticket completes, so teardown cannot leave an
    /// impossible reason expectation or a stranded close owner.
    pub(crate) fn retire_selected_shutdown_ingress(&mut self) {
        self.selected_ingress_gate.close();
        self.external_ingress_active.store(false, Ordering::Release);
        self.bounded_rx.close();

        // Disconnect every previously issued unbounded sender only after the
        // shared gate is closed. A producer either finished its enqueue while
        // holding the gate, so the old receiver below observes it, or receives
        // its exact source/request back after this receiver is dropped.
        let (host_op_tx, host_op_rx) = std::sync::mpsc::channel();
        self.host_op_tx = host_op_tx;
        let host_op_rx = std::mem::replace(&mut self.host_op_rx, host_op_rx);
        let (spawn_child_tx, spawn_child_rx) = std::sync::mpsc::channel();
        self.spawn_child_tx = spawn_child_tx;
        let spawn_child_rx = std::mem::replace(&mut self.spawn_child_rx, spawn_child_rx);

        if let Some(pending) = self.pending_selected_off_vm_send.take() {
            let PendingSelectedOffVmSend {
                from: _,
                purpose,
                state,
            } = pending;
            let startup = match purpose {
                PendingSelectedHostPublicationPurpose::NativeExit { startup, .. } => startup,
                PendingSelectedHostPublicationPurpose::Exit { ack: Some(ack), .. } => {
                    ack.complete(Err(ProcessEffectError::ProcessGone));
                    None
                }
                #[cfg(feature = "beam")]
                PendingSelectedHostPublicationPurpose::Send { .. } => None,
                PendingSelectedHostPublicationPurpose::Exit { ack: None, .. } => None,
                #[cfg(not(feature = "beam"))]
                PendingSelectedHostPublicationPurpose::NativeSend { .. } => None,
                PendingSelectedHostPublicationPurpose::NativeTimer { ack, .. } => {
                    if let Some(ack) = ack {
                        ack.complete(Err(ProcessEffectError::VmStopped));
                    }
                    None
                }
            };
            let exact_reason = match state {
                PendingSelectedOffVmSendState::Owned(reason) => Some(reason),
                PendingSelectedOffVmSendState::Semantic(source) => {
                    if let Some(incident) = source.retire_with_incident() {
                        crate::host_attachment::retire_panic_contained(incident);
                    }
                    None
                }
                PendingSelectedOffVmSendState::Build {
                    owned,
                    plan,
                    retirement_incident: _,
                    wrap_native_timer: _,
                } => {
                    for role in owned {
                        if let Some(incident) = retire_selected_send_values(role) {
                            crate::host_attachment::retire_panic_contained(incident);
                        }
                    }
                    if let Some(incident) = retire_selected_send_values(plan) {
                        crate::host_attachment::retire_panic_contained(incident);
                    }
                    None
                }
                PendingSelectedOffVmSendState::NativeTimerWrap(payload) => {
                    if let Some(incident) = retire_selected_send_values(payload) {
                        crate::host_attachment::retire_panic_contained(incident);
                    }
                    None
                }
            };
            if let Some(startup) = startup {
                match exact_reason {
                    Some(reason) => startup.ticket.store_selected_reason(reason),
                    None => startup.ticket.interrupt_selected_reason(),
                }
                startup.ticket.complete();
            }
        }

        self.prepared_selected_native_timers.clear();
        for timer in std::mem::take(&mut self.selected_native_timer_owners) {
            if let Err(incident) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let _ = self.state.access_native_timer(&timer.timer_ref, true);
            })) {
                crate::host_attachment::retire_panic_contained(incident);
            }
        }

        while let Some(op) = self
            .peeked_trusted_host_op
            .take()
            .or_else(|| host_op_rx.try_recv().ok())
        {
            let retired = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match op {
                HostOp::Resident { op, .. } => op.reject_process_gone(),
                other => drop(other),
            }));
            if let Err(incident) = retired {
                crate::host_attachment::retire_panic_contained(incident);
            }
        }
        while let Ok(op) = self.bounded_rx.try_recv() {
            let retired = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match op {
                HostOp::Resident { op, .. } => op.reject_process_gone(),
                other => drop(other),
            }));
            if let Err(incident) = retired {
                crate::host_attachment::retire_panic_contained(incident);
            }
        }
        while let Some(request) = {
            #[cfg(feature = "beam")]
            let retained = self.retained_spawn_child_request.take();
            #[cfg(not(feature = "beam"))]
            let retained = None;
            retained.or_else(|| spawn_child_rx.try_recv().ok())
        } {
            let retired = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                request.reject_scheduler_stopped();
            }));
            if let Err(incident) = retired {
                crate::host_attachment::retire_panic_contained(incident);
            }
        }
        drop(host_op_rx);
        drop(spawn_child_rx);
    }

    /// Publish one heap-independent cross-scheduler exit through the exact
    /// destination signal recipe authority.
    ///
    /// The caller retains the queued source and passes a clone here. Every
    /// capacity rejection therefore precedes publication and can retry the
    /// same FIFO head. Scalar `normal` and `kill` reasons need no root role;
    /// every other reason enters the destination inventory exactly once.
    pub(crate) fn publish_selected_host_exit(
        &mut self,
        target: &DreamPid,
        from: &DreamPid,
        reason: OwnedTerm,
        normal_kills: bool,
    ) -> SelectedInboundExitPublication {
        let route = match self.state.prepare_resident_delivery_route(target) {
            Ok(Some(route)) => route,
            Ok(None) => {
                return SelectedInboundExitPublication::Settled {
                    retirement_incident: false,
                    incident: None,
                };
            }
            Err(()) => return SelectedInboundExitPublication::Retry,
        };
        let role_count = usize::from(!matches!(
            reason.as_portable_atom().map(|atom| atom.as_str()),
            Some("normal" | "kill")
        ));
        let mut roots = Vec::new();
        if roots.try_reserve_exact(role_count).is_err() || roots.capacity() < role_count {
            return SelectedInboundExitPublication::Retry;
        }
        let recipe = dreamvm_process::ResidentOwnedSendPayload::from_owned_message(reason)
            .into_exit_signal_with_storage(from.clone(), normal_kills, roots);
        let delivery = match route.prepare_signal_recipe_recover(recipe) {
            Ok(delivery) => delivery,
            Err((route, recipe)) => {
                let incident = retire_selected_send_values((route, recipe));
                if incident.is_some() {
                    return SelectedInboundExitPublication::Fatal {
                        retirement_incident: false,
                        incident,
                    };
                }
                return SelectedInboundExitPublication::Retry;
            }
        };
        let mut context = ResidentCallbackContext {
            state: &mut self.state,
            residents: ResidentAccess::Unleased(&mut self.residents),
            current_disposition: &Cell::new(CurrentLeaseDisposition::Restore),
            pending_selected_timer_delivery: None,
        };
        let incident =
            dreamvm_process::commit_prepared_resident_signal_delivery(&mut context, delivery).err();
        SelectedInboundExitPublication::Settled {
            retirement_incident: false,
            incident,
        }
    }

    /// Publish one heap-independent cross-scheduler exit through the exact
    /// destination signal recipe authority.
    ///
    /// The caller retains the queued source and passes a clone here. Every
    /// capacity rejection therefore precedes publication and can retry the
    /// same FIFO head. Scalar `normal` and `kill` reasons need no root role;
    /// every other reason enters the destination inventory exactly once.
    #[cfg(feature = "beam")]
    pub(crate) fn publish_selected_cross_sched_exit(
        &mut self,
        target: &DreamPid,
        from: &DreamPid,
        reason: OwnedTerm,
        link_exit: bool,
        priority: bool,
    ) -> SelectedInboundExitPublication {
        let route = match self.state.prepare_resident_delivery_route(target) {
            Ok(Some(route)) => route,
            Ok(None) => {
                return SelectedInboundExitPublication::Settled {
                    retirement_incident: false,
                    incident: None,
                };
            }
            Err(()) => return SelectedInboundExitPublication::Retry,
        };
        let reason_kind = match reason.as_portable_atom().map(|atom| atom.as_str()) {
            Some("normal") => dreamvm_process::SelectedInboundDistExitReasonKind::Normal,
            Some("kill") => dreamvm_process::SelectedInboundDistExitReasonKind::Kill,
            _ => dreamvm_process::SelectedInboundDistExitReasonKind::Abnormal,
        };
        let role_count = usize::from(
            reason_kind == dreamvm_process::SelectedInboundDistExitReasonKind::Abnormal,
        );
        let mut roots = Vec::new();
        if roots.try_reserve_exact(role_count).is_err() || roots.capacity() != role_count {
            return SelectedInboundExitPublication::Retry;
        }
        if role_count != 0 {
            roots.push(reason);
        }
        let recipe = match if priority {
            debug_assert!(!link_exit, "a priority alias exit is direct");
            dreamvm_process::ResidentSignalPublicationRecipe::selected_local_priority_exit(
                from.clone(),
                reason_kind,
                roots,
                None,
                true,
            )
        } else {
            dreamvm_process::ResidentSignalPublicationRecipe::selected_local_exit(
                from.clone(),
                reason_kind,
                roots,
                None,
                link_exit,
            )
        } {
            Ok(recipe) => recipe,
            Err(rejection) => {
                let incident = retire_selected_send_values((route, rejection.into_draft()));
                return SelectedInboundExitPublication::Fatal {
                    retirement_incident: false,
                    incident,
                };
            }
        };
        let delivery = match route.prepare_signal_recipe_recover(recipe) {
            Ok(delivery) => delivery,
            Err((route, recipe)) => {
                let incident = retire_selected_send_values((route, recipe));
                if incident.is_some() {
                    return SelectedInboundExitPublication::Fatal {
                        retirement_incident: false,
                        incident,
                    };
                }
                return SelectedInboundExitPublication::Retry;
            }
        };
        let mut context = ResidentCallbackContext {
            state: &mut self.state,
            residents: ResidentAccess::Unleased(&mut self.residents),
            current_disposition: &Cell::new(CurrentLeaseDisposition::Restore),
            pending_selected_timer_delivery: None,
        };
        let incident =
            dreamvm_process::commit_prepared_resident_signal_delivery(&mut context, delivery).err();
        SelectedInboundExitPublication::Settled {
            retirement_incident: false,
            incident,
        }
    }

    #[cfg(feature = "beam")]
    pub(crate) fn build_selected_inbound_exit_role(
        &self,
        recipe: &dreamvm_etf::SelectedEtfTermBuildRecipe,
    ) -> Result<(OwnedTerm, bool), SelectedInboundExitRoleBuildFailure> {
        use dreamvm_gc::OffVmOwnedTermBuildFailure as BuildFailure;
        use dreamvm_gc::ProcessRegionTermBuildPreparationFailure as PreparationFailure;
        use dreamvm_term::{
            RegionSetOwnerBuildRejection, RegionSetTermBuildRejection,
            TermBuildPlanPreparationRejection,
        };

        let plan = recipe.prepare_plan().map_err(|failure| match failure {
            RegionSetTermBuildRejection::Allocation => SelectedInboundExitRoleBuildFailure::Retry,
            _ => SelectedInboundExitRoleBuildFailure::Fatal,
        })?;
        dreamvm_gc::ProcessHeap::build_off_vm_owned_plan(
            self.state.term_domain_lease(),
            plan,
            |atom: erly_symbols::Atom| self.atom_table.intern(atom.as_str()),
        )
        .map_err(|failure| match failure {
            BuildFailure::Owner(RegionSetOwnerBuildRejection::AllocationFailure)
            | BuildFailure::Preparation(PreparationFailure::Plan(
                TermBuildPlanPreparationRejection::Allocation,
            ))
            | BuildFailure::Preparation(PreparationFailure::RootScratchAllocationFailure)
            | BuildFailure::Build(RegionSetTermBuildRejection::Allocation) => {
                SelectedInboundExitRoleBuildFailure::Retry
            }
            _ => SelectedInboundExitRoleBuildFailure::Fatal,
        })
    }

    /// Publish one direct pid-targeted inbound distribution exit.
    ///
    /// The stable resident route and exact role storage are reserved before
    /// either compiled ETF recipe enters a temporary owner. The reason and
    /// optional sequence label then become one allocation-complete signal
    /// recipe, so token installation cannot race ahead of or behind the exit.
    #[cfg(feature = "beam")]
    pub(crate) fn publish_selected_dist_exit(
        &mut self,
        target: &DreamPid,
        from: &DreamPid,
        envelope: dreamvm_resources::SelectedEtfExitEnvelope,
        link_exit: bool,
        target_kind: SelectedInboundExitTargetKind,
    ) -> SelectedInboundExitPublication {
        let route = match self.state.prepare_resident_delivery_route(target) {
            Ok(Some(route)) => route,
            Ok(None) => {
                return SelectedInboundExitPublication::Settled {
                    retirement_incident: false,
                    incident: None,
                };
            }
            Err(()) => return SelectedInboundExitPublication::Retry,
        };
        let (reason, trace) = envelope.into_parts();
        let rootless_noconnection = reason.is_noconnection();
        let reason_kind = if reason.is_normal() {
            dreamvm_process::SelectedInboundDistExitReasonKind::Normal
        } else if reason.is_kill() {
            dreamvm_process::SelectedInboundDistExitReasonKind::Kill
        } else {
            dreamvm_process::SelectedInboundDistExitReasonKind::Abnormal
        };
        let role_count = usize::from(
            reason_kind == dreamvm_process::SelectedInboundDistExitReasonKind::Abnormal,
        ) + usize::from(trace.is_some());
        let mut roots = Vec::new();
        if roots.try_reserve_exact(role_count).is_err() || roots.capacity() != role_count {
            return SelectedInboundExitPublication::Retry;
        }

        let mut retirement_incident = false;
        if rootless_noconnection {
            roots.push(OwnedTerm::portable_atom(erly_symbols::Atom::known(
                "noconnection",
            )));
        }
        if let Some(reason) = reason.into_recipe() {
            match self.build_selected_inbound_exit_role(reason.as_ref()) {
                Ok((reason, incident)) => {
                    retirement_incident |= incident;
                    roots.push(reason);
                }
                Err(SelectedInboundExitRoleBuildFailure::Retry) => {
                    let incident = retire_selected_send_values((route, roots));
                    if retirement_incident || incident.is_some() {
                        return SelectedInboundExitPublication::Fatal {
                            retirement_incident,
                            incident,
                        };
                    }
                    return SelectedInboundExitPublication::Retry;
                }
                Err(SelectedInboundExitRoleBuildFailure::Fatal) => {
                    let incident = retire_selected_send_values((route, roots));
                    return SelectedInboundExitPublication::Fatal {
                        retirement_incident,
                        incident,
                    };
                }
            }
        }

        let trace = if let Some(trace) = trace {
            let (label, metadata) = trace.into_parts();
            match self.build_selected_inbound_exit_role(label.as_ref()) {
                Ok((label, incident)) => {
                    retirement_incident |= incident;
                    roots.push(label);
                }
                Err(SelectedInboundExitRoleBuildFailure::Retry) => {
                    let incident = retire_selected_send_values((route, roots));
                    if retirement_incident || incident.is_some() {
                        return SelectedInboundExitPublication::Fatal {
                            retirement_incident,
                            incident,
                        };
                    }
                    return SelectedInboundExitPublication::Retry;
                }
                Err(SelectedInboundExitRoleBuildFailure::Fatal) => {
                    let incident = retire_selected_send_values((route, roots));
                    return SelectedInboundExitPublication::Fatal {
                        retirement_incident,
                        incident,
                    };
                }
            }
            Some(metadata)
        } else {
            None
        };

        let recipe = match match target_kind {
            SelectedInboundExitTargetKind::Process => {
                dreamvm_process::ResidentSignalPublicationRecipe::selected_inbound_dist_exit(
                    from.clone(),
                    reason_kind,
                    roots,
                    trace,
                    link_exit,
                )
            }
            SelectedInboundExitTargetKind::Alias { alias, priority } => {
                debug_assert!(!link_exit, "an ALTACT alias exit is direct");
                dreamvm_process::ResidentSignalPublicationRecipe::selected_inbound_dist_alias_exit(
                    from.clone(),
                    alias,
                    reason_kind,
                    roots,
                    trace,
                    priority,
                )
            }
        } {
            Ok(recipe) => recipe,
            Err(rejection) => {
                let incident = retire_selected_send_values((route, rejection.into_draft()));
                return SelectedInboundExitPublication::Fatal {
                    retirement_incident,
                    incident,
                };
            }
        };
        let delivery = match route.prepare_signal_recipe_recover(recipe) {
            Ok(delivery) => delivery,
            Err((route, recipe)) => {
                let incident = retire_selected_send_values((route, recipe));
                if retirement_incident || incident.is_some() {
                    return SelectedInboundExitPublication::Fatal {
                        retirement_incident,
                        incident,
                    };
                }
                return SelectedInboundExitPublication::Retry;
            }
        };
        let mut context = ResidentCallbackContext {
            state: &mut self.state,
            residents: ResidentAccess::Unleased(&mut self.residents),
            current_disposition: &Cell::new(CurrentLeaseDisposition::Restore),
            pending_selected_timer_delivery: None,
        };
        let incident =
            dreamvm_process::commit_prepared_resident_signal_delivery(&mut context, delivery).err();
        SelectedInboundExitPublication::Settled {
            retirement_incident,
            incident,
        }
    }

    /// Publish one selected remote monitor completion to its exact observer.
    ///
    /// The current origin relationship qualifies both the reference and the
    /// OTP-visible pid-or-name object before the destination route and reason
    /// owner are prepared. The signal remains the sole deactivation point, so
    /// an earlier local demonitor makes the arrival-ordered DOWN a no-op.
    #[cfg(feature = "beam")]
    pub(crate) fn publish_selected_dist_monitor_exit(
        &mut self,
        target: &DreamPid,
        ref_: &DreamRef,
        from: &dreamvm_resources::DistMonitorObject,
        reason: dreamvm_resources::SelectedEtfExitReason,
    ) -> SelectedInboundMonitorExitPublication {
        let origin = self
            .with_resident(target, |process| {
                let rare = process.rare_opt()?;
                Some((
                    rare.monitors_out.get(ref_)?.clone(),
                    rare.selected_monitor_tags.contains_key(ref_),
                ))
            })
            .flatten();
        let Some((origin, tagged)) = origin else {
            return SelectedInboundMonitorExitPublication::Settled {
                retirement_incident: false,
                incident: None,
            };
        };
        let object = match (origin, from) {
            (
                dreamvm_process::OutgoingMonitorTarget::Pid(stored),
                dreamvm_resources::DistMonitorObject::Pid(wire),
            ) if &stored == wire => dreamvm_process::signal_queue::MonitorObject::Pid(stored),
            (
                dreamvm_process::OutgoingMonitorTarget::Name { name, node, .. },
                dreamvm_resources::DistMonitorObject::Name(wire),
            ) if name.atom().as_str() == wire => {
                dreamvm_process::signal_queue::MonitorObject::Name { name, node }
            }
            _ => {
                return SelectedInboundMonitorExitPublication::Settled {
                    retirement_incident: false,
                    incident: None,
                };
            }
        };
        self.publish_selected_dist_monitor_exit_object(target, ref_, object, reason, tagged)
    }

    #[cfg(feature = "beam")]
    fn publish_selected_dist_monitor_exit_object(
        &mut self,
        target: &DreamPid,
        ref_: &DreamRef,
        object: dreamvm_process::signal_queue::MonitorObject,
        reason: dreamvm_resources::SelectedEtfExitReason,
        tagged: bool,
    ) -> SelectedInboundMonitorExitPublication {
        let route = match self.state.prepare_resident_delivery_route(target) {
            Ok(Some(route)) => route,
            Ok(None) => {
                return SelectedInboundMonitorExitPublication::Settled {
                    retirement_incident: false,
                    incident: None,
                };
            }
            Err(()) => return SelectedInboundMonitorExitPublication::Retry,
        };
        let mut roots = Vec::new();
        let cohort = if tagged {
            if roots.try_reserve_exact(2).is_err() || roots.capacity() != 2 {
                return SelectedInboundMonitorExitPublication::Retry;
            }
            None
        } else {
            match dreamvm_term::OwnedTermCohort::reserve_exact_storage(1) {
                Ok(roots) => Some(roots),
                Err(_) => return SelectedInboundMonitorExitPublication::Retry,
            }
        };
        let (reason, retirement_incident) = match self.build_selected_inbound_monitor_reason(reason)
        {
            Ok(ready) => ready,
            Err(SelectedInboundExitRoleBuildFailure::Retry) => {
                return SelectedInboundMonitorExitPublication::Retry;
            }
            Err(SelectedInboundExitRoleBuildFailure::Fatal) => {
                return SelectedInboundMonitorExitPublication::Fatal {
                    retirement_incident: false,
                    incident: None,
                };
            }
        };
        let recipe = if tagged {
            let tag = self
                .with_resident_mut(target, |process| {
                    process.rare_opt_mut()?.selected_monitor_tags.remove(ref_)
                })
                .flatten();
            let Some(tag) = tag else {
                let incident = retire_selected_send_values(reason);
                return SelectedInboundMonitorExitPublication::Fatal {
                    retirement_incident,
                    incident,
                };
            };
            roots.push(tag);
            roots.push(reason);
            dreamvm_process::ResidentSignalPublicationRecipe::tagged_down(
                ref_.clone(),
                object,
                roots,
            )
            .expect("one tagged monitor completion retains tag then reason")
        } else {
            let mut roots = cohort.expect("one untagged DOWN reserves cohort storage");
            roots.push(reason);
            let roots = dreamvm_term::OwnedTermCohort::from_preallocated(roots)
                .expect("one preallocated monitor reason forms one exact cohort");
            dreamvm_process::ResidentSignalPublicationRecipe::down(ref_.clone(), object, roots)
                .expect("one monitor completion retains one exact reason owner")
        };
        let delivery = match route.prepare_signal_recipe_recover(recipe) {
            Ok(delivery) => delivery,
            Err((route, recipe)) => {
                if tagged {
                    let (tag, reason) = recipe
                        .into_tagged_down_sources()
                        .expect("one rejected tagged DOWN retains its exact two roles");
                    let restored = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        self.with_resident_mut(target, |process| {
                            process
                                .rare_mut()
                                .selected_monitor_tags
                                .insert(ref_.clone(), tag)
                        })
                    }));
                    drop(route);
                    let mut incident = retire_selected_send_values(reason);
                    let restored_exact = match restored {
                        Ok(Some(None)) => true,
                        Ok(Some(Some(replaced))) => {
                            if let Some(later) = retire_selected_send_values(replaced) {
                                if incident.is_none() {
                                    incident = Some(later);
                                } else {
                                    crate::host_attachment::retire_panic_contained(later);
                                }
                            }
                            false
                        }
                        Ok(None) => false,
                        Err(later) => {
                            if incident.is_none() {
                                incident = Some(later);
                            } else {
                                crate::host_attachment::retire_panic_contained(later);
                            }
                            false
                        }
                    };
                    if restored_exact && !retirement_incident && incident.is_none() {
                        return SelectedInboundMonitorExitPublication::Retry;
                    }
                    return SelectedInboundMonitorExitPublication::Fatal {
                        retirement_incident,
                        incident,
                    };
                }
                let incident = retire_selected_send_values((route, recipe));
                if retirement_incident || incident.is_some() {
                    return SelectedInboundMonitorExitPublication::Fatal {
                        retirement_incident,
                        incident,
                    };
                }
                return SelectedInboundMonitorExitPublication::Retry;
            }
        };
        let mut context = ResidentCallbackContext {
            state: &mut self.state,
            residents: ResidentAccess::Unleased(&mut self.residents),
            current_disposition: &Cell::new(CurrentLeaseDisposition::Restore),
            pending_selected_timer_delivery: None,
        };
        let incident =
            dreamvm_process::commit_prepared_resident_signal_delivery(&mut context, delivery).err();
        SelectedInboundMonitorExitPublication::Settled {
            retirement_incident,
            incident,
        }
    }

    /// Complete one selected remote monitor through an off-VM channel alias.
    ///
    /// The exact callback route remains reserved across the bounded reason
    /// build. Ready first retires local monitor bookkeeping, then invokes the
    /// one-shot callback under panic containment. No process or resident root
    /// authority is fabricated for this rootless destination.
    #[cfg(feature = "beam")]
    pub(crate) fn publish_selected_dist_channel_monitor_exit(
        &mut self,
        ref_: &DreamRef,
        reason: dreamvm_resources::SelectedEtfExitReason,
    ) -> SelectedInboundMonitorExitPublication {
        let prepared = match self.state.prepare_selected_channel_monitor_down(ref_) {
            Ok(Some(prepared)) => prepared,
            Ok(None) => {
                return SelectedInboundMonitorExitPublication::Settled {
                    retirement_incident: false,
                    incident: None,
                };
            }
            Err(()) => return SelectedInboundMonitorExitPublication::Retry,
        };
        let (reason, retirement_incident) = match self.build_selected_inbound_monitor_reason(reason)
        {
            Ok(ready) => ready,
            Err(SelectedInboundExitRoleBuildFailure::Retry) => {
                return SelectedInboundMonitorExitPublication::Retry;
            }
            Err(SelectedInboundExitRoleBuildFailure::Fatal) => {
                return SelectedInboundMonitorExitPublication::Fatal {
                    retirement_incident: false,
                    incident: None,
                };
            }
        };
        let sender = self.state.commit_selected_channel_monitor_down(prepared);
        let incident = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match sender {
            Some(sender) => sender.server_down_owned(reason),
            None => drop(reason),
        }))
        .err();
        match incident {
            Some(incident) => SelectedInboundMonitorExitPublication::Fatal {
                retirement_incident,
                incident: Some(incident),
            },
            None => SelectedInboundMonitorExitPublication::Settled {
                retirement_incident,
                incident: None,
            },
        }
    }

    /// Tear down an async or thread process whose body could not be launched
    /// after its pid and bridge were installed.
    ///
    /// This is the synchronous rollback half of process-home construction. It
    /// revokes resource-owner capabilities before removing the process and
    /// closes the installed bridge so a constructor panic or OS-thread spawn
    /// error cannot leave a live, registered pid behind.
    #[doc(hidden)]
    pub fn reap_failed_process_home_spawn(&mut self, pid: &DreamPid) {
        if pid.local_parts(self.state().identity_domain()).is_none() {
            return;
        }
        self.exit_process(pid, ExitReason::Kill);
    }

    /// Select one exact off-slot terminal before ordered external cleanup.
    pub(crate) fn select_resident_exit(
        &mut self,
        pid: &DreamPid,
        reason: ExitReason,
    ) -> Result<ResidentTerminalStart, ResidentTerminalPrepareError> {
        self.select_resident_exit_with_mode(pid, reason, ResidentExitMode::Ordinary, None, None)
    }

    /// Cancel a remaining host through its original selected terminal owner.
    pub(crate) fn select_hosted_shutdown(
        &mut self,
        pid: &DreamPid,
    ) -> Result<ResidentTerminalStart, ResidentTerminalPrepareError> {
        #[cfg(feature = "beam")]
        if matches!(
            self.residents
                .with_beam_task(pid, |task| task.original_rust_apply_parent().is_some()),
            Ok(Some(true))
        ) && !self.host_attachments.reserve_apply_restore()
        {
            // Reservation and the existing restoration below are synchronous
            // in this owner turn, with no intervening attachment producer.
            return Err(ResidentTerminalPrepareError::CleanupAllocation);
        }
        let mut selected = match self.select_resident_exit(pid, ExitReason::Normal)? {
            ResidentTerminalStart::Ready(selected) => selected,
            other => return Ok(other),
        };
        selected.prepared.host_exit_policy =
            crate::host_attachment::HostTerminalExitPolicy::ShutdownCancellation;
        let reason = OwnedTerm::portable_atom(erly_symbols::Atom::known("shutdown"));
        match self.prepare_selected_resident_terminal_inner(selected, Some(reason), false) {
            Ok(Some(prepared)) => Ok(ResidentTerminalStart::Prepared(prepared)),
            Ok(None) => Ok(ResidentTerminalStart::Deferred),
            Err(failure) => {
                let disposition = failure.disposition();
                let (selected, reason) = failure.into_terminal_and_preselection_replacement();
                self.park_live_panic_selection(
                    selected,
                    LivePanicOwnerExitPayload::Owned {
                        reason,
                        containment: false,
                    },
                    0,
                    disposition,
                )
            }
        }
    }

    #[cfg(feature = "beam")]
    pub(crate) fn hosted_shutdown_pids(&self) -> Vec<DreamPid> {
        let mut pids = self.rust_host_pids();
        // An applied BEAM task owns the original parked Rust home itself.
        // It is absent from the live attachment map until terminal restore.
        self.residents.visit_residents(|process| {
            if matches!(
                self.residents.with_beam_task(&process.pid, |task| task
                    .original_rust_apply_parent()
                    .is_some()),
                Ok(Some(true))
            ) {
                pids.push(process.pid.clone());
            }
        });
        pids
    }

    /// Cancel remaining hosted drivers without invoking orderly callbacks.
    /// Existing closing attachments remain until their original completion.
    #[doc(hidden)]
    pub fn begin_hosted_shutdown(&mut self) {
        let pids: Vec<_> = self.host_attachments.pids().cloned().collect();
        for pid in pids {
            let selected = match self.select_hosted_shutdown(&pid) {
                Ok(selected) => selected,
                Err(
                    ResidentTerminalPrepareError::CleanupAllocation
                    | ResidentTerminalPrepareError::Resident(ResidentSeatError::Allocation),
                ) => continue,
                Err(error) => panic!("shutdown hosted terminal authority changed: {error:?}"),
            };
            match selected {
                ResidentTerminalStart::Ready(selected) => {
                    self.finish_selected_resident_terminal(selected)
                }
                ResidentTerminalStart::Prepared(prepared) => {
                    self.finish_prepared_selected_resident_terminal(prepared)
                }
                ResidentTerminalStart::Deferred | ResidentTerminalStart::Missing => {}
            }
        }
    }

    /// Whether original hosted terminal or driver retirement custody remains.
    #[doc(hidden)]
    pub fn hosted_shutdown_pending(&self) -> bool {
        if !self.host_attachments.is_vacant() {
            return true;
        }
        #[cfg(feature = "beam")]
        {
            let mut parked = false;
            self.residents.visit_residents(|process| {
                parked |= matches!(
                    self.residents.with_beam_task(&process.pid, |task| task
                        .original_rust_apply_parent()
                        .is_some()),
                    Ok(Some(true))
                );
            });
            parked
        }
        #[cfg(not(feature = "beam"))]
        {
            false
        }
    }

    /// Select one queue-cap terminal and retain its rootless reason recipe
    /// until the exact process heap is available to build it.
    pub(crate) fn select_pending_work_overflow_exit(
        &mut self,
        pid: &DreamPid,
        kind: dreamvm_process::PendingWorkKind,
        limit: dreamvm_process::PendingWorkLimit,
    ) -> Result<ResidentTerminalStart, ResidentTerminalPrepareError> {
        self.select_resident_exit_with_mode(
            pid,
            ExitReason::Normal,
            ResidentExitMode::Ordinary,
            None,
            Some(PendingWorkOverflowReason { kind, limit }),
        )
    }

    /// Claim and select one exact pre-ready child close request.
    ///
    /// An already-claimed request is inert. A stale or missing request's first
    /// claimant completes only that request's waiter. A matching request
    /// returns the selected terminal, whose resident-owned cleanup completes
    /// that same waiter only after the composite close publishes `Dead` and
    /// releases its process seat.
    pub(crate) fn select_startup_close_request(
        &mut self,
        pid: &DreamPid,
        generation: dreamvm_process::DirectoryGeneration,
        kind: crate::spawn_child::ChildExecutionKind,
        reason: ExitReason,
        ticket: &Arc<crate::spawn_child::StartupCloseTicket>,
    ) -> Result<Option<SelectedResidentTerminal>, ResidentTerminalPrepareError> {
        if !ticket.claim() {
            return Ok(None);
        }
        let selected = self.select_resident_exit_with_mode(
            pid,
            reason,
            ResidentExitMode::StartupClose {
                generation,
                kind,
                ticket,
            },
            None,
            None,
        )?;
        match selected {
            ResidentTerminalStart::Ready(selected) => Ok(Some(selected)),
            ResidentTerminalStart::Missing => {
                ticket.complete();
                Ok(None)
            }
            ResidentTerminalStart::Deferred => {
                unreachable!("a pre-ready child close cannot defer")
            }

            ResidentTerminalStart::Prepared(_) => {
                unreachable!("a pre-ready child close cannot already be prepared")
            }
        }
    }

    /// Select an unclaimed startup close carrying one detached reason role.
    pub(crate) fn select_owned_startup_close_request(
        &mut self,
        pid: &DreamPid,
        generation: dreamvm_process::DirectoryGeneration,
        kind: crate::spawn_child::ChildExecutionKind,
        reason: dreamvm_process::SelectedStartupCloseReason,
        ticket: &Arc<crate::spawn_child::StartupCloseTicket>,
    ) -> Result<ResidentTerminalStart, ResidentTerminalPrepareError> {
        self.select_owned_startup_close_request_inner(pid, generation, kind, reason, ticket, false)
    }

    /// Select an exact admission-abort close whose cleanup incidents cannot
    /// replace the builder result already chosen for the waiting caller.
    pub(crate) fn select_owned_child_admission_abort(
        &mut self,
        pid: &DreamPid,
        generation: dreamvm_process::DirectoryGeneration,
        kind: crate::spawn_child::ChildExecutionKind,
        reason: dreamvm_process::SelectedStartupCloseReason,
        ticket: &Arc<crate::spawn_child::StartupCloseTicket>,
    ) -> Result<ResidentTerminalStart, ResidentTerminalPrepareError> {
        self.select_owned_startup_close_request_inner(pid, generation, kind, reason, ticket, true)
    }

    fn select_owned_startup_close_request_inner(
        &mut self,
        pid: &DreamPid,
        generation: dreamvm_process::DirectoryGeneration,
        kind: crate::spawn_child::ChildExecutionKind,
        reason: dreamvm_process::SelectedStartupCloseReason,
        ticket: &Arc<crate::spawn_child::StartupCloseTicket>,
        absorb_cleanup_incidents: bool,
    ) -> Result<ResidentTerminalStart, ResidentTerminalPrepareError> {
        if !ticket.claim() {
            return Ok(ResidentTerminalStart::Missing);
        }
        let reason = reason.into_owned();
        ticket.store_selected_reason(reason.clone());
        self.select_owned_startup_close_inner(
            pid,
            reason,
            ResidentExitMode::StartupClose {
                generation,
                kind,
                ticket,
            },
            false,
            absorb_cleanup_incidents,
        )
    }

    /// Continue one runtime-selected startup close from its exact owner claim.
    pub(crate) fn select_claimed_startup_close_request(
        &mut self,
        pid: &DreamPid,
        generation: dreamvm_process::DirectoryGeneration,
        reason: crate::spawn_child::ChildCloseReason,
        ticket: &Arc<crate::spawn_child::StartupCloseTicket>,
    ) -> Result<ResidentTerminalStart, ResidentTerminalPrepareError> {
        let mode = ResidentExitMode::ClaimedStartupClose { generation, ticket };
        match reason {
            crate::spawn_child::ChildCloseReason::Kill => {
                let selected =
                    self.select_resident_exit_with_mode(pid, ExitReason::Kill, mode, None, None)?;
                Ok(match selected {
                    ResidentTerminalStart::Ready(mut selected) => {
                        selected.prepared.startup_selected = true;
                        ResidentTerminalStart::Ready(selected)
                    }
                    ResidentTerminalStart::Missing => {
                        ticket.complete();
                        ResidentTerminalStart::Missing
                    }
                    ResidentTerminalStart::Deferred | ResidentTerminalStart::Prepared(_) => {
                        unreachable!("a claimed startup close begins from one ready selection")
                    }
                })
            }
            crate::spawn_child::ChildCloseReason::Owned(reason) => {
                let reason = reason.into_owned();
                ticket.store_selected_reason(reason.clone());
                self.select_owned_startup_close_inner(pid, reason, mode, true, false)
            }
            crate::spawn_child::ChildCloseReason::Source(_) => {
                unreachable!("a native source is built before claimed owner-exit selection")
            }
        }
    }

    fn select_claimed_owned_startup_close(
        &mut self,
        pid: &DreamPid,
        generation: dreamvm_process::DirectoryGeneration,
        reason: OwnedTerm,
        ticket: &Arc<crate::spawn_child::StartupCloseTicket>,
    ) -> Result<ResidentTerminalStart, ResidentTerminalPrepareError> {
        ticket.store_selected_reason(reason.clone());
        self.select_owned_startup_close_inner(
            pid,
            reason,
            ResidentExitMode::ClaimedStartupClose { generation, ticket },
            true,
            false,
        )
    }

    fn select_owned_startup_close_inner(
        &mut self,
        pid: &DreamPid,
        replacement: OwnedTerm,
        mode: ResidentExitMode<'_>,
        startup_selected: bool,
        absorb_cleanup_incidents: bool,
    ) -> Result<ResidentTerminalStart, ResidentTerminalPrepareError> {
        let ticket = match &mode {
            ResidentExitMode::StartupClose { ticket, .. }
            | ResidentExitMode::ClaimedStartupClose { ticket, .. } => Arc::clone(ticket),
            ResidentExitMode::Ordinary => {
                unreachable!("an owned startup close retains one exact ticket")
            }
        };
        let mut selected =
            match self.select_resident_exit_with_mode(pid, ExitReason::Normal, mode, None, None)? {
                ResidentTerminalStart::Ready(selected) => selected,
                ResidentTerminalStart::Missing => {
                    ticket.complete();
                    return Ok(ResidentTerminalStart::Missing);
                }
                ResidentTerminalStart::Deferred | ResidentTerminalStart::Prepared(_) => {
                    unreachable!("a startup close preselection cannot already be prepared")
                }
            };
        selected.prepared.startup_selected = startup_selected;
        selected.prepared.absorb_holder_drop_panic = absorb_cleanup_incidents;
        match self.prepare_selected_resident_terminal_inner(selected, Some(replacement), false) {
            Ok(Some(prepared)) => Ok(ResidentTerminalStart::Prepared(prepared)),
            Ok(None) => Ok(ResidentTerminalStart::Deferred),
            Err(failure) => {
                let disposition = failure.disposition();
                let (selected, replacement) = failure.into_terminal_and_preselection_replacement();
                self.park_live_panic_selection(
                    selected,
                    LivePanicOwnerExitPayload::Owned {
                        reason: replacement,
                        containment: false,
                    },
                    0,
                    disposition,
                )
            }
        }
    }

    pub(crate) fn select_resident_exit_with_mode(
        &mut self,
        pid: &DreamPid,
        reason: ExitReason,
        mode: ResidentExitMode<'_>,
        preclose_panic: Option<crate::host_attachment::HostPanic>,
        pending_work_overflow: Option<PendingWorkOverflowReason>,
    ) -> Result<ResidentTerminalStart, ResidentTerminalPrepareError> {
        self.select_resident_exit_with_terminal_purpose(
            pid,
            reason,
            mode,
            preclose_panic,
            pending_work_overflow,
            false,
            None,
        )
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "the exact terminal producer joins original cause, policy, and optional preadmitted cleanup"
    )]
    pub(crate) fn select_resident_exit_with_terminal_purpose(
        &mut self,
        pid: &DreamPid,
        reason: ExitReason,
        mode: ResidentExitMode<'_>,
        preclose_panic: Option<crate::host_attachment::HostPanic>,
        pending_work_overflow: Option<PendingWorkOverflowReason>,
        port_signal_terminal: bool,
        cleanup_hint: Option<PreparedResidentTerminalCleanupOwner>,
    ) -> Result<ResidentTerminalStart, ResidentTerminalPrepareError> {
        #[cfg(feature = "beam")]
        let mut cleanup_hint = cleanup_hint;
        let mut preclose_panic = preclose_panic;
        #[cfg(feature = "beam")]
        let mut reason = reason;
        #[cfg(feature = "beam")]
        if cleanup_hint.is_none()
            && let Ok(Some(restored)) = self.restore_rust_apply_for_terminal(pid)
        {
            let RestoredRustApplyTerminal {
                mut cleanup,
                reason: child_reason,
                force_immediate,
                incident,
            } = restored;
            if force_immediate {
                reason = ExitReason::Kill;
            }
            cleanup.active_reason_retirement = child_reason;
            if let Some(incident) = incident {
                retain_first_panic(Err(incident), &mut preclose_panic);
            }
            cleanup_hint = Some(cleanup);
        }
        let Self {
            state,
            residents,
            host_attachments,
            fibers,
            #[cfg(feature = "beam")]
            vm_registries,
            ..
        } = self;
        residents
            .claim_current_thread()
            .map_err(ResidentTerminalPrepareError::Resident)?;

        // An absent startup target has no pending-index seat.
        // Return Missing so the caller completes only its claimed stale ticket.
        if !matches!(mode, ResidentExitMode::Ordinary)
            && residents
                .observe(pid)
                .map_err(ResidentTerminalPrepareError::Resident)?
                .is_none()
        {
            return Ok(ResidentTerminalStart::Missing);
        }
        let retry = residents
            .prepare_pending_pid(pid, PendingResidentKind::OwnerExit)
            .map_err(ResidentTerminalPrepareError::Resident)?;
        let Some(mut lease) = residents
            .lease_pid(pid)
            .map_err(ResidentTerminalPrepareError::Resident)?
        else {
            return Ok(ResidentTerminalStart::Missing);
        };
        if let ResidentExitMode::StartupClose {
            generation,
            kind,
            ticket,
        } = &mode
            && !lease.startup_cleanup_matches_close(pid, *generation, *kind, ticket)
        {
            lease.finish_parked();
            return Ok(ResidentTerminalStart::Missing);
        }

        if let ResidentExitMode::ClaimedStartupClose { generation, ticket } = &mode
            && !lease.startup_cleanup_matches_claimed_close(pid, *generation, ticket)
        {
            lease.finish_parked();
            return Ok(ResidentTerminalStart::Missing);
        }

        // Exiting is a liveness verdict, not an admitted terminal owner.
        // Parked max-heap GC sets it before requesting the original killed
        // fanout. Only a retained purpose/reason or completed physical exit
        // can make this selection a duplicate.
        if lease.body().pending_owner_exit.is_some()
            || lease.body().process.has_pending_owner_exit_reason()
            || matches!(lease.process().status, ProcessStatus::Exited)
        {
            if let Some(incident) = preclose_panic.take() {
                crate::host_attachment::retire_panic_contained(incident);
            }
            let _ = reason;
            lease.finish_parked();
            let _ = retry;
            return Ok(ResidentTerminalStart::Deferred);
        }

        let trace_blocked_host = match lease.terminal_attachment() {
            ResidentTerminalAttachment::RustHost(key)
                if host_attachments.receive_trace_pending(pid) =>
            {
                Some(key)
            }
            ResidentTerminalAttachment::None
            | ResidentTerminalAttachment::RustHost(_)
            | ResidentTerminalAttachment::Fiber(_) => None,
        };
        let preparation = match cleanup_hint {
            Some(cleanup) => {
                prepare_resident_terminal_with_cleanup(&lease, host_attachments, fibers, cleanup)
            }
            None => prepare_resident_terminal(&lease, host_attachments, fibers),
        };
        let mut prepared = match preparation {
            Ok(prepared) => prepared,
            Err(ResidentTerminalPrepareError::CleanupAllocation) => {
                let admission = TerminalCleanupAdmission {
                    #[cfg(feature = "beam")]
                    cold: preclose_panic.map(TerminalCleanupAdmissionCold::Incident),
                    directory: lease.address().directory_generation(),
                    #[cfg(not(feature = "beam"))]
                    incident: preclose_panic,
                    force_immediate: reason.is_kill() || mode.force_immediate(),
                    containment: false,
                    pending_work_overflow,
                    #[cfg(feature = "beam")]
                    port_signal_terminal,
                    #[cfg(feature = "beam")]
                    schedule_exit_entry_published: false,
                    attempt: 0,
                    retry_not_before_ms: dreamvm_timer::now_ms(),
                };
                lease
                    .process_mut()
                    .restore_claimed_owner_exit_reason(reason);
                park_terminal_cleanup_admission_on_lease(lease, admission, retry);
                return Ok(ResidentTerminalStart::Deferred);
            }
            Err(error) => {
                lease.finish_parked();
                return Err(error);
            }
        };

        #[cfg(feature = "beam")]
        {
            prepared.port_signal_terminal = port_signal_terminal;
        }
        #[cfg(not(feature = "beam"))]
        let _ = port_signal_terminal;
        if prepared.holder_drop_panic.is_none() {
            prepared.holder_drop_panic = preclose_panic;
        }
        #[cfg(feature = "beam")]
        {
            match snapshot_selected_exit_trace(vm_registries.as_deref(), lease.process()) {
                Ok((exit_traces, trace_incident)) => {
                    prepared.cleanup.exit_traces = exit_traces;
                    if let Some(incident) = trace_incident {
                        retain_first_panic(Err(incident), &mut prepared.holder_drop_panic);
                    }
                }
                Err(()) => prepared.exit_trace_snapshot_pending = true,
            }
        }

        prepared.host_exit_policy = if reason.is_kill() {
            crate::host_attachment::HostTerminalExitPolicy::UntrappableKill
        } else {
            crate::host_attachment::HostTerminalExitPolicy::Orderly
        };
        if let Some(key) = trace_blocked_host {
            prepared.force_immediate = reason.is_kill() || mode.force_immediate();
            lease.process_mut().transition_to_exiting(ExitStatusReason {
                is_normal: pending_work_overflow.is_none() && reason.is_normal(),
            });
            assert!(
                host_attachments.arm_exit_behind_receive_trace(
                    pid,
                    lease.address().directory_generation(),
                    key,
                ),
                "a trace-blocked terminal arms the same exact host"
            );
            park_selected_owner_exit_on_lease(
                lease,
                SelectedResidentTerminal {
                    prepared,
                    reason,
                    halted: false,
                    retry: Some(retry),
                },
                false,
                pending_work_overflow,
                0,
                dreamvm_timer::now_ms(),
            );
            return Ok(ResidentTerminalStart::Deferred);
        }

        if let Some(pending_work_overflow) = pending_work_overflow {
            let reproject = matches!(prepared.attachment, PreparedTerminalAttachment::Fiber(_));
            #[cfg(not(feature = "beam"))]
            let reproject =
                reproject || lease.execution_kind() == ResidentExecutionKind::PendingSpawn;
            if reproject {
                prepared.reproject_selected_holder(
                    &mut lease,
                    state.term_domain_lease(),
                    host_attachments,
                    fibers,
                )?;
            }
            prepared.force_immediate = false;
            lease
                .process_mut()
                .transition_to_exiting(ExitStatusReason { is_normal: false });
            park_selected_owner_exit_on_lease(
                lease,
                SelectedResidentTerminal {
                    prepared,
                    reason,
                    halted: false,
                    retry: Some(retry),
                },
                false,
                Some(pending_work_overflow),
                0,
                dreamvm_timer::now_ms(),
            );
            return Ok(ResidentTerminalStart::Deferred);
        }

        {
            prepared.force_immediate = reason.is_kill() || mode.force_immediate();
            lease.finish_parked();
            Ok(ResidentTerminalStart::Ready(SelectedResidentTerminal {
                prepared,
                reason,
                halted: false,
                retry: Some(retry),
            }))
        }
    }

    /// Select one exact halt terminal without running a host callback.
    pub(crate) fn select_resident_halt(
        &mut self,
        pid: &DreamPid,
    ) -> Result<ResidentHaltStart, ResidentTerminalPrepareError> {
        self.residents
            .claim_current_thread()
            .map_err(ResidentTerminalPrepareError::Resident)?;
        let Some(mut lease) = self
            .residents
            .lease_pid(pid)
            .map_err(ResidentTerminalPrepareError::Resident)?
        else {
            return Ok(ResidentHaltStart::Missing);
        };
        let prepared = take_reprojected_pending_terminal_for_halt(
            &mut lease,
            &self.host_attachments,
            &self.fibers,
        )
        .and_then(|pending| match pending {
            Some(prepared) => Ok(prepared.into_halt()),
            None => prepare_resident_terminal_record(&lease, &self.host_attachments, &self.fibers)
                .map(|record| SelectedResidentHalt {
                    record,
                    cleanup: None,
                }),
        });
        let mut prepared = match prepared {
            Ok(prepared) => prepared,
            Err(error) => {
                lease.finish_parked();
                return Err(error);
            }
        };

        {
            let startup_selected = if prepared.startup_selected
                || lease.retire_completed_startup_terminal()
                || lease.startup_terminal_is_selected()
            {
                true
            } else {
                let reason = dreamvm_process::SelectedStartupCloseReason::from_owned(
                    OwnedTerm::portable_atom(erly_symbols::Atom::known("normal")),
                );
                if lease.select_owned_startup_terminal(reason) {
                    // A halt interrupts an unfinished initializer; its synthetic
                    // cleanup reason is not an initializer failure. A ready
                    // winner removes this cleanup, and earlier selected startup
                    // terminals retain their original ticket result above.
                    if let Some(cleanup) = lease.body().startup_cleanup.as_ref() {
                        cleanup.interrupt_selected_reason();
                    }
                    true
                } else {
                    lease.retire_completed_startup_terminal()
                        || lease.startup_terminal_is_selected()
                }
            };
            if !startup_selected {
                lease.finish_parked();
                return Err(ResidentTerminalPrepareError::StartupTerminalChanged);
            }
            prepared.startup_selected = true;
        }
        lease.finish_parked();
        Ok(ResidentHaltStart::Ready(prepared))
    }

    /// Select the rootless completion fence for one deferred selected host.
    ///
    /// The parked prepared transaction owns every reason carrier. The host
    /// task consumed only its callback role, so this fence never reconstructs
    /// a resident term or accepts a caller-supplied replacement reason.
    pub(crate) fn select_hosted_exit_owned_completion(
        &mut self,
        pid: &DreamPid,
    ) -> Result<ResidentTerminalStart, ResidentTerminalPrepareError> {
        let Self {
            state,
            residents,
            host_attachments,
            fibers,
            ..
        } = self;
        if !residents.has_deferred_selected_close(pid) {
            return Ok(ResidentTerminalStart::Missing);
        }
        let retry = residents
            .prepare_pending_deferred_selected_closing(pid, PendingResidentKind::OwnerExit)
            .map_err(ResidentTerminalPrepareError::Resident)?;
        let Some(mut claim) = claim_deferred_selected_owner_exit(residents, pid)? else {
            return Ok(ResidentTerminalStart::Missing);
        };
        {
            let lease = claim
                .lease
                .as_mut()
                .expect("an armed deferred completion retains its resident");
            let prepared = claim
                .prepared
                .as_mut()
                .expect("an armed deferred completion retains its transaction");
            prepared.prepared.reproject_selected_holder(
                lease,
                state.term_domain_lease(),
                host_attachments,
                fibers,
            )?;
        }
        let (lease, mut prepared) = claim.into_parts();
        let attempt = prepared.retry_attempt();
        let closing = lease
            .prepare_closing_disposition(&prepared.closing, prepared.prepared.cleanup.owner_exit());
        prepared.retain_retry(retry, attempt);
        lease.finish_parked_closing(closing);
        Ok(ResidentTerminalStart::Prepared(prepared))
    }

    /// Select one rootless supervised-host watcher outcome under the selected
    /// ownership model.
    ///
    /// Auxiliary completion never claims the parked close. A retained
    /// terminal-producer cancellation consumes the ordinary owned completion
    /// fence. A retained producer panic first reserves the shared retry index,
    /// then moves the full prepared close and rootless DTO into one atomic
    /// pending purpose.
    pub(crate) fn select_supervised_host_task_stopped(
        &mut self,
        pid: &DreamPid,
        role: SupervisedHostTaskRole,
        outcome: SupervisedHostTaskOutcome,
    ) -> Result<ResidentTerminalStart, ResidentTerminalPrepareError> {
        self.residents
            .claim_current_thread()
            .map_err(ResidentTerminalPrepareError::Resident)?;
        let selected = if self.residents.has_deferred_selected_close(pid) {
            let Some(mut claim) = claim_deferred_selected_owner_exit(&mut self.residents, pid)?
            else {
                return Ok(ResidentTerminalStart::Missing);
            };
            let prepared = claim
                .prepared
                .as_mut()
                .expect("the watcher retains the exact close");
            prepared
                .prepared
                .refresh_selected_host_phase(&self.host_attachments)?;
            prepared
                .prepared
                .classify_selected_supervised_host_stop(role, outcome)
        } else {
            let Some(lease) = self
                .residents
                .lease_pid(pid)
                .map_err(ResidentTerminalPrepareError::Resident)?
            else {
                return Ok(ResidentTerminalStart::Missing);
            };
            let prepared =
                match prepare_resident_terminal(&lease, &self.host_attachments, &self.fibers) {
                    Ok(prepared) => prepared,
                    Err(error) => {
                        lease.finish_parked();
                        return Err(error);
                    }
                };
            let selected = prepared.classify_selected_supervised_host_stop(role, outcome);
            lease.finish_parked();
            selected
        };
        match selected? {
            SelectedSupervisedHostStop::AuxiliaryDeferred => Ok(ResidentTerminalStart::Deferred),
            SelectedSupervisedHostStop::CompleteRetained => {
                self.select_hosted_exit_owned_completion(pid)
            }
            SelectedSupervisedHostStop::ReplaceDeferred { message } => {
                let retry = self
                    .residents
                    .prepare_pending_deferred_selected_closing(pid, PendingResidentKind::OwnerExit)
                    .map_err(ResidentTerminalPrepareError::Resident)?;
                let Some(claim) = claim_deferred_selected_owner_exit(&mut self.residents, pid)?
                else {
                    return Ok(ResidentTerminalStart::Missing);
                };
                claim.park_override(retry, message, 0, dreamvm_timer::now_ms());
                Ok(ResidentTerminalStart::Deferred)
            }
            SelectedSupervisedHostStop::LivePanicked { message } => {
                self.select_live_panicked_host_exit(pid, message)
            }
            SelectedSupervisedHostStop::LiveCancelled => self.select_resident_exit_with_mode(
                pid,
                ExitReason::Normal,
                ResidentExitMode::Ordinary,
                None,
                None,
            ),
        }
    }

    pub(crate) fn select_live_panicked_host_exit(
        &mut self,
        pid: &DreamPid,
        message: RustPanicMessage,
    ) -> Result<ResidentTerminalStart, ResidentTerminalPrepareError> {
        let selected = match self.select_resident_exit_with_mode(
            pid,
            ExitReason::Normal,
            ResidentExitMode::Ordinary,
            None,
            None,
        )? {
            ResidentTerminalStart::Ready(selected) => selected,
            ResidentTerminalStart::Missing => return Ok(ResidentTerminalStart::Missing),
            ResidentTerminalStart::Deferred | ResidentTerminalStart::Prepared(_) => {
                unreachable!("preselection does not invoke the live host callback")
            }
        };
        let payload = match build_live_panic_reason(self.state.term_domain_lease(), message) {
            Ok(reason) => LivePanicOwnerExitPayload::Owned {
                reason: Some(reason),
                containment: false,
            },
            Err((payload, disposition)) => {
                return self.park_live_panic_selection(selected, payload, 0, disposition);
            }
        };
        self.prepare_live_panic_selection(selected, payload, 0)
    }

    pub(crate) fn select_owned_replacement_host_exit(
        &mut self,
        pid: &DreamPid,
        replacement: OwnedTerm,
    ) -> Result<ResidentTerminalStart, ResidentTerminalPrepareError> {
        self.select_owned_replacement_host_exit_with_cleanup(pid, replacement, None, None, false)
    }

    pub(crate) fn select_owned_replacement_host_exit_with_cleanup(
        &mut self,
        pid: &DreamPid,
        replacement: OwnedTerm,
        cleanup: Option<PreparedResidentTerminalCleanupOwner>,
        incident: Option<crate::host_attachment::HostPanic>,
        force_immediate: bool,
    ) -> Result<ResidentTerminalStart, ResidentTerminalPrepareError> {
        let selected = match self.select_resident_exit_with_terminal_purpose(
            pid,
            if force_immediate {
                ExitReason::Kill
            } else {
                ExitReason::Normal
            },
            ResidentExitMode::Ordinary,
            incident,
            None,
            false,
            cleanup,
        )? {
            ResidentTerminalStart::Ready(selected) => selected,
            ResidentTerminalStart::Missing => return Ok(ResidentTerminalStart::Missing),
            ResidentTerminalStart::Deferred | ResidentTerminalStart::Prepared(_) => {
                return Ok(ResidentTerminalStart::Deferred);
            }
        };
        match self.prepare_selected_resident_terminal_inner(selected, Some(replacement), false) {
            Ok(Some(prepared)) => Ok(ResidentTerminalStart::Prepared(prepared)),
            Ok(None) => Ok(ResidentTerminalStart::Deferred),
            Err(failure) => {
                let disposition = failure.disposition();
                let (selected, replacement) = failure.into_terminal_and_preselection_replacement();
                self.park_live_panic_selection(
                    selected,
                    LivePanicOwnerExitPayload::Owned {
                        reason: replacement,
                        containment: false,
                    },
                    0,
                    disposition,
                )
            }
        }
    }

    fn prepare_live_panic_selection(
        &mut self,
        selected: SelectedResidentTerminal,
        payload: LivePanicOwnerExitPayload,
        attempt: u8,
    ) -> Result<ResidentTerminalStart, ResidentTerminalPrepareError> {
        let LivePanicOwnerExitPayload::Owned {
            reason: Some(reason),
            containment,
        } = payload
        else {
            unreachable!("live panic preparation starts with an owned exact reason")
        };
        match self.prepare_selected_resident_terminal_inner(selected, Some(reason), false) {
            Ok(Some(prepared)) => Ok(ResidentTerminalStart::Prepared(prepared)),
            Ok(None) => Ok(ResidentTerminalStart::Deferred),
            Err(failure) => {
                let disposition = failure.disposition();
                let (selected, replacement) = failure.into_terminal_and_preselection_replacement();
                let replacement =
                    replacement.expect("a rejected live preselection retains its owned reason");
                self.park_live_panic_selection(
                    selected,
                    LivePanicOwnerExitPayload::Owned {
                        reason: Some(replacement),
                        containment,
                    },
                    attempt,
                    disposition,
                )
            }
        }
    }

    fn park_live_panic_selection(
        &mut self,
        selected: SelectedResidentTerminal,
        payload: LivePanicOwnerExitPayload,
        attempt: u8,
        disposition: SelectedOwnerExitPrepareDisposition,
    ) -> Result<ResidentTerminalStart, ResidentTerminalPrepareError> {
        match disposition {
            SelectedOwnerExitPrepareDisposition::Retry => {
                let next_attempt = attempt.saturating_add(1);
                let delay = selected_owner_exit_retry_delay_ms(next_attempt);
                self.park_live_panic_owner_exit_retry(
                    selected,
                    payload,
                    next_attempt,
                    dreamvm_timer::now_ms().saturating_add(delay),
                );
                Ok(ResidentTerminalStart::Deferred)
            }
            SelectedOwnerExitPrepareDisposition::Capacity
            | SelectedOwnerExitPrepareDisposition::Invariant => {
                self.prepare_live_panic_containment(selected, payload, attempt)
            }
        }
    }

    /// Contain a structurally rejected watcher panic with its prepared scalar
    /// relationship retirement.
    ///
    /// The scalar `normal` seed already retained by `selected` can prepare the
    /// directory close without another resident reason build. The host callback
    /// is forced immediate so this framework-failure path cannot create a new
    /// deferred tombstone. Once startup and holder ownership are settled, the
    /// prepared transaction is marked for reason-independent scheduler cleanup.
    /// Its complete scalar fanout still retires relationship peers before the
    /// physical-close tail.
    fn prepare_live_panic_containment(
        &mut self,
        mut selected: SelectedResidentTerminal,
        payload: LivePanicOwnerExitPayload,
        attempt: u8,
    ) -> Result<ResidentTerminalStart, ResidentTerminalPrepareError> {
        selected.prepared.force_immediate = true;
        match self.prepare_selected_resident_terminal_inner(selected, None, true) {
            Ok(Some(mut prepared)) => {
                drop(payload);
                prepared.mark_contained();
                Ok(ResidentTerminalStart::Prepared(prepared))
            }
            Ok(None) => Ok(ResidentTerminalStart::Deferred),
            Err(failure) => {
                let selected = failure.into_terminal();
                let next_attempt = attempt.saturating_add(1);
                let delay = selected_owner_exit_retry_delay_ms(next_attempt);
                self.park_live_panic_owner_exit_retry(
                    selected,
                    payload,
                    next_attempt,
                    dreamvm_timer::now_ms().saturating_add(delay),
                );
                Ok(ResidentTerminalStart::Deferred)
            }
        }
    }

    /// Drive a selected terminal through preparation or its retained retry.
    pub(crate) fn finish_selected_resident_terminal(&mut self, selected: SelectedResidentTerminal) {
        match self.prepare_selected_resident_terminal(selected) {
            Ok(Some(prepared)) => self.finish_prepared_selected_resident_terminal(prepared),
            Ok(None) => {}
            Err(failure) if failure.disposition() == SelectedOwnerExitPrepareDisposition::Retry => {
                self.park_selected_owner_exit_retry(
                    failure.into_terminal(),
                    1,
                    dreamvm_timer::now_ms().saturating_add(2),
                );
            }
            Err(failure) => {
                match self.prepare_selected_resident_terminal_containment(failure.into_terminal()) {
                    Ok(Some(prepared)) => {
                        self.finish_contained_prepared_selected_resident_terminal(prepared)
                    }
                    Ok(None) => {}
                    Err(failure) => {
                        let attempt = 1;
                        self.park_selected_owner_exit_retry(
                            failure.into_terminal(),
                            attempt,
                            dreamvm_timer::now_ms()
                                .saturating_add(selected_owner_exit_retry_delay_ms(attempt)),
                        );
                    }
                }
            }
        }
    }

    #[cfg(feature = "beam")]
    pub(crate) fn finish_beam_halt_after_lease(
        &mut self,
        mut selected: SelectedResidentHalt,
        cleanup: impl FnOnce(&mut Self, &DreamPid, &mut SelectedResidentHalt),
    ) {
        let pid = selected.pid.clone();
        let cleaned = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            cleanup(self, &pid, &mut selected);
        }));
        retain_first_panic(cleaned, &mut selected.record.holder_drop_panic);
        self.finish_selected_halt_terminal(selected);
    }

    /// Physically close one selected resident after VM-terminal cleanup.
    ///
    /// A committed VM halt suppresses the ordinary owner-exit relationship
    /// fanout, so it must not enter the retry-bearing ordinary preparation
    /// path. Startup and execution-holder ownership were already selected by
    /// [`Self::select_resident_halt`]; this consumes that exact authority
    /// through the common halted walk and contains owner-hook incidents until
    /// the resident seat is dead.
    pub(crate) fn finish_selected_halt_terminal(&mut self, selected: SelectedResidentHalt) {
        let mut prepared = selected;
        let pid = prepared.pid.clone();
        #[cfg(feature = "beam")]
        let pending_receive_trace = self.pending_selected_receive_traces.remove(&pid);
        self.retire_selected_native_timers_for(&pid, prepared.directory);
        let absorb_holder_drop_panic = prepared.absorb_holder_drop_panic;
        let mut first = prepared.holder_drop_panic.take();
        #[cfg(feature = "beam")]
        retain_first_panic(
            pending_receive_trace.map_or(Ok(()), PendingSelectedReceiveTraceBatch::retire),
            &mut first,
        );
        #[cfg(feature = "beam")]
        let pg_services = self
            .vm_registries
            .as_ref()
            .map(|registries| &registries.services);
        let Self {
            state,
            residents,
            host_attachments,
            fibers,
            resource_owner_registry,
            ..
        } = self;
        residents
            .claim_current_thread()
            .expect("a selected halt terminal remains on its Store home");
        let mut lease = residents
            .lease_pid(&pid)
            .expect("a selected halt terminal retains Store identity")
            .expect("a selected halt terminal remains resident until close");
        assert_eq!(
            lease.address().directory_generation(),
            prepared.directory,
            "a selected halt terminal retains its directory generation"
        );
        let mut arrival_containment = lease.process_mut().take_arrival_owner_claim().map(|owner| {
            let drain = dreamvm_process::ArrivalIngress::begin_guarded_resident_drain(owner);
            contain_failed_resident_staged_front(&pid, drain.seal_and_take_staged(), None)
        });
        retain_first_panic(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                resource_owner_registry.fire_owner_down(&pid);
            })),
            &mut first,
        );
        #[cfg(feature = "beam")]
        if let Some(pg_services) = pg_services {
            retain_first_panic(
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    pg_services.cleanup_pg_process(&pid);
                })),
                &mut first,
            );
        }
        let (retirement, arrival_incident) = lease.with_exact_resident(|resident, _term_scope| {
            let mut context = ResidentCallbackContext {
                state,
                residents: ResidentAccess::Current(resident),
                current_disposition: &Cell::new(CurrentLeaseDisposition::Restore),
                pending_selected_timer_delivery: None,
            };
            let arrival_incident = arrival_containment
                .as_mut()
                .map(|containment| commit_contained_staged_failures(&mut context, containment));
            (
                dreamvm_process::remove_process_halted(&mut context, &pid),
                arrival_incident,
            )
        });
        let retirement = retirement
            .expect("the selected halt resident remains live until the common halted walk");
        if let Some(incident) = arrival_incident {
            retain_first_panic(incident, &mut first);
        }
        retain_first_panic(
            {
                let (retired_pid, claim) = retirement.into_parts();
                assert_eq!(retired_pid, prepared.pid);
                let close = lease.begin_close_with_claim(claim);
                finish_prepared_resident_close(
                    close,
                    prepared.into_close(),
                    host_attachments,
                    fibers,
                )
            },
            &mut first,
        );
        if let Some(payload) = first {
            if absorb_holder_drop_panic {
                crate::host_attachment::retire_panic_contained(payload);
            } else {
                std::panic::resume_unwind(payload);
            }
        }
    }

    /// Prepare every selected owner-exit carrier before external cleanup.
    ///
    /// Lower fanout rejection returns the exact selected terminal, including
    /// its original reason and attachment claim. No directory or relationship
    /// close is published until the source detach succeeds.
    #[allow(
        clippy::result_large_err,
        reason = "refusal returns the exact selected reason and attachment claim before external cleanup"
    )]
    pub(crate) fn prepare_selected_resident_terminal(
        &mut self,
        selected: SelectedResidentTerminal,
    ) -> Result<Option<PreparedSelectedResidentTerminal>, SelectedResidentTerminalPrepareFailure>
    {
        self.prepare_selected_resident_terminal_inner(selected, None, false)
    }

    /// Prepare a scalar fail-closed terminal for contained relationship cleanup.
    ///
    /// `system_limit` is rootless, and forcing the holder callback immediate
    /// prevents a framework containment from creating another deferred owner.
    /// The ordinary preparation transaction still seals and folds the admitted
    /// producer prefix. Its complete carrier set is then consumed only by the
    /// contained cleanup and physical-close tail.
    #[allow(
        clippy::result_large_err,
        reason = "containment refusal retains the exact selected terminal without allocating a replacement owner"
    )]
    pub(crate) fn prepare_selected_resident_terminal_containment(
        &mut self,
        mut selected: SelectedResidentTerminal,
    ) -> Result<Option<PreparedSelectedResidentTerminal>, SelectedResidentTerminalPrepareFailure>
    {
        selected.replace_reason(ExitReason::SystemLimit);
        selected.prepared.force_immediate = true;
        self.prepare_selected_resident_terminal_inner(selected, None, true)
            .map(|prepared| {
                prepared.map(|mut prepared| {
                    prepared.mark_contained();
                    prepared
                })
            })
    }

    #[cfg(feature = "beam")]
    #[allow(
        clippy::result_large_err,
        reason = "refusal preserves the original terminal and move-only preselection replacement inline"
    )]
    fn prepare_selected_resident_terminal_inner(
        &mut self,
        mut selected: SelectedResidentTerminal,
        preselection_replacement: Option<OwnedTerm>,
        mut containment: bool,
    ) -> Result<Option<PreparedSelectedResidentTerminal>, SelectedResidentTerminalPrepareFailure>
    {
        let pid = selected.pid().clone();
        #[cfg(feature = "beam")]
        {
            if selected.prepared.exit_trace_snapshot_pending {
                let vm_registries = self.vm_registries.as_ref().map(Arc::clone);
                let snapshot = self
                    .with_resident_mut(&pid, |process| {
                        snapshot_selected_exit_trace(vm_registries.as_deref(), process)
                    })
                    .expect("a selected exit retains its resident until close preparation");
                match snapshot {
                    Ok((routes, incident)) => {
                        selected.prepared.cleanup.exit_traces = routes;
                        selected.prepared.exit_trace_snapshot_pending = false;
                        if let Some(incident) = incident {
                            retain_first_panic(
                                Err(incident),
                                &mut selected.prepared.holder_drop_panic,
                            );
                        }
                    }
                    Err(()) => {
                        return Err(SelectedResidentTerminalPrepareFailure {
                            terminal: selected,
                            lower: None,
                            forced_disposition: Some(SelectedOwnerExitPrepareDisposition::Retry),
                            preselection_replacement,
                        });
                    }
                }
            }
            let mut execution_kind = self.resident_execution_kind(&pid);
            if matches!(
                execution_kind,
                Some(ResidentExecutionKind::Fiber | ResidentExecutionKind::PendingSpawn)
            ) {
                self.residents
                    .claim_current_thread()
                    .expect("holder settlement remains on the resident Store home");
                let mut lease = self
                    .residents
                    .lease_pid(&pid)
                    .expect("holder settlement retains Store identity")
                    .expect("holder settlement retains its exact resident");
                // A birth acknowledgement still needs the exact pending
                // BEAM plan. Keep that holder until the reply gate opens,
                // then import its final token before taskless reprojection.
                if lease.beam_birth_reply_pending()
                    || !install_pending_birth_terminal_token(
                        &self.state,
                        &self.host_attachments,
                        &self.fibers,
                        &mut lease,
                    )
                {
                    lease.finish_parked();
                    return Err(SelectedResidentTerminalPrepareFailure {
                        terminal: selected,
                        lower: None,
                        forced_disposition: Some(SelectedOwnerExitPrepareDisposition::Retry),
                        preselection_replacement,
                    });
                }
                selected.prepared.birth_seq_trace_installed = true;
                if selected
                    .prepared
                    .reproject_selected_holder(
                        &mut lease,
                        self.state.term_domain_lease(),
                        &mut self.host_attachments,
                        &mut self.fibers,
                    )
                    .is_err()
                {
                    lease.finish_parked();
                    return Err(SelectedResidentTerminalPrepareFailure {
                        terminal: selected,
                        lower: None,
                        forced_disposition: Some(SelectedOwnerExitPrepareDisposition::Invariant),
                        preselection_replacement,
                    });
                }
                lease.finish_parked();
                execution_kind = Some(ResidentExecutionKind::Taskless);
            }
            self.with_resident_mut(&pid, |process| {
                process.seal_running_resident_inbox_admission();
            })
            .expect("a selected terminal retains its resident before preparation");
            let outcome = self.drain_selected_resident_staging_with_intent(
                &pid,
                None,
                ResidentStagedDrainIntent::OwnerExit,
                None,
                None,
            );
            match (execution_kind, outcome) {
                (
                    Some(
                        ResidentExecutionKind::Beam
                        | ResidentExecutionKind::Taskless
                        | ResidentExecutionKind::RustHost,
                    ),
                    ResidentStagedDrainOutcome::Drained {
                        retirement_incident,
                    },
                ) => {
                    if retirement_incident {
                        tracing::error!(
                            target: "dreamvm_sched::owner_exit",
                            "owner-exit prefix committed after contained owner retirement panic"
                        );
                    }
                }
                (Some(ResidentExecutionKind::Fiber | ResidentExecutionKind::PendingSpawn), _) => {
                    unreachable!("selected non-BEAM holders reproject before prefix folding")
                }
                (_, ResidentStagedDrainOutcome::Missing) => {
                    panic!("selected owner-exit prefix fold lost its exact resident")
                }
                (
                    Some(
                        ResidentExecutionKind::Beam
                        | ResidentExecutionKind::Taskless
                        | ResidentExecutionKind::RustHost,
                    ),
                    ResidentStagedDrainOutcome::Fatal(mut fatal),
                ) => {
                    let incident = self.with_resident_owner(|owner| {
                        commit_contained_staged_failures(owner, &mut fatal)
                    });
                    retain_first_panic(incident, &mut selected.prepared.holder_drop_panic);
                    selected.replace_reason(fatal.reason);
                    containment = true;
                }
                (
                    Some(
                        ResidentExecutionKind::Beam
                        | ResidentExecutionKind::Taskless
                        | ResidentExecutionKind::RustHost,
                    ),
                    ResidentStagedDrainOutcome::Parked,
                ) => {
                    return Err(SelectedResidentTerminalPrepareFailure {
                        terminal: selected,
                        lower: None,
                        forced_disposition: Some(SelectedOwnerExitPrepareDisposition::Retry),
                        preselection_replacement,
                    });
                }
                (_, ResidentStagedDrainOutcome::PendingSpawn) => {
                    panic!("a non-pending holder returned a pending-spawn drain outcome")
                }
                (_, ResidentStagedDrainOutcome::SignalBoundary { .. }) => {
                    unreachable!("an exiting resident drains signals without opening service")
                }
                #[cfg(feature = "beam")]
                (_, ResidentStagedDrainOutcome::MessageQueueDataConversionRequired) => {
                    unreachable!("an exiting resident does not resume queue conversion")
                }
                (None, ResidentStagedDrainOutcome::Drained { .. }) => {
                    panic!("a selected owner-exit prefix drained without an execution holder")
                }
                (None, ResidentStagedDrainOutcome::Fatal(_)) => {
                    panic!("a selected owner-exit prefix failed without an execution holder")
                }
                (None, ResidentStagedDrainOutcome::Parked) => {
                    panic!("a selected owner-exit prefix parked without an execution holder")
                }
            }
        }
        let now_ms = dreamvm_timer::now_ms();
        let generation = selected.prepared.directory;
        // Startup-close requests and untrappable kill already require immediate
        // settlement. That policy does not mean the startup fanout role was
        // consumed: the exact owner-exit advance must still select that role.
        let immediate_close = selected.prepared.force_immediate;
        let _pending_pid = if let Some(reason) = preselection_replacement {
            self.park_live_panic_owner_exit_retry(
                selected,
                LivePanicOwnerExitPayload::Owned {
                    reason: Some(reason),
                    containment: false,
                },
                0,
                now_ms,
            )
        } else {
            self.park_selected_owner_exit_retry_with_containment(
                selected,
                containment,
                None,
                0,
                now_ms,
            )
        };
        // Immediate close settles in this owner turn after its sealed prefix
        // was folded. Advance only this exact due purpose; partial preparation
        // and storage refusal keep the same ordinary retry holder.
        if !immediate_close {
            return Ok(None);
        }
        match self.drive_pending_owner_exit(now_ms, Some((&pid, generation))) {
            Some(PendingSelectedOwnerExitDrive::Prepared(prepared))
            | Some(PendingSelectedOwnerExitDrive::Contained(prepared)) => Ok(Some(prepared)),
            Some(PendingSelectedOwnerExitDrive::Deferred)
            | Some(PendingSelectedOwnerExitDrive::Reparked) => Ok(None),
            None => panic!("a just-published terminal retains its exact due owner-exit claim"),
        }
    }

    #[cfg(not(feature = "beam"))]
    #[allow(
        clippy::result_large_err,
        reason = "refusal returns the original move-only terminal and preselection source without allocating"
    )]
    fn prepare_selected_resident_terminal_inner(
        &mut self,
        selected: SelectedResidentTerminal,
        preselection_replacement: Option<OwnedTerm>,
        containment: bool,
    ) -> Result<Option<PreparedSelectedResidentTerminal>, SelectedResidentTerminalPrepareFailure>
    {
        self.prepare_native_selected_resident_terminal(
            selected,
            preselection_replacement,
            containment,
        )
    }

    /// Prepare a native-only owner exit through the same process and heap
    /// transaction used by the BEAM scheduler. An admitted arrival prefix
    /// still needs its native drain before this transaction can claim close.
    #[cfg(not(feature = "beam"))]
    #[allow(
        clippy::result_large_err,
        reason = "a refused native close returns the original terminal and reason without allocating a replacement error owner"
    )]
    fn prepare_native_selected_resident_terminal(
        &mut self,
        mut selected: SelectedResidentTerminal,
        mut preselection_replacement: Option<OwnedTerm>,
        containment: bool,
    ) -> Result<Option<PreparedSelectedResidentTerminal>, SelectedResidentTerminalPrepareFailure>
    {
        let pid = selected.pid().clone();
        let Self {
            state,
            residents,
            host_attachments,
            fibers,
            ..
        } = self;
        residents
            .claim_current_thread()
            .expect("native owner exit remains on its Store home");
        let mut lease = residents
            .lease_pid(&pid)
            .expect("selected native owner exit retains its resident")
            .expect("selected native owner exit retains its exact pid");
        lease.process_mut().seal_running_resident_inbox_admission();
        if lease.process().has_staged_arrival() {
            lease.finish_parked();
            return Err(SelectedResidentTerminalPrepareFailure {
                terminal: selected,
                lower: None,
                forced_disposition: Some(SelectedOwnerExitPrepareDisposition::Retry),
                preselection_replacement,
            });
        }
        if matches!(
            lease.execution_kind(),
            ResidentExecutionKind::Fiber | ResidentExecutionKind::PendingSpawn
        ) && selected
            .prepared
            .reproject_selected_holder(
                &mut lease,
                state.term_domain_lease(),
                host_attachments,
                fibers,
            )
            .is_err()
        {
            lease.finish_parked();
            return Err(SelectedResidentTerminalPrepareFailure {
                terminal: selected,
                lower: None,
                forced_disposition: Some(SelectedOwnerExitPrepareDisposition::Invariant),
                preselection_replacement,
            });
        }

        let callback_owned = matches!(
            &selected.prepared.attachment,
            PreparedTerminalAttachment::RustHost(host)
                if host_attachments.callback_exit_waiting(host)
        );
        let supplemental = dreamvm_process::SelectedOwnerExitSupplementalRoles::new(
            lease.body().startup_cleanup.is_some() && !selected.prepared.startup_selected,
            matches!(
                &selected.prepared.attachment,
                PreparedTerminalAttachment::RustHost(host) if host.is_live()
            ) && !callback_owned,
            matches!(
                &selected.prepared.attachment,
                PreparedTerminalAttachment::RustHost(host) if host.is_live()
            ),
        );
        let mut exit_traces = Vec::new();
        let mut post_close = None;
        let mut detach_retirement = None;
        let prepared = prepare_selected_owner_exit_close_on_lease(
            state,
            &mut lease,
            &pid,
            selected.prepared.directory,
            selected.halted,
            &selected.reason,
            supplemental,
            &mut exit_traces,
            &mut preselection_replacement,
            None,
            &mut selected.prepared.cleanup.trace_lifecycle,
            &mut post_close,
            &mut detach_retirement,
        );
        if let Err(failure) = prepared {
            lease.finish_parked();
            crate::process_kernel::owner_exit::retire_owner_exit_detach(detach_retirement.take());
            return Err(failure.attach(selected, preselection_replacement));
        }
        debug_assert!(exit_traces.is_empty(), "native-only has no exit tracer");
        debug_assert!(preselection_replacement.is_none());
        let SelectedOwnerExitPostClose {
            mut owner_exit,
            closing,
            was_application_controller,
        } = post_close.expect("selected owner exit hands off one exact close");
        // Native-only shutdown has no application-controller policy.
        #[cfg(not(feature = "beam"))]
        let _ = was_application_controller;
        let closing_disposition = lease.prepare_closing_disposition(&closing, &owner_exit);
        let source_retirement =
            lease.with_prepared_closing_resident(&closing_disposition, |resident, _| {
                let mut context = ResidentCallbackContext {
                    state,
                    residents: ResidentAccess::Current(resident),
                    current_disposition: &Cell::new(CurrentLeaseDisposition::Restore),
                    pending_selected_timer_delivery: None,
                };
                dreamvm_process::commit_prepared_selected_owner_exit_lifecycle(
                    &mut context,
                    &mut owner_exit,
                )
            });
        selected.prepared.cleanup.install_owner_exit(owner_exit);
        let mut terminal = PreparedSelectedResidentTerminal::new(
            selected.prepared,
            PreparedSelectedResidentCloseState {
                closing,
                #[cfg(feature = "beam")]
                was_application_controller,
                containment,
                retry: selected.retry.take(),
                retry_attempt: 0,
                #[cfg(feature = "beam")]
                exit_routes: None,
                #[cfg(feature = "beam")]
                exit_prepare_cursor: 0,
                #[cfg(feature = "beam")]
                exit_publish_cursor: 0,
                #[cfg(feature = "beam")]
                exit_port_batch: None,
                #[cfg(feature = "beam")]
                scheduler_cleanup_complete: false,
                #[cfg(feature = "beam")]
                schedule_close_handed_off: false,
            },
        );
        terminal.retain_preclose_panic(source_retirement);
        let selection = terminal.select_supplemental_roles(&mut lease, host_attachments);
        #[cfg(feature = "beam")]
        let _terminal_ack =
            TerminalApplyAckRetirement(terminal.prepared.cleanup.native_apply_ack.take());
        let selection = match selection {
            Ok(selection) => selection,
            Err(_) => {
                terminal.mark_contained_after_claim();
                ResidentTerminalSelection::Continue
            }
        };
        if selection == ResidentTerminalSelection::Deferred {
            // The completion fence reserves its own retry insertion. Awaiting
            // that fence owns the parked close, not the initial prepare retry.
            let _ = terminal.retry.take();
            park_deferred_selected_owner_exit_on_lease(lease, terminal);
            crate::process_kernel::owner_exit::retire_owner_exit_detach(detach_retirement.take());
            // The complete close now owns the callback's reason and terminal
            // authority. Release its rootless FIFO head so the callback's
            // ordered reply and completion fence can enter behind it.
            host_attachments.complete_selected_hosted_exit_preparation(&pid);
            return Ok(None);
        }
        if terminal
            .prepared
            .reproject_selected_holder(
                &mut lease,
                state.term_domain_lease(),
                host_attachments,
                fibers,
            )
            .is_err()
        {
            terminal.mark_contained_after_claim();
        }
        let closing = lease
            .prepare_closing_disposition(&terminal.closing, terminal.prepared.cleanup.owner_exit());
        lease.finish_parked_closing(closing);
        crate::process_kernel::owner_exit::retire_owner_exit_detach(detach_retirement.take());
        Ok(Some(terminal))
    }

    /// Park one recoverable selected owner-exit without losing either terminal
    /// half or allocating after preparation failed.
    pub(crate) fn park_selected_owner_exit_retry(
        &mut self,
        selected: SelectedResidentTerminal,
        attempt: u8,
        retry_not_before_ms: u64,
    ) -> DreamPid {
        self.park_selected_owner_exit_retry_with_containment(
            selected,
            false,
            None,
            attempt,
            retry_not_before_ms,
        )
    }

    /// Repark one fully prepared owner exit after scheduler-owned resource
    /// preparation refused capacity.
    ///
    /// The terminal carries the exact pending-index insertion withdrawn by its
    /// original claim. Installing this purpose and restoring the index are
    /// therefore allocation-free, and the resident remains physically live
    /// until the scheduler can prepare every external retirement.
    #[cfg(feature = "beam")]
    pub(crate) fn park_prepared_selected_owner_exit_retry(
        &mut self,
        mut prepared: PreparedSelectedResidentTerminal,
        attempt: u8,
        retry_not_before_ms: u64,
    ) -> DreamPid {
        let pid = prepared.pid().clone();
        let retry = prepared.take_retry();
        prepared.retry_attempt = attempt;
        self.residents
            .claim_current_thread()
            .expect("a prepared owner-exit retry parks on its Store home");
        let mut lease = self
            .residents
            .lease_selected_closing(&prepared.closing, prepared.prepared.cleanup.owner_exit());
        assert!(
            lease.body().pending_owner_exit.is_none(),
            "one resident parks at most one prepared owner-exit retry"
        );
        assert!(
            !lease.body().process.has_pending_owner_exit_reason(),
            "a prepared owner-exit retry retains no process-rooted reason"
        );
        let closing = lease
            .prepare_closing_disposition(&prepared.closing, prepared.prepared.cleanup.owner_exit());
        lease.body_mut().pending_owner_exit =
            Some(PendingSelectedResidentTerminal::PreparedContainment {
                prepared,
                retry_not_before_ms,
            });
        lease.commit_pending(retry);
        lease.finish_parked_closing(closing);
        pid
    }

    fn park_selected_owner_exit_retry_with_containment(
        &mut self,
        selected: SelectedResidentTerminal,
        containment: bool,
        pending_work_overflow: Option<PendingWorkOverflowReason>,
        attempt: u8,
        retry_not_before_ms: u64,
    ) -> DreamPid {
        assert!(
            !selected.halted,
            "the halt terminal never enters owner-exit retry"
        );
        assert!(
            selected.retry.is_some(),
            "a selected owner-exit pre-reserves its retry index"
        );
        let pid = selected.prepared.pid.clone();
        let directory = selected.prepared.directory;
        self.residents
            .claim_current_thread()
            .expect("an owner-exit retry parks on its Store home");
        let mut lease = self
            .residents
            .lease_pid(&pid)
            .expect("an owner-exit retry retains exact resident identity")
            .expect("an owner-exit retry retains its resident until commit");
        assert_eq!(
            lease.address().directory_generation(),
            directory,
            "an owner-exit retry retains its selected directory generation"
        );
        assert!(
            lease.body().pending_owner_exit.is_none(),
            "one resident parks at most one owner-exit attachment"
        );
        assert!(
            !lease.body().process.has_pending_owner_exit_reason(),
            "one resident parks at most one selected owner-exit reason"
        );
        let SelectedResidentTerminal {
            prepared,
            reason,
            halted,
            retry,
        } = selected;
        let retry = retry.expect("the prevalidated owner exit retains its retry index");
        lease
            .body_mut()
            .process
            .restore_claimed_owner_exit_reason(reason);
        lease.body_mut().pending_owner_exit = Some(PendingSelectedResidentTerminal::Prepare {
            prepared,
            halted,
            containment,
            pending_work_overflow,
            attempt,
            retry_not_before_ms,
        });
        lease.commit_pending(retry);
        lease.finish_parked();
        pid
    }

    pub(crate) fn park_live_panic_owner_exit_retry(
        &mut self,
        selected: SelectedResidentTerminal,
        payload: LivePanicOwnerExitPayload,
        attempt: u8,
        retry_not_before_ms: u64,
    ) -> DreamPid {
        assert!(
            !selected.halted,
            "a live watcher panic is not a halt terminal"
        );
        assert!(
            selected.retry.is_some(),
            "a live watcher panic pre-reserves its retry index"
        );
        let pid = selected.prepared.pid.clone();
        let directory = selected.prepared.directory;
        self.residents
            .claim_current_thread()
            .expect("a live watcher panic parks on its Store home");
        let mut lease = self
            .residents
            .lease_pid(&pid)
            .expect("a live watcher panic retains Store identity")
            .expect("a live watcher panic retains its resident until commit");
        assert_eq!(
            lease.address().directory_generation(),
            directory,
            "a live watcher panic retains its selected directory generation"
        );
        assert!(
            lease.body().pending_owner_exit.is_none(),
            "one resident parks at most one owner-exit attachment"
        );
        assert!(
            !lease.body().process.has_pending_owner_exit_reason(),
            "one resident parks at most one selected owner-exit reason"
        );
        let SelectedResidentTerminal {
            prepared,
            reason,
            halted: _,
            retry,
        } = selected;
        let retry = retry.expect("the prevalidated live panic retains its retry index");
        lease
            .body_mut()
            .process
            .restore_claimed_owner_exit_reason(reason);
        lease.body_mut().pending_owner_exit = Some(PendingSelectedResidentTerminal::LivePanic {
            prepared,
            payload,
            attempt,
            retry_not_before_ms,
        });
        lease.commit_pending(retry);
        lease.finish_parked();
        pid
    }

    /// Number of exact owner-exit retry holders currently parked.
    #[cfg(any(feature = "beam", test))]
    pub(crate) fn pending_owner_exit_retry_len(&self) -> usize {
        self.residents.pending_len(PendingResidentKind::OwnerExit)
    }

    /// Earliest absolute owner-exit retry deadline.
    #[cfg(any(feature = "beam", test))]
    pub(crate) fn pending_owner_exit_retry_deadline(&self) -> Option<u64> {
        self.residents.pending_owner_exit_earliest_deadline()
    }

    /// Build a pending-work overflow reason only under its target heap and
    /// complete resident root inventory.
    #[cfg(feature = "beam")]
    fn materialize_pending_work_overflow_reason(
        state: &mut ProcessState,
        host_attachments: &HostAttachmentStore,
        fibers: &NativeFiberRegistry,
        claim: &mut PendingSelectedOwnerExitClaim<'_>,
    ) -> PendingWorkOverflowReasonBuild {
        #[cfg(test)]
        if FAIL_NEXT_PENDING_WORK_OVERFLOW_INVENTORY.with(|fail| fail.replace(false)) {
            return PendingWorkOverflowReasonBuild::Retry;
        }
        let (lease, work) = (&mut claim.lease, &mut claim.work);
        let lease = lease
            .as_mut()
            .expect("an overflow build retains its withdrawn resident");
        let ClaimedSelectedOwnerExitWork::Prepare {
            selected,
            pending_work_overflow,
            ..
        } = work
            .as_mut()
            .expect("an overflow build retains its pending purpose")
        else {
            return PendingWorkOverflowReasonBuild::Absent;
        };
        let Some(source) = *pending_work_overflow else {
            return PendingWorkOverflowReasonBuild::Absent;
        };
        let selected = selected
            .as_mut()
            .expect("an overflow build retains its selected terminal");
        let kind = lease.execution_kind();
        let retirement_incident = match kind {
            ResidentExecutionKind::Taskless => {
                if host_attachments.contains(selected.pid()) || fibers.contains(selected.pid()) {
                    return PendingWorkOverflowReasonBuild::Retry;
                }
                let absence = NativeOwnerAbsence {
                    host_attachments,
                    fibers,
                };
                let term_lease = state.term_domain_lease();
                let atom_table = state.atom_table();
                let state_roots = state.gc_root_authorities();
                let built = lease.with_taskless_owner_exit_gc_scope(
                    |process, mut heap_scope, store_roots| {
                        let root_plan = RootCountPlan::taskless(process);
                        let root_map = root_plan.terminal_term_build_root_map().map_err(|_| ())?;
                        let authorities = TasklessResidentRootAuthorities {
                            state: state_roots,
                            store: store_roots,
                        };
                        let scope = RootScope::split_taskless(
                            process,
                            authorities,
                            TasklessNativeOwnerAuthority { absence },
                        );
                        let inventory = RunningRootInventory::new(scope, root_plan);
                        build_pending_work_overflow_reason(
                            &mut heap_scope,
                            term_lease,
                            atom_table,
                            root_map,
                            source,
                            |admission| inventory.admit(admission),
                        )
                    },
                );
                let built = match built {
                    Ok(Ok(built)) => built,
                    Ok(Err(())) | Err(_) => return PendingWorkOverflowReasonBuild::Retry,
                };
                *pending_work_overflow = None;
                selected.replace_reason(built.0);
                built.1
            }
            ResidentExecutionKind::RustHost => {
                let Some((directory, key)) = host_attachments.active_identity(selected.pid())
                else {
                    return PendingWorkOverflowReasonBuild::Retry;
                };
                if directory != selected.prepared.directory || fibers.contains(selected.pid()) {
                    return PendingWorkOverflowReasonBuild::Retry;
                }
                let Some(attachment) =
                    host_attachments.exact_active_root_authority(selected.pid(), directory)
                else {
                    return PendingWorkOverflowReasonBuild::Retry;
                };
                let native_owner = RustHostNativeOwnerAuthority {
                    attachment,
                    fibers,
                    pid: selected.pid(),
                };
                let term_lease = state.term_domain_lease();
                let atom_table = state.atom_table();
                let state_roots = state.gc_root_authorities();
                let built = lease.with_rust_host_owner_exit_gc_scope(
                    key,
                    |process, mut heap_scope, mut store_roots| {
                        let root_plan = RootCountPlan::rust_host(process);
                        let root_map = root_plan.terminal_term_build_root_map().map_err(|_| ())?;
                        let authorities = RustHostResidentRootAuthorities {
                            state: state_roots,
                            store: store_roots.reborrow(),
                        };
                        let scope = RootScope::split_rust_host(process, authorities, native_owner);
                        let inventory = RustHostRootInventory::new(scope, root_plan);
                        build_pending_work_overflow_reason(
                            &mut heap_scope,
                            term_lease,
                            atom_table,
                            root_map,
                            source,
                            |admission| inventory.admit(admission),
                        )
                    },
                );
                let built = match built {
                    Ok(Ok(built)) => built,
                    Ok(Err(())) | Err(_) => return PendingWorkOverflowReasonBuild::Retry,
                };
                *pending_work_overflow = None;
                selected.replace_reason(built.0);
                built.1
            }
            ResidentExecutionKind::Beam => {
                if host_attachments.contains(selected.pid()) || fibers.contains(selected.pid()) {
                    return PendingWorkOverflowReasonBuild::Retry;
                }
                let native_owner = TaskNativeOwnerAuthority {
                    absence: NativeOwnerAbsence {
                        host_attachments,
                        fibers,
                    },
                };
                let term_lease = state.term_domain_lease();
                let atom_table = state.atom_table();
                let state_roots = state.gc_root_authorities();
                let built = lease.with_active_beam(|scope| {
                    let (task, mut heap_scope, store, mut resident) = scope.into_parts();
                    let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
                    let root_plan = RootCountPlan::running(
                        resident.process(),
                        &task.interp,
                        x_extent,
                        y_extent,
                        task.parked_apply_task(),
                    );
                    let root_map = root_plan.terminal_term_build_root_map().map_err(|_| ())?;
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
                    build_pending_work_overflow_reason(
                        &mut heap_scope,
                        term_lease,
                        atom_table,
                        root_map,
                        source,
                        |admission| inventory.admit(admission),
                    )
                });
                let built = match built {
                    Ok(Ok(built)) => built,
                    Ok(Err(())) | Err(_) => return PendingWorkOverflowReasonBuild::Retry,
                };
                *pending_work_overflow = None;
                selected.replace_reason(built.0);
                built.1
            }
            ResidentExecutionKind::Fiber | ResidentExecutionKind::PendingSpawn => {
                return PendingWorkOverflowReasonBuild::Retry;
            }
        };
        PendingWorkOverflowReasonBuild::Ready {
            retirement_incident,
        }
    }

    /// A pending native child cannot collect while its execution plan is
    /// installed. The selected terminal first retires that plan, then this
    /// retry builds the exact overflow reason under taskless roots.
    #[cfg(not(feature = "beam"))]
    fn materialize_native_pending_work_overflow_reason(
        state: &mut ProcessState,
        hosts: &mut HostAttachmentStore,
        fibers: &mut NativeFiberRegistry,
        claim: &mut PendingSelectedOwnerExitClaim<'_>,
    ) -> PendingWorkOverflowReasonBuild {
        let (lease, work) = (&mut claim.lease, &mut claim.work);
        let lease = lease
            .as_mut()
            .expect("a native overflow retry retains its withdrawn resident");
        let ClaimedSelectedOwnerExitWork::Prepare {
            selected: Some(selected),
            pending_work_overflow,
            ..
        } = work
            .as_mut()
            .expect("a native overflow retry retains its pending purpose")
        else {
            return PendingWorkOverflowReasonBuild::Absent;
        };
        // Selected owner exit supersedes any stopped collection before it
        // builds a terminal reason under the same heap authority.
        lease.body_mut().pending_gc.take();
        let Some(source) = *pending_work_overflow else {
            return PendingWorkOverflowReasonBuild::Absent;
        };
        if lease.execution_kind() == ResidentExecutionKind::PendingSpawn
            && selected
                .prepared
                .reproject_selected_holder(lease, state.term_domain_lease(), hosts, fibers)
                .is_err()
        {
            return PendingWorkOverflowReasonBuild::Retry;
        }
        let pid = selected.pid().clone();
        let Some(holder) = native_selected_holder_root_authority(
            lease.execution_kind(),
            &pid,
            lease.address().directory_generation(),
            hosts,
            fibers,
        ) else {
            return PendingWorkOverflowReasonBuild::Retry;
        };
        let Ok(plan) = pending_work_overflow_plan(source) else {
            return PendingWorkOverflowReasonBuild::Retry;
        };
        let term_lease = state.term_domain_lease();
        let atom_table = state.atom_table();
        let state_roots = state.gc_root_authorities();
        let built = lease.with_native_selected_action_gc_scope(
            |process, mut heap_scope, store_roots, _action| {
                build_native_selected_process_exit_reason(
                    process,
                    &mut heap_scope,
                    term_lease,
                    atom_table,
                    state_roots,
                    store_roots,
                    holder,
                    Some(dreamvm_error::Class::Exit),
                    Vec::new(),
                    plan,
                )
            },
        );
        let Ok(Ok((reason, literal_area_admissions, retirement_incident))) = built else {
            return PendingWorkOverflowReasonBuild::Retry;
        };
        selected.replace_reason(reason);
        drop(literal_area_admissions);
        *pending_work_overflow = None;
        PendingWorkOverflowReasonBuild::Ready {
            retirement_incident,
        }
    }

    /// Drive one due owner-exit purpose without exposing its withdrawn lease.
    ///
    /// Ordinary preparation returns its exact move-only terminal to the
    /// scheduler cleanup policy. A deferred panic advances its staged reason
    /// under taskless root authority and returns the already prepared close
    /// only after every frozen owner adopts the replacement.
    #[cfg(feature = "beam")]
    pub(crate) fn due_owner_exit_schedule_entry(
        &mut self,
        now_ms: u64,
    ) -> Option<(DreamPid, dreamvm_process::DirectoryGeneration, bool, bool)> {
        let pid = due_pending_owner_exit_pid(&mut self.residents, now_ms)?;
        let (generation, published, complete) =
            self.residents.pending_owner_exit_schedule_state(&pid)?;
        Some((pid, generation, published, complete))
    }

    #[cfg(feature = "beam")]
    pub(crate) fn owner_exit_schedule_slice_is_parked(
        &self,
        pid: &DreamPid,
        generation: dreamvm_process::DirectoryGeneration,
    ) -> bool {
        self.residents
            .pending_owner_exit_schedule_state(pid)
            .is_some_and(|(actual, _, complete)| actual == generation && !complete)
    }

    #[cfg(feature = "beam")]
    pub(crate) fn consume_owner_exit_schedule_entry(
        &mut self,
        pid: &DreamPid,
        generation: dreamvm_process::DirectoryGeneration,
    ) {
        self.residents
            .set_pending_owner_exit_schedule_entry(pid, generation, false);
    }

    #[cfg(feature = "beam")]
    pub(crate) fn drive_due_pending_owner_exit(
        &mut self,
        now_ms: u64,
    ) -> Option<PendingSelectedOwnerExitDrive> {
        self.drive_pending_owner_exit(now_ms, None)
    }

    /// Advance one just-published terminal without consuming another retry.
    #[cfg(feature = "beam")]
    fn drive_pending_owner_exit(
        &mut self,
        now_ms: u64,
        exact: Option<(&DreamPid, dreamvm_process::DirectoryGeneration)>,
    ) -> Option<PendingSelectedOwnerExitDrive> {
        let due_pid = match exact {
            Some((pid, _)) => pid.clone(),
            None => due_pending_owner_exit_pid(&mut self.residents, now_ms)?,
        };
        if self.residents.pending_owner_exit_is_admission(&due_pid) {
            if let Ok(Some(restored)) = self.restore_rust_apply_for_terminal(&due_pid) {
                let RestoredRustApplyTerminal {
                    mut cleanup,
                    reason,
                    force_immediate,
                    incident,
                } = restored;
                if force_immediate {
                    cleanup.active_reason_replacement = reason;
                    cleanup.active_status_replacement = Some(ExitStatusReason { is_normal: false });
                } else {
                    cleanup.active_reason_retirement = reason;
                }
                let mut lease = self
                    .residents
                    .lease_pid(&due_pid)
                    .expect("restored original admission")?;
                let Some(PendingSelectedResidentTerminal::Admission(admission)) =
                    lease.body_mut().pending_owner_exit.as_mut()
                else {
                    unreachable!("original restoration retains its terminal admission")
                };
                admission.force_immediate |= force_immediate;
                admission.install_cleanup(
                    cleanup,
                    incident,
                    if force_immediate {
                        crate::host_attachment::HostTerminalExitPolicy::UntrappableKill
                    } else {
                        crate::host_attachment::HostTerminalExitPolicy::Orderly
                    },
                );
                lease.finish_parked();
            }
            let mut claim =
                claim_selected_pending_owner_exit_from_store(&mut self.residents, now_ms, exact)?;
            admit_pending_terminal_cleanup(
                &mut self.host_attachments,
                &self.fibers,
                self.vm_registries.as_deref(),
                &mut claim,
                now_ms,
            );
            // Drop restores either the same admission or its accepted Prepare phase.
            drop(claim);
            return Some(PendingSelectedOwnerExitDrive::Reparked);
        }
        if self.host_attachments.receive_trace_pending(&due_pid) {
            let mut claim =
                claim_selected_pending_owner_exit_from_store(&mut self.residents, now_ms, exact)?;
            let attempt = match claim
                .work
                .as_ref()
                .expect("a trace-blocked exit retains its pending purpose")
            {
                ClaimedSelectedOwnerExitWork::Prepare { attempt, .. } => *attempt,
                ClaimedSelectedOwnerExitWork::DeferredOverride { .. }
                | ClaimedSelectedOwnerExitWork::LivePanic { .. }
                | ClaimedSelectedOwnerExitWork::PreparedContainment { .. } => {
                    unreachable!("only the first live-host exit waits for receive trace")
                }
            };
            let retry_not_before_ms = now_ms.saturating_add(1);
            claim.repark_selected(attempt, retry_not_before_ms);
            return Some(PendingSelectedOwnerExitDrive::Reparked);
        }
        if self.resident_execution_kind(&due_pid) == Some(ResidentExecutionKind::PendingSpawn) {
            // Prefix folding requires taskless roots. A reply-gated birth
            // retains its original plan until ACK, then imports the final
            // token and withdraws that plan into the same terminal cleanup
            // before entering the ordinary prefix transaction.
            let mut claim =
                claim_selected_pending_owner_exit_from_store(&mut self.residents, now_ms, exact)?;
            let birth = claim.lease.as_ref().is_some_and(|lease| {
                lease
                    .body()
                    .startup_cleanup
                    .as_ref()
                    .is_some_and(|cleanup| {
                        cleanup.matches(
                            &due_pid,
                            lease.address().directory_generation(),
                            crate::spawn_child::ChildExecutionKind::BeamIntent,
                        )
                    })
            });
            if birth {
                let lease = claim
                    .lease
                    .as_mut()
                    .expect("birth retry retains its resident");
                let (selected, attempt) = match claim.work.as_mut() {
                    Some(ClaimedSelectedOwnerExitWork::Prepare {
                        selected: Some(selected),
                        attempt,
                        ..
                    }) => (selected, *attempt),
                    _ => unreachable!("a gated birth retains its original preparation purpose"),
                };
                if lease.beam_birth_reply_pending()
                    || !install_pending_birth_terminal_token(
                        &self.state,
                        &self.host_attachments,
                        &self.fibers,
                        lease,
                    )
                {
                    let next = attempt.saturating_add(1);
                    claim.repark_selected(
                        next,
                        now_ms.saturating_add(selected_owner_exit_retry_delay_ms(next)),
                    );
                    return Some(PendingSelectedOwnerExitDrive::Reparked);
                }
                selected.prepared.birth_seq_trace_installed = true;
                selected
                    .prepared
                    .reproject_selected_holder(
                        lease,
                        self.state.term_domain_lease(),
                        &mut self.host_attachments,
                        &mut self.fibers,
                    )
                    .expect("the qualified birth holder withdraws into its admitted cleanup");
            }
            // Restore the same owner-exit claim before prefix folding leases
            // the exact now-taskless resident. No opcode gate is opened here.
            drop(claim);
        }
        // Exact startup advancement follows successful prefix folding above.
        let prefix_fatal = if exact.is_some()
            || self
                .residents
                .pending_owner_exit_front_is_closing()
                .expect("an indexed closing owner exit retains its Store authority")
        {
            None
        } else {
            match self.drain_selected_resident_staging_with_intent(
                &due_pid,
                None,
                ResidentStagedDrainIntent::OwnerExit,
                None,
                None,
            ) {
                ResidentStagedDrainOutcome::Drained { .. } => None,
                ResidentStagedDrainOutcome::SignalBoundary { .. } => {
                    unreachable!("a due owner exit drains signals without opening service")
                }
                #[cfg(feature = "beam")]
                ResidentStagedDrainOutcome::MessageQueueDataConversionRequired => {
                    unreachable!("a due owner exit does not resume queue conversion")
                }
                ResidentStagedDrainOutcome::Parked | ResidentStagedDrainOutcome::PendingSpawn => {
                    let mut claim = claim_selected_pending_owner_exit_from_store(
                        &mut self.residents,
                        now_ms,
                        exact,
                    )?;
                    let attempt = match claim
                        .work
                        .as_ref()
                        .expect("a rooted-prefix retry retains its pending purpose")
                    {
                        ClaimedSelectedOwnerExitWork::Prepare { attempt, .. }
                        | ClaimedSelectedOwnerExitWork::LivePanic { attempt, .. } => *attempt,
                        ClaimedSelectedOwnerExitWork::DeferredOverride { .. }
                        | ClaimedSelectedOwnerExitWork::PreparedContainment { .. } => {
                            unreachable!("a prepared close has no stable-prefix work left")
                        }
                    };
                    let next_attempt = attempt.saturating_add(1);
                    let retry_not_before_ms =
                        now_ms.saturating_add(selected_owner_exit_retry_delay_ms(next_attempt));
                    claim.repark_selected(next_attempt, retry_not_before_ms);
                    return Some(PendingSelectedOwnerExitDrive::Reparked);
                }
                ResidentStagedDrainOutcome::Missing => return None,
                ResidentStagedDrainOutcome::Fatal(mut fatal) => {
                    let incident = self.with_resident_owner(|owner| {
                        commit_contained_staged_failures(owner, &mut fatal)
                    });
                    Some((fatal.reason, incident))
                }
            }
        };

        let mut claim =
            claim_selected_pending_owner_exit_from_store(&mut self.residents, now_ms, exact)?;
        let overflow_retirement_incident = match Self::materialize_pending_work_overflow_reason(
            &mut self.state,
            &self.host_attachments,
            &self.fibers,
            &mut claim,
        ) {
            PendingWorkOverflowReasonBuild::Absent => false,
            PendingWorkOverflowReasonBuild::Ready {
                retirement_incident,
            } => retirement_incident,
            PendingWorkOverflowReasonBuild::Retry => {
                let attempt = match claim
                    .work
                    .as_ref()
                    .expect("a retryable overflow build retains its pending purpose")
                {
                    ClaimedSelectedOwnerExitWork::Prepare { attempt, .. } => *attempt,
                    _ => unreachable!("only overflow preparation builds a resident reason"),
                };
                let next_attempt = attempt.saturating_add(1);
                let retry_not_before_ms =
                    now_ms.saturating_add(selected_owner_exit_retry_delay_ms(next_attempt));
                claim.repark_selected(next_attempt, retry_not_before_ms);
                return Some(PendingSelectedOwnerExitDrive::Reparked);
            }
        };
        if let Some(
            ClaimedSelectedOwnerExitWork::Prepare {
                selected: Some(selected),
                ..
            }
            | ClaimedSelectedOwnerExitWork::LivePanic {
                selected: Some(selected),
                ..
            },
        ) = claim.work.as_mut()
        {
            selected.prepared.selected_prefix_drained = true;
        }
        let mut containment = prefix_fatal.is_some()
            || overflow_retirement_incident
            || matches!(
                claim.work.as_ref(),
                Some(ClaimedSelectedOwnerExitWork::Prepare {
                    containment: true,
                    ..
                })
            )
            || matches!(
                claim.work.as_ref(),
                Some(ClaimedSelectedOwnerExitWork::LivePanic { payload, .. })
                    if payload.containment()
            );
        if let Some((reason, incident)) = prefix_fatal {
            match claim
                .work
                .as_mut()
                .expect("a fatal stable prefix retains its selected terminal")
            {
                ClaimedSelectedOwnerExitWork::Prepare {
                    selected: Some(selected),
                    ..
                }
                | ClaimedSelectedOwnerExitWork::LivePanic {
                    selected: Some(selected),
                    ..
                } => {
                    retain_first_panic(incident, &mut selected.prepared.holder_drop_panic);
                    selected.replace_reason(reason);
                }
                _ => unreachable!("only unprepared owner exit drains a stable prefix"),
            }
        }
        if matches!(
            claim.work.as_ref(),
            Some(ClaimedSelectedOwnerExitWork::PreparedContainment { .. })
        ) {
            let prepared = claim.commit_prepared();
            return Some(if prepared.requires_containment() {
                PendingSelectedOwnerExitDrive::Contained(prepared)
            } else {
                PendingSelectedOwnerExitDrive::Prepared(prepared)
            });
        }

        let is_live_panic = matches!(
            claim.work.as_ref(),
            Some(ClaimedSelectedOwnerExitWork::LivePanic { .. })
        );
        if is_live_panic {
            let rootless_message = match claim
                .work
                .as_ref()
                .expect("an armed live panic retains its pending purpose")
            {
                ClaimedSelectedOwnerExitWork::LivePanic {
                    payload:
                        LivePanicOwnerExitPayload::Rootless {
                            message,
                            containment,
                        },
                    ..
                } => Some((message.clone(), *containment)),
                ClaimedSelectedOwnerExitWork::LivePanic {
                    payload: LivePanicOwnerExitPayload::Owned { .. },
                    ..
                } => None,
                _ => unreachable!("live panic classification retains its exact purpose"),
            };
            if let Some((message, payload_containment)) = rootless_message {
                match build_live_panic_reason(self.state.term_domain_lease(), message) {
                    Ok(reason) => {
                        let ClaimedSelectedOwnerExitWork::LivePanic { payload, .. } = claim
                            .work
                            .as_mut()
                            .expect("built live panic retains its armed purpose")
                        else {
                            unreachable!("live panic build retains its exact purpose")
                        };
                        *payload = LivePanicOwnerExitPayload::Owned {
                            reason: Some(reason),
                            containment: payload_containment,
                        };
                    }
                    Err((_payload, SelectedOwnerExitPrepareDisposition::Retry)) => {
                        let attempt = match claim
                            .work
                            .as_ref()
                            .expect("retryable live panic retains its armed purpose")
                        {
                            ClaimedSelectedOwnerExitWork::LivePanic { attempt, .. } => *attempt,
                            _ => unreachable!("live panic retry retains its exact purpose"),
                        };
                        let next_attempt = attempt.saturating_add(1);
                        let retry_not_before_ms =
                            now_ms.saturating_add(selected_owner_exit_retry_delay_ms(next_attempt));
                        claim.repark_selected(next_attempt, retry_not_before_ms);
                        return Some(PendingSelectedOwnerExitDrive::Reparked);
                    }
                    Err((_, SelectedOwnerExitPrepareDisposition::Capacity))
                    | Err((_, SelectedOwnerExitPrepareDisposition::Invariant)) => {
                        if let Some(ClaimedSelectedOwnerExitWork::LivePanic {
                            payload,
                            selected: Some(selected),
                            ..
                        }) = claim.work.as_mut()
                        {
                            payload.require_containment();
                            selected.replace_reason(ExitReason::SystemLimit);
                        }
                        containment = true;
                    }
                }
            }
            containment |= matches!(
                claim.work.as_ref(),
                Some(ClaimedSelectedOwnerExitWork::LivePanic { payload, .. })
                    if payload.containment()
            );
        }

        if matches!(
            claim.work.as_ref(),
            Some(
                ClaimedSelectedOwnerExitWork::Prepare { .. }
                    | ClaimedSelectedOwnerExitWork::LivePanic { .. }
            )
        ) {
            let advance = advance_claimed_selected_owner_exit(
                &mut self.state,
                &mut self.host_attachments,
                &mut self.fibers,
                &mut claim,
                containment,
            );
            return match advance {
                ClaimedSelectedOwnerExitAdvance::Prepared => Some(
                    PendingSelectedOwnerExitDrive::Prepared(claim.commit_prepared()),
                ),
                ClaimedSelectedOwnerExitAdvance::Contained => Some(
                    PendingSelectedOwnerExitDrive::Contained(claim.commit_prepared()),
                ),
                ClaimedSelectedOwnerExitAdvance::Deferred => {
                    let callback_abandoned = self
                        .host_attachments
                        .selected_hosted_exit_callback_abandoned(&due_pid);
                    claim.commit_deferred();
                    self.host_attachments
                        .complete_selected_hosted_exit_preparation(&due_pid);
                    if !callback_abandoned {
                        return Some(PendingSelectedOwnerExitDrive::Deferred);
                    }
                    match self
                        .select_hosted_exit_owned_completion(&due_pid)
                        .expect("an abandoned hosted-exit callback retains its prepared terminal")
                    {
                        ResidentTerminalStart::Prepared(prepared) => {
                            Some(PendingSelectedOwnerExitDrive::Prepared(prepared))
                        }
                        ResidentTerminalStart::Ready(selected) => {
                            self.finish_selected_resident_terminal(selected);
                            Some(PendingSelectedOwnerExitDrive::Deferred)
                        }
                        ResidentTerminalStart::Deferred | ResidentTerminalStart::Missing => {
                            Some(PendingSelectedOwnerExitDrive::Deferred)
                        }
                    }
                }
                ClaimedSelectedOwnerExitAdvance::Rejected(disposition) => {
                    let attempt = match claim
                        .work
                        .as_ref()
                        .expect("rejected selected fanout retains its armed purpose")
                    {
                        ClaimedSelectedOwnerExitWork::Prepare { attempt, .. }
                        | ClaimedSelectedOwnerExitWork::LivePanic { attempt, .. } => *attempt,
                        _ => unreachable!("fanout rejection retains selected work"),
                    };
                    if matches!(
                        disposition,
                        SelectedOwnerExitPrepareDisposition::Capacity
                            | SelectedOwnerExitPrepareDisposition::Invariant
                    ) && arm_claimed_owner_exit_containment_retry(&mut claim, disposition)
                    {
                        match advance_claimed_selected_owner_exit(
                            &mut self.state,
                            &mut self.host_attachments,
                            &mut self.fibers,
                            &mut claim,
                            true,
                        ) {
                            ClaimedSelectedOwnerExitAdvance::Prepared
                            | ClaimedSelectedOwnerExitAdvance::Contained => {
                                return Some(PendingSelectedOwnerExitDrive::Contained(
                                    claim.commit_prepared(),
                                ));
                            }
                            ClaimedSelectedOwnerExitAdvance::Deferred => {
                                unreachable!("forced containment cannot defer")
                            }
                            ClaimedSelectedOwnerExitAdvance::Rejected(_) => {}
                        }
                    }
                    let next_attempt = attempt.saturating_add(1);
                    let retry_not_before_ms =
                        now_ms.saturating_add(selected_owner_exit_retry_delay_ms(next_attempt));
                    claim.repark_selected(next_attempt, retry_not_before_ms);
                    Some(PendingSelectedOwnerExitDrive::Reparked)
                }
            };
        }

        match advance_deferred_owner_exit_override(
            &self.state,
            &mut self.host_attachments,
            &mut self.fibers,
            &mut claim,
        ) {
            Ok(()) => {
                let (prepared, _attempt) = claim.commit_override();
                Some(PendingSelectedOwnerExitDrive::Prepared(prepared))
            }
            Err(DeferredOwnerExitOverrideFailure::Retry) => {
                let attempt = match claim
                    .work
                    .as_ref()
                    .expect("a retryable override retains its pending purpose")
                {
                    ClaimedSelectedOwnerExitWork::DeferredOverride { attempt, .. } => *attempt,
                    ClaimedSelectedOwnerExitWork::Prepare { .. } => {
                        unreachable!("the override driver retains its exact purpose")
                    }
                    ClaimedSelectedOwnerExitWork::LivePanic { .. } => {
                        unreachable!("the live panic driver retains its exact purpose")
                    }
                    ClaimedSelectedOwnerExitWork::PreparedContainment { .. } => {
                        unreachable!("prepared containment bypasses override retry")
                    }
                };
                let next_attempt = attempt.saturating_add(1);
                let delay = selected_owner_exit_retry_delay_ms(next_attempt);
                let retry_not_before_ms = now_ms.saturating_add(delay);
                claim.repark_override(next_attempt, retry_not_before_ms);
                Some(PendingSelectedOwnerExitDrive::Reparked)
            }
            Err(DeferredOwnerExitOverrideFailure::Invariant) => Some(
                PendingSelectedOwnerExitDrive::Contained(claim.commit_override_containment()),
            ),
        }
    }

    /// Advance one native-only owner-exit retry under its exact Store claim.
    /// The admitted arrival prefix publishes through the same ProcessHeap
    /// inventory before the owner close can claim its detached fanout.
    #[cfg(not(feature = "beam"))]
    pub(crate) fn drive_due_native_owner_exit(
        &mut self,
        now_ms: u64,
    ) -> Option<PendingSelectedOwnerExitDrive> {
        let pid = due_pending_owner_exit_pid(&mut self.residents, now_ms)?;
        if self.residents.pending_owner_exit_is_admission(&pid) {
            let mut claim = claim_due_pending_owner_exit_from_store(&mut self.residents, now_ms)?;
            admit_pending_terminal_cleanup(
                &mut self.host_attachments,
                &self.fibers,
                &mut claim,
                now_ms,
            );
            drop(claim);
            return Some(PendingSelectedOwnerExitDrive::Reparked);
        }
        let prefix_fatal = if self
            .residents
            .pending_owner_exit_front_is_closing()
            .expect("a native owner-exit retry retains its indexed resident")
        {
            None
        } else {
            match self
                .drain_native_selected_resident_staging(&pid, ResidentStagedDrainIntent::OwnerExit)
            {
                ResidentStagedDrainOutcome::Drained { .. } => None,
                ResidentStagedDrainOutcome::SignalBoundary { .. } => {
                    unreachable!("an exiting native resident has no live introspect boundary")
                }
                #[cfg(feature = "beam")]
                ResidentStagedDrainOutcome::MessageQueueDataConversionRequired => {
                    unreachable!("an exiting native resident does not resume queue conversion")
                }
                ResidentStagedDrainOutcome::Parked | ResidentStagedDrainOutcome::PendingSpawn => {
                    let mut claim =
                        claim_due_pending_owner_exit_from_store(&mut self.residents, now_ms)?;
                    let attempt = match claim.work.as_ref() {
                        Some(ClaimedSelectedOwnerExitWork::Prepare { attempt, .. })
                        | Some(ClaimedSelectedOwnerExitWork::LivePanic { attempt, .. }) => *attempt,
                        _ => unreachable!("an unprepared native exit retains its retry purpose"),
                    };
                    let next_attempt = attempt.saturating_add(1);
                    let retry_not_before_ms =
                        now_ms.saturating_add(selected_owner_exit_retry_delay_ms(next_attempt));
                    claim.repark_selected(next_attempt, retry_not_before_ms);
                    return Some(PendingSelectedOwnerExitDrive::Reparked);
                }
                ResidentStagedDrainOutcome::Missing => return None,
                ResidentStagedDrainOutcome::Fatal(mut fatal) => {
                    let incident = self.with_resident_owner(|owner| {
                        commit_contained_staged_failures(owner, &mut fatal)
                    });
                    Some((fatal.reason, incident))
                }
            }
        };
        let mut claim = claim_due_pending_owner_exit_from_store(&mut self.residents, now_ms)?;
        let mut prefix_containment = prefix_fatal.is_some()
            || matches!(
                claim.work.as_ref(),
                Some(ClaimedSelectedOwnerExitWork::Prepare {
                    containment: true,
                    ..
                })
            )
            || matches!(
                claim.work.as_ref(),
                Some(ClaimedSelectedOwnerExitWork::LivePanic { payload, .. })
                    if payload.containment()
            );
        if let Some((reason, incident)) = prefix_fatal {
            let selected = match claim.work.as_mut() {
                Some(ClaimedSelectedOwnerExitWork::Prepare {
                    selected: Some(selected),
                    pending_work_overflow,
                    ..
                }) => {
                    *pending_work_overflow = None;
                    selected
                }
                Some(ClaimedSelectedOwnerExitWork::LivePanic {
                    selected: Some(selected),
                    ..
                }) => selected,
                _ => unreachable!("a fatal arrival prefix retains an unprepared exit"),
            };
            retain_first_panic(incident, &mut selected.prepared.holder_drop_panic);
            selected.replace_reason(reason);
        }
        if matches!(
            claim.work.as_ref(),
            Some(ClaimedSelectedOwnerExitWork::PreparedContainment { .. })
        ) {
            let prepared = claim.commit_prepared();
            return Some(if prepared.requires_containment() {
                PendingSelectedOwnerExitDrive::Contained(prepared)
            } else {
                PendingSelectedOwnerExitDrive::Prepared(prepared)
            });
        }
        match Self::materialize_native_pending_work_overflow_reason(
            &mut self.state,
            &mut self.host_attachments,
            &mut self.fibers,
            &mut claim,
        ) {
            PendingWorkOverflowReasonBuild::Absent => {}
            PendingWorkOverflowReasonBuild::Ready {
                retirement_incident,
            } => prefix_containment |= retirement_incident,
            PendingWorkOverflowReasonBuild::Retry => {
                let attempt = match claim.work.as_ref() {
                    Some(ClaimedSelectedOwnerExitWork::Prepare { attempt, .. }) => *attempt,
                    _ => unreachable!("a retryable native overflow retains its purpose"),
                };
                let next_attempt = attempt.saturating_add(1);
                let retry_not_before_ms =
                    now_ms.saturating_add(selected_owner_exit_retry_delay_ms(next_attempt));
                claim.repark_selected(next_attempt, retry_not_before_ms);
                return Some(PendingSelectedOwnerExitDrive::Reparked);
            }
        }
        if let Some(ClaimedSelectedOwnerExitWork::LivePanic {
            payload:
                LivePanicOwnerExitPayload::Rootless {
                    message,
                    containment,
                },
            ..
        }) = claim.work.as_ref()
        {
            let message = message.clone();
            let payload_containment = *containment;
            match build_live_panic_reason(self.state.term_domain_lease(), message) {
                Ok(reason) => {
                    let Some(ClaimedSelectedOwnerExitWork::LivePanic { payload, .. }) =
                        claim.work.as_mut()
                    else {
                        unreachable!("the live panic retains its retry purpose")
                    };
                    *payload = LivePanicOwnerExitPayload::Owned {
                        reason: Some(reason),
                        containment: payload_containment,
                    };
                }
                Err((_, disposition)) => {
                    if disposition != SelectedOwnerExitPrepareDisposition::Retry {
                        let Some(ClaimedSelectedOwnerExitWork::LivePanic {
                            selected: Some(selected),
                            payload,
                            ..
                        }) = claim.work.as_mut()
                        else {
                            unreachable!("the live panic retains its selected terminal")
                        };
                        payload.require_containment();
                        selected.replace_reason(ExitReason::SystemLimit);
                    }
                    let Some(ClaimedSelectedOwnerExitWork::LivePanic { attempt, .. }) =
                        claim.work.as_ref()
                    else {
                        unreachable!("the live panic retains its retry purpose")
                    };
                    let next_attempt = attempt.saturating_add(1);
                    let retry_not_before_ms =
                        now_ms.saturating_add(selected_owner_exit_retry_delay_ms(next_attempt));
                    claim.repark_selected(next_attempt, retry_not_before_ms);
                    return Some(PendingSelectedOwnerExitDrive::Reparked);
                }
            }
        }
        prefix_containment |= matches!(
            claim.work.as_ref(),
            Some(ClaimedSelectedOwnerExitWork::LivePanic { payload, .. })
                if payload.containment()
        );
        if matches!(
            claim.work.as_ref(),
            Some(
                ClaimedSelectedOwnerExitWork::Prepare { .. }
                    | ClaimedSelectedOwnerExitWork::LivePanic { .. }
            )
        ) {
            let containment = prefix_containment
                || matches!(
                    claim.work.as_ref(),
                    Some(ClaimedSelectedOwnerExitWork::Prepare {
                        containment: true,
                        ..
                    })
                );
            let advance = advance_claimed_selected_owner_exit(
                &mut self.state,
                &mut self.host_attachments,
                &mut self.fibers,
                &mut claim,
                containment,
            );
            return match advance {
                ClaimedSelectedOwnerExitAdvance::Prepared => Some(
                    PendingSelectedOwnerExitDrive::Prepared(claim.commit_prepared()),
                ),
                ClaimedSelectedOwnerExitAdvance::Contained => Some(
                    PendingSelectedOwnerExitDrive::Contained(claim.commit_prepared()),
                ),
                ClaimedSelectedOwnerExitAdvance::Deferred => {
                    claim.commit_deferred();
                    self.host_attachments
                        .complete_selected_hosted_exit_preparation(&pid);
                    Some(PendingSelectedOwnerExitDrive::Deferred)
                }
                ClaimedSelectedOwnerExitAdvance::Rejected(disposition) => {
                    let attempt = match claim.work.as_ref() {
                        Some(ClaimedSelectedOwnerExitWork::Prepare { attempt, .. })
                        | Some(ClaimedSelectedOwnerExitWork::LivePanic { attempt, .. }) => *attempt,
                        _ => unreachable!("rejected native fanout retains selected work"),
                    };
                    if disposition != SelectedOwnerExitPrepareDisposition::Retry
                        && arm_claimed_owner_exit_containment_retry(&mut claim, disposition)
                    {
                        match advance_claimed_selected_owner_exit(
                            &mut self.state,
                            &mut self.host_attachments,
                            &mut self.fibers,
                            &mut claim,
                            true,
                        ) {
                            ClaimedSelectedOwnerExitAdvance::Prepared
                            | ClaimedSelectedOwnerExitAdvance::Contained => {
                                return Some(PendingSelectedOwnerExitDrive::Contained(
                                    claim.commit_prepared(),
                                ));
                            }
                            ClaimedSelectedOwnerExitAdvance::Deferred => {
                                unreachable!("native containment cannot defer")
                            }
                            ClaimedSelectedOwnerExitAdvance::Rejected(_) => {}
                        }
                    }
                    let next_attempt = attempt.saturating_add(1);
                    let retry_not_before_ms =
                        now_ms.saturating_add(selected_owner_exit_retry_delay_ms(next_attempt));
                    claim.repark_selected(next_attempt, retry_not_before_ms);
                    Some(PendingSelectedOwnerExitDrive::Reparked)
                }
            };
        }
        match advance_deferred_owner_exit_override(
            &self.state,
            &mut self.host_attachments,
            &mut self.fibers,
            &mut claim,
        ) {
            Ok(()) => Some(PendingSelectedOwnerExitDrive::Prepared(
                claim.commit_override().0,
            )),
            Err(DeferredOwnerExitOverrideFailure::Invariant) => Some(
                PendingSelectedOwnerExitDrive::Contained(claim.commit_override_containment()),
            ),
            Err(DeferredOwnerExitOverrideFailure::Retry) => {
                let Some(ClaimedSelectedOwnerExitWork::DeferredOverride { attempt, .. }) =
                    claim.work.as_ref()
                else {
                    unreachable!("the override retains its retry purpose")
                };
                let next_attempt = attempt.saturating_add(1);
                let retry_not_before_ms =
                    now_ms.saturating_add(selected_owner_exit_retry_delay_ms(next_attempt));
                claim.repark_override(next_attempt, retry_not_before_ms);
                Some(PendingSelectedOwnerExitDrive::Reparked)
            }
        }
    }

    /// Physically close one structurally failed prepared selected terminal.
    ///
    /// This consumes the exact directory close claim and complete prepared
    /// relationship retirement. Scheduler-only supplemental policy is
    /// suppressed, while peers, resident, attachment, and process-admission
    /// slot still retire once.
    pub(crate) fn finish_contained_prepared_selected_resident_terminal(
        &mut self,
        selected: PreparedSelectedResidentTerminal,
    ) {
        let PreparedSelectedResidentTerminal { mut prepared } = selected;
        let PreparedSelectedResidentCloseState {
            closing,
            #[cfg(feature = "beam")]
                was_application_controller: _,
            containment: _,
            retry,
            retry_attempt: _,
            ..
        } = prepared
            .cleanup
            .close_state
            .take()
            .expect("final close consumes its admitted close state once");
        #[cfg(feature = "beam")]
        let port_down_gates = prepared.cleanup.classic_exit.ports.take();
        let owner_exit = prepared.cleanup.take_owner_exit();
        let _ = retry;
        let pid = prepared.pid.clone();
        #[cfg(feature = "beam")]
        let pending_receive_trace = self.pending_selected_receive_traces.remove(&pid);
        self.retire_selected_native_timers_for(&pid, prepared.directory);
        let absorb_holder_drop_panic = prepared.absorb_holder_drop_panic;
        let mut first = prepared.holder_drop_panic.take();
        #[cfg(feature = "beam")]
        retain_first_panic(
            pending_receive_trace.map_or(Ok(()), PendingSelectedReceiveTraceBatch::retire),
            &mut first,
        );
        #[cfg(feature = "beam")]
        let pg_services = self
            .vm_registries
            .as_ref()
            .map(|registries| &registries.services);
        let Self {
            state,
            residents,
            host_attachments,
            fibers,
            resource_owner_registry,
            ..
        } = self;
        residents
            .claim_current_thread()
            .expect("a contained selected terminal remains on its Store home");
        let mut lease = residents.lease_selected_closing(&closing, &owner_exit);
        let owner_down = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            state.remove_signal_subscriber(&pid);
            resource_owner_registry.fire_owner_down(&pid);
        }));
        retain_first_panic(owner_down, &mut first);
        #[cfg(feature = "beam")]
        if let Some(pg_services) = pg_services {
            let pg_cleanup = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                pg_services.cleanup_pg_process(&pid);
            }));
            retain_first_panic(pg_cleanup, &mut first);
        }
        let closing_disposition = lease.prepare_closing_disposition(&closing, &owner_exit);
        let (retirement, notification) =
            lease.with_prepared_closing_resident(&closing_disposition, |resident, _heap_scope| {
                let mut context = ResidentCallbackContext {
                    state,
                    residents: ResidentAccess::Current(resident),
                    current_disposition: &Cell::new(CurrentLeaseDisposition::Restore),
                    pending_selected_timer_delivery: None,
                };
                dreamvm_process::contain_prepared_selected_owner_exit(&mut context, owner_exit)
            });
        let close = finish_prepared_closing_resident_terminal(
            lease,
            closing,
            prepared,
            host_attachments,
            fibers,
            retirement,
        );
        #[cfg(feature = "beam")]
        if let Some(ports) = port_down_gates {
            for PreparedPortExitEndpoint { receipt, .. } in ports {
                if let Some(receipt) = receipt {
                    retain_first_panic(
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            receipt.release_downs();
                        })),
                        &mut first,
                    );
                }
            }
        }
        retain_first_panic(notification, &mut first);
        retain_first_panic(close, &mut first);
        if let Some(payload) = first {
            if absorb_holder_drop_panic {
                crate::host_attachment::retire_panic_contained(payload);
            } else {
                std::panic::resume_unwind(payload);
            }
        }
    }

    /// Commit one fully prepared selected owner-exit and physical close.
    ///
    /// Scheduler-owned ports, ETS objects, resources, and tracing borrow the
    /// prepared external reason before this method. This terminal publishes
    /// process relationships and then consumes the exact resident seat.
    pub(crate) fn finish_prepared_selected_resident_terminal(
        &mut self,
        selected: PreparedSelectedResidentTerminal,
    ) {
        if selected.requires_containment() {
            self.finish_contained_prepared_selected_resident_terminal(selected);
            return;
        }
        let PreparedSelectedResidentTerminal { mut prepared } = selected;
        let PreparedSelectedResidentCloseState {
            closing,
            #[cfg(feature = "beam")]
                was_application_controller: _,
            containment: _,
            retry,
            retry_attempt: _,
            ..
        } = prepared
            .cleanup
            .close_state
            .take()
            .expect("final close consumes its admitted close state once");
        #[cfg(feature = "beam")]
        let port_down_gates = prepared.cleanup.classic_exit.ports.take();
        let owner_exit = prepared.cleanup.take_owner_exit();
        let _ = retry;
        let pid = prepared.pid.clone();
        #[cfg(feature = "beam")]
        let pending_receive_trace = self.pending_selected_receive_traces.remove(&pid);
        self.retire_selected_native_timers_for(&pid, prepared.directory);
        let absorb_holder_drop_panic = prepared.absorb_holder_drop_panic;
        let mut first = prepared.holder_drop_panic.take();
        #[cfg(feature = "beam")]
        retain_first_panic(
            pending_receive_trace.map_or(Ok(()), PendingSelectedReceiveTraceBatch::retire),
            &mut first,
        );
        #[cfg(feature = "beam")]
        let pg_services = self
            .vm_registries
            .as_ref()
            .map(|registries| &registries.services);
        let Self {
            state,
            residents,
            host_attachments,
            fibers,
            resource_owner_registry,
            ..
        } = self;
        residents
            .claim_current_thread()
            .expect("a prepared selected terminal remains on its Store home");
        let mut lease = residents.lease_selected_closing(&closing, &owner_exit);
        let owner_down = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            state.remove_signal_subscriber(&pid);
            resource_owner_registry.fire_owner_down(&pid);
        }));
        retain_first_panic(owner_down, &mut first);
        #[cfg(feature = "beam")]
        if let Some(pg_services) = pg_services {
            let pg_cleanup = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                pg_services.cleanup_pg_process(&pid);
            }));
            retain_first_panic(pg_cleanup, &mut first);
        }
        let closing_disposition = lease.prepare_closing_disposition(&closing, &owner_exit);
        let (retirement, notification) =
            lease.with_prepared_closing_resident(&closing_disposition, |resident, _heap_scope| {
                let mut context = ResidentCallbackContext {
                    state,
                    residents: ResidentAccess::Current(resident),
                    current_disposition: &Cell::new(CurrentLeaseDisposition::Restore),
                    pending_selected_timer_delivery: None,
                };
                dreamvm_process::commit_selected_owner_exit(&mut context, owner_exit)
            });
        let close = finish_prepared_closing_resident_terminal(
            lease,
            closing,
            prepared,
            host_attachments,
            fibers,
            retirement,
        );
        #[cfg(feature = "beam")]
        if let Some(ports) = port_down_gates {
            for PreparedPortExitEndpoint { receipt, .. } in ports {
                if let Some(receipt) = receipt {
                    retain_first_panic(
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            receipt.release_downs();
                        })),
                        &mut first,
                    );
                }
            }
        }
        retain_first_panic(notification, &mut first);
        retain_first_panic(close, &mut first);
        if let Some(payload) = first {
            if absorb_holder_drop_panic {
                crate::host_attachment::retire_panic_contained(payload);
            } else {
                std::panic::resume_unwind(payload);
            }
        }
    }

    /// Select and close one resident when no higher cleanup layer intervenes.
    pub(crate) fn exit_process(&mut self, pid: &DreamPid, reason: ExitReason) {
        match self
            .select_resident_exit(pid, reason)
            .expect("resident terminal prevalidation must match exact authority")
        {
            ResidentTerminalStart::Ready(selected) => {
                self.finish_selected_resident_terminal(selected)
            }

            ResidentTerminalStart::Prepared(prepared) => {
                self.finish_prepared_selected_resident_terminal(prepared)
            }
            ResidentTerminalStart::Missing | ResidentTerminalStart::Deferred => {}
        }
    }

    /// Keep a BEAM signal-selected close in its existing owner-exit purpose
    /// until the scheduler finishes external cleanup through the original Home.
    pub(crate) fn retain_selected_signal_exit_for_scheduler(
        &mut self,
        pid: &DreamPid,
        reason: ExitReason,
    ) {
        #[cfg(feature = "beam")]
        match self
            .select_resident_exit(pid, reason)
            .expect("the selected signal retains its exact terminal authority")
        {
            ResidentTerminalStart::Ready(selected) => {
                self.park_selected_owner_exit_retry(selected, 0, dreamvm_timer::now_ms());
            }
            ResidentTerminalStart::Prepared(prepared) => {
                self.park_prepared_selected_owner_exit_retry(prepared, 0, dreamvm_timer::now_ms());
            }
            ResidentTerminalStart::Missing | ResidentTerminalStart::Deferred => {}
        }
        #[cfg(not(feature = "beam"))]
        self.exit_process(pid, reason);
    }

    /// Select one exact canonical owner-exit reason and drive the existing
    /// retryable resident terminal transaction.
    pub(crate) fn exit_process_owned(&mut self, pid: &DreamPid, reason: Option<OwnedTerm>) {
        let selected = match reason {
            None => self.select_resident_exit(pid, ExitReason::Normal),
            Some(reason) => self.select_owned_replacement_host_exit(pid, reason),
        }
        .expect("resident terminal prevalidation must retain exact owned authority");
        match selected {
            ResidentTerminalStart::Ready(selected) => {
                self.finish_selected_resident_terminal(selected)
            }
            ResidentTerminalStart::Prepared(prepared) => {
                self.finish_prepared_selected_resident_terminal(prepared)
            }
            ResidentTerminalStart::Missing | ResidentTerminalStart::Deferred => {}
        }
    }

    /// Select and close one resident after a reply publication incident.
    ///
    /// The incident remains the chronological first owner-exit payload and is
    /// retired only after relationship cleanup and physical close. It never
    /// resumes through the scheduler after a reply has become durable.
    pub(crate) fn exit_process_with_contained_incident(
        &mut self,
        pid: &DreamPid,
        reason: ExitReason,
        incident: crate::host_attachment::HostPanic,
    ) {
        let selected = match self.select_resident_exit(pid, reason) {
            Ok(selected) => selected,
            Err(error) => {
                tracing::error!(
                    target: "dreamvm_sched::system_task",
                    ?error,
                    "failed to select CPC publication containment"
                );
                crate::host_attachment::retire_panic_contained(incident);
                return;
            }
        };
        match selected {
            ResidentTerminalStart::Ready(mut selected) => {
                selected.retain_contained_publication_incident(incident);
                self.finish_selected_resident_terminal(selected);
            }
            ResidentTerminalStart::Prepared(mut prepared) => {
                prepared.retain_contained_publication_incident(incident);
                self.finish_contained_prepared_selected_resident_terminal(prepared);
            }
            ResidentTerminalStart::Missing | ResidentTerminalStart::Deferred => {
                crate::host_attachment::retire_panic_contained(incident);
            }
        }
    }

    /// Terminate a native process through every kernel-owned lifecycle seam.
    ///
    /// Higher runtime layers use this instead of reaching into resident
    /// storage. The full BEAM scheduler provides the same method name and adds
    /// its ports, ETS, application, and trace cleanup.
    #[doc(hidden)]
    pub fn terminate_process(&mut self, pid: &DreamPid, reason: ExitReason) {
        if pid.local_parts(self.state().identity_domain()).is_none() {
            return;
        }
        let Some(pid) = self.resident_pid(pid) else {
            return;
        };
        self.exit_process(&pid, reason);
    }

    /// Reap a hosted service whose drive task never started.
    #[doc(hidden)]
    pub fn reap_failed_hosted_service_start(&mut self, pid: &DreamPid) {
        self.reap_failed_hosted_service_start_with_placement(pid, None);
    }

    /// Reap one failed hosted service after terminal prevalidation, removing
    /// its optional static placement only once the exact terminal is selected.
    ///
    /// A missing resident or any attachment/startup mismatch leaves placement
    /// untouched. After `Ready`, routing is withdrawn before the common owner
    /// walk makes the process unobservable and before composite destruction.
    pub(crate) fn reap_failed_hosted_service_start_with_placement(
        &mut self,
        pid: &DreamPid,
        placement: Option<&MigrationOverride>,
    ) {
        if pid.local_parts(self.state().identity_domain()).is_none() {
            return;
        }
        let Some(pid) = self.resident_pid(pid) else {
            return;
        };
        match self
            .select_resident_halt(&pid)
            .expect("a failed hosted-service start retains exact terminal authority")
        {
            ResidentHaltStart::Ready(selected) => {
                if let Some(placement) = placement {
                    placement.remove(&pid);
                }
                self.finish_selected_halt_terminal(selected)
            }

            ResidentHaltStart::Missing => {
                unreachable!("an installed unstarted host closes synchronously")
            }
        }
    }

    /// Retain one generation-bound direct exit at the HostOp FIFO cutoff.
    pub(crate) fn accept_selected_host_exit_source(
        &mut self,
        from: DreamPid,
        generation: DirectoryGeneration,
        to: DreamPid,
        source: SelectedHostSendSource,
        ack: Option<ProcessEffectAck>,
    ) {
        if !self.hosted_terminal_effect_matches(&from, generation, true)
            || self.selected_host_op_cutoff_active()
        {
            if let Some(ack) = ack {
                ack.complete(Err(ProcessEffectError::ProcessGone));
            }
            if let Some(incident) = source.retire_with_incident() {
                crate::host_attachment::retire_panic_contained(incident);
            }
            return;
        }
        self.pending_selected_off_vm_send = Some(PendingSelectedOffVmSend {
            from,
            purpose: PendingSelectedHostPublicationPurpose::Exit {
                to,
                generation,
                ack,
            },
            state: PendingSelectedOffVmSendState::Semantic(source),
        });
    }

    /// Retain one rootless native-process terminal at the external-ingress
    /// FIFO cutoff. A startup close keeps the exact ticket in the same
    /// transaction until the scheduler has built and selected its reason.
    pub(crate) fn accept_selected_native_exit_source(
        &mut self,
        pid: DreamPid,
        generation: DirectoryGeneration,
        source: SelectedNativeExitSource,
        startup: Option<(
            Option<crate::spawn_child::ChildExecutionKind>,
            Arc<crate::spawn_child::StartupCloseTicket>,
        )>,
    ) {
        if self
            .state()
            .pid_directory_handle()
            .directory_generation(&pid)
            != Some(generation)
            || !self.contains_resident(&pid)
            || self.selected_host_op_cutoff_active()
        {
            if let Some((_, ticket)) = startup {
                ticket.interrupt_selected_reason();
                ticket.complete();
            }
            if let Some(incident) = source.retire_with_incident() {
                crate::host_attachment::retire_panic_contained(incident);
            }
            return;
        }
        let disposition = if source.is_normal() {
            SelectedNativeExitDisposition::Normal
        } else if source.is_kill() {
            SelectedNativeExitDisposition::Kill
        } else if source.is_system_limit() {
            SelectedNativeExitDisposition::SystemLimit
        } else {
            SelectedNativeExitDisposition::Owned
        };
        let source = source.into_host_send_source();
        self.pending_selected_off_vm_send = Some(PendingSelectedOffVmSend {
            from: pid,
            purpose: PendingSelectedHostPublicationPurpose::NativeExit {
                generation,
                disposition,
                startup: startup
                    .map(|(kind, ticket)| PendingSelectedNativeStartup { kind, ticket }),
            },
            state: PendingSelectedOffVmSendState::Semantic(source),
        });
    }

    /// Admit a terminal effect only against its captured live generation or
    /// the same retained close, according to the purpose.
    pub(crate) fn hosted_terminal_effect_matches(
        &mut self,
        owner: &DreamPid,
        generation: dreamvm_process::DirectoryGeneration,
        allow_live: bool,
    ) -> bool {
        (allow_live
            && self
                .state()
                .pid_directory_handle()
                .directory_generation(owner)
                == Some(generation)
            && self.contains_resident(owner))
            || self.hosted_callback_close_matches(owner, generation)
    }

    pub(crate) fn settle_selected_host_exit(
        &mut self,
        from: DreamPid,
        generation: DirectoryGeneration,
        to: DreamPid,
        reason: OwnedTerm,
        ack: Option<ProcessEffectAck>,
    ) -> bool {
        if !self.hosted_terminal_effect_matches(&from, generation, true) {
            if let Some(ack) = ack {
                ack.complete(Err(ProcessEffectError::ProcessGone));
            }
            return true;
        }
        if to.local_parts(self.state().identity_domain()).is_none() {
            #[cfg(not(feature = "beam"))]
            {
                if let Some(ack) = ack {
                    ack.complete(Err(ProcessEffectError::RemoteUnsupported));
                }
                return true;
            }
            #[cfg(feature = "beam")]
            {
                if !self.state().has_distribution_identity() {
                    if let Some(ack) = ack {
                        ack.complete(Err(ProcessEffectError::RemoteUnsupported));
                    }
                    return true;
                }
                let target_node = match erly_symbols::NodeName::parse(to.node_atom().as_str()) {
                    Ok(node) => node,
                    Err(_) => {
                        if let Some(ack) = ack {
                            ack.complete(Err(ProcessEffectError::RemoteUnsupported));
                        }
                        return true;
                    }
                };
                let admission = match self.state_mut().prepare_owned_dist_exit(
                    target_node,
                    from.clone(),
                    dreamvm_process::DistExitTarget::Pid(to.clone()),
                    false,
                ) {
                    Ok(admission) => admission,
                    Err(()) => {
                        self.pending_selected_off_vm_send = Some(PendingSelectedOffVmSend {
                            from,
                            purpose: PendingSelectedHostPublicationPurpose::Exit {
                                to,
                                generation,
                                ack,
                            },
                            state: PendingSelectedOffVmSendState::Owned(reason),
                        });
                        return true;
                    }
                };
                self.state_mut().commit_owned_dist_exit(
                    admission,
                    ResidentOwnedSendPayload::from_owned_message(reason),
                );
                if let Some(ack) = ack {
                    ack.complete(Ok(ProcessEffectOutcome::ExitAccepted { fatal_self: false }));
                }
                return true;
            }
        }

        let fatal_self_exit = to == from
            && self
                .with_resident(&to, |process| {
                    !process.flags.trap_exit
                        || reason
                            .as_portable_atom()
                            .is_some_and(|atom| atom.as_str() == "kill")
                })
                .unwrap_or(false);
        match self.publish_selected_host_exit(&to, &from, reason.clone(), to == from) {
            SelectedInboundExitPublication::Retry => {
                self.pending_selected_off_vm_send = Some(PendingSelectedOffVmSend {
                    from,
                    purpose: PendingSelectedHostPublicationPurpose::Exit {
                        to,
                        generation,
                        ack,
                    },
                    state: PendingSelectedOffVmSendState::Owned(reason),
                });
            }
            SelectedInboundExitPublication::Settled {
                retirement_incident: false,
                incident: None,
            } => {
                if let Some(ack) = ack {
                    ack.complete(Ok(ProcessEffectOutcome::ExitAccepted {
                        fatal_self: fatal_self_exit,
                    }));
                }
            }
            SelectedInboundExitPublication::Settled {
                retirement_incident,
                incident,
            }
            | SelectedInboundExitPublication::Fatal {
                retirement_incident,
                incident,
            } => {
                if retirement_incident {
                    tracing::error!(
                        target: "dreamvm_sched::off_vm_exit",
                        "selected exit source retirement contained a panic"
                    );
                }
                if let Some(incident) = incident {
                    crate::host_attachment::retire_panic_contained(incident);
                }
                if let Some(ack) = ack {
                    ack.complete(Err(ProcessEffectError::EncodingUnavailable));
                }
            }
        }
        true
    }

    pub(crate) fn settle_selected_native_exit(
        &mut self,
        pid: DreamPid,
        generation: DirectoryGeneration,
        disposition: SelectedNativeExitDisposition,
        startup: Option<PendingSelectedNativeStartup>,
        reason: OwnedTerm,
    ) -> bool {
        if self
            .state()
            .pid_directory_handle()
            .directory_generation(&pid)
            != Some(generation)
            || !self.contains_resident(&pid)
        {
            if let Some(startup) = startup {
                startup.ticket.store_selected_reason(reason);
                startup.ticket.complete();
            }
            return true;
        }
        if let Some(startup) = startup {
            self.settle_selected_native_startup_exit(pid, generation, disposition, startup, reason);
            return true;
        }
        match disposition {
            SelectedNativeExitDisposition::Normal => self.exit_process(&pid, ExitReason::Normal),
            SelectedNativeExitDisposition::Kill => self.exit_process(&pid, ExitReason::Kill),
            SelectedNativeExitDisposition::SystemLimit => {
                self.exit_process(&pid, ExitReason::SystemLimit)
            }
            SelectedNativeExitDisposition::Owned => self.exit_process_owned(&pid, Some(reason)),
        }
        true
    }

    pub(crate) fn settle_selected_native_startup_exit(
        &mut self,
        pid: DreamPid,
        generation: DirectoryGeneration,
        disposition: SelectedNativeExitDisposition,
        startup: PendingSelectedNativeStartup,
        reason: OwnedTerm,
    ) {
        let terminal = match (startup.kind, disposition) {
            (None, SelectedNativeExitDisposition::Owned) => self
                .select_claimed_startup_close_request(
                    &pid,
                    generation,
                    crate::spawn_child::ChildCloseReason::Owned(
                        dreamvm_process::SelectedStartupCloseReason::from_owned(reason),
                    ),
                    &startup.ticket,
                ),
            (None, SelectedNativeExitDisposition::Kill) => {
                startup.ticket.store_selected_reason(reason);
                self.select_claimed_startup_close_request(
                    &pid,
                    generation,
                    crate::spawn_child::ChildCloseReason::Kill,
                    &startup.ticket,
                )
            }
            (None, SelectedNativeExitDisposition::Normal)
            | (None, SelectedNativeExitDisposition::SystemLimit) => {
                self.select_claimed_owned_startup_close(&pid, generation, reason, &startup.ticket)
            }
            (Some(kind), SelectedNativeExitDisposition::Normal)
            | (Some(kind), SelectedNativeExitDisposition::Kill)
            | (Some(kind), SelectedNativeExitDisposition::SystemLimit) => {
                startup.ticket.store_selected_reason(reason);
                let reason = match disposition {
                    SelectedNativeExitDisposition::Normal => ExitReason::Normal,
                    SelectedNativeExitDisposition::Kill => ExitReason::Kill,
                    SelectedNativeExitDisposition::SystemLimit => ExitReason::SystemLimit,
                    SelectedNativeExitDisposition::Owned => unreachable!(),
                };
                self.select_startup_close_request(&pid, generation, kind, reason, &startup.ticket)
                    .map(|selected| {
                        selected
                            .map_or(ResidentTerminalStart::Missing, ResidentTerminalStart::Ready)
                    })
            }
            (Some(kind), SelectedNativeExitDisposition::Owned) => self
                .select_owned_startup_close_request(
                    &pid,
                    generation,
                    kind,
                    dreamvm_process::SelectedStartupCloseReason::from_owned(reason),
                    &startup.ticket,
                ),
        }
        .expect("a native startup close retains its exact terminal authority");
        match terminal {
            ResidentTerminalStart::Ready(selected) => {
                self.finish_selected_resident_terminal(selected)
            }
            ResidentTerminalStart::Prepared(prepared) => {
                self.finish_prepared_selected_resident_terminal(prepared)
            }
            ResidentTerminalStart::Missing | ResidentTerminalStart::Deferred => {}
        }
    }

    /// Retain the exact native queue-limit source until its selected owner
    /// close can build under a complete process root inventory.
    #[cfg(not(feature = "beam"))]
    pub(crate) fn terminate_native_selected_pending_overflow(
        &mut self,
        pid: &DreamPid,
        source: PendingWorkOverflowReason,
    ) {
        match self
            .select_pending_work_overflow_exit(pid, source.kind, source.limit)
            .expect("a native overload retains its exact selected terminal")
        {
            ResidentTerminalStart::Ready(selected) => {
                self.finish_selected_resident_terminal(selected);
            }
            ResidentTerminalStart::Prepared(prepared) => {
                self.finish_prepared_selected_resident_terminal(prepared);
            }
            ResidentTerminalStart::Deferred | ResidentTerminalStart::Missing => {}
        }
    }

    /// Native shutdown has no OTP application-controller hooks to run.
    pub fn apply_kernel_shutdown_hooks_bounded(
        &mut self,
        _timeout_ms: &mut Option<u64>,
        _started: Instant,
        _fallback_ms: u64,
    ) -> bool {
        true
    }

    /// Native-only runtimes have no kernel application environment deadline.
    pub fn apply_kernel_shutdown_timeout(&self, _timeout_ms: &mut Option<u64>) {}

    /// Begin callback-free native shutdown through original host cancellation.
    /// Final contained halt still retires remaining non-host resident bodies.
    pub fn begin_shutdown_drain(&mut self) {
        self.begin_hosted_shutdown();
    }

    /// Close a seated native child whose builder failed before acceptance.
    /// The admission-abort terminal absorbs cleanup incidents so the caller's
    /// already selected startup failure remains authoritative.
    #[cfg(not(feature = "beam"))]
    pub(crate) fn reap_failed_child_admission_owned(
        &mut self,
        pid: &DreamPid,
        generation: DirectoryGeneration,
        kind: crate::spawn_child::ChildExecutionKind,
        reason: dreamvm_process::SelectedStartupCloseReason,
        ticket: &Arc<crate::spawn_child::StartupCloseTicket>,
    ) {
        if !self.contains_resident(pid) {
            drop(reason);
            return;
        }
        let terminal = self
            .select_owned_child_admission_abort(pid, generation, kind, reason, ticket)
            .expect("a failed native child admission retains exact terminal authority");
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

    /// Import one exact terminal spawn source and seal its OTP-shaped reason
    /// before the taskless child enters ordinary owner-exit selection.
    #[cfg(feature = "beam")]
    pub(crate) fn build_selected_pending_beam_exit(
        &mut self,
        pid: &DreamPid,
        expected: &crate::resident_store::PendingBeamIntentHeader,
        plan: PreparedTermBuildPlan,
    ) -> SelectedPendingBeamExit {
        use dreamvm_gc::{
            ProcessRecoverableOwnedTermInstallFailure,
            ProcessRegionOwnedTermTermBuildPreparationFailure as PreparationFailure,
        };

        let expected_roots = match expected {
            crate::resident_store::PendingBeamIntentHeader::Mfa { arity, .. } => *arity,
            crate::resident_store::PendingBeamIntentHeader::BadArityFun
            | crate::resident_store::PendingBeamIntentHeader::BadFunTuple => 1,
        };
        let mut source = Vec::new();
        if source.try_reserve_exact(expected_roots).is_err() || source.capacity() != expected_roots
        {
            return SelectedPendingBeamExit::Retry;
        }

        let (state, residents, absence) = match self.split_resident_gc_owner(pid) {
            Ok(parts) => parts,
            Err(_) => return SelectedPendingBeamExit::Stale,
        };
        let term_lease = state.term_domain_lease();
        let state_roots = state.gc_root_authorities();
        let atom_table = state.atom_table();
        let Some(mut lease) = residents.lease_pid(pid).ok().flatten() else {
            return SelectedPendingBeamExit::Stale;
        };
        if lease.execution_kind() != ResidentExecutionKind::PendingSpawn {
            let _ = lease.restore_origin();
            return SelectedPendingBeamExit::Stale;
        }
        let mut claim = lease
            .claim_pending_beam_intent()
            .expect("an exact pending-spawn lease claims its current FIFO front");
        let intent = claim.take_intent();
        let matches_expected = match (&intent, expected) {
            (
                dreamvm_process::SpawnIntent::Mfa {
                    module,
                    function,
                    args,
                },
                crate::resident_store::PendingBeamIntentHeader::Mfa {
                    module: expected_module,
                    function: expected_function,
                    arity,
                },
            ) => module == expected_module && function == expected_function && args.len() == *arity,
            (
                dreamvm_process::SpawnIntent::FastMfa {
                    module,
                    function,
                    args,
                },
                crate::resident_store::PendingBeamIntentHeader::Mfa {
                    module: expected_module,
                    function: expected_function,
                    arity,
                },
            ) => module == expected_module && function == expected_function && args.len() == *arity,
            (
                dreamvm_process::SpawnIntent::BadArityFun { .. },
                crate::resident_store::PendingBeamIntentHeader::BadArityFun,
            )
            | (
                dreamvm_process::SpawnIntent::BadFunTuple { .. },
                crate::resident_store::PendingBeamIntentHeader::BadFunTuple,
            ) => true,
            _ => false,
        };
        if !matches_expected {
            claim.restore_intent(intent);
            drop(claim);
            let _ = lease.restore_origin();
            return SelectedPendingBeamExit::Stale;
        }
        match intent {
            dreamvm_process::SpawnIntent::Mfa { args, .. } => source.extend(args),
            dreamvm_process::SpawnIntent::FastMfa {
                module: fast_module,
                function: fast_function,
                args: fast_args,
            } => {
                let converted = claim.with_heap_scope(|_process, mut heap_scope, _store| {
                    for arg in fast_args.as_slice() {
                        let owned = match arg {
                            dreamvm_process::FastSpawnArg::Nil => {
                                dreamvm_term::OwnedTerm::portable_nil()
                            }
                            dreamvm_process::FastSpawnArg::EmptyTuple => {
                                dreamvm_term::OwnedTerm::portable_empty_tuple()
                            }
                            dreamvm_process::FastSpawnArg::Small(val) => {
                                dreamvm_term::OwnedTerm::portable_small(*val).ok()?
                            }
                            dreamvm_process::FastSpawnArg::Atom(atom) => {
                                dreamvm_term::OwnedTerm::portable_atom(atom.clone())
                            }
                            dreamvm_process::FastSpawnArg::LocalPid(local_pid) => {
                                let word = heap_scope.local_pid(local_pid).ok()?;
                                let mut retirement = None;
                                let detached =
                                    heap_scope.detach_owned_term(term_lease, word, &mut retirement);
                                drop(retirement);
                                detached.result.ok()?
                            }
                            dreamvm_process::FastSpawnArg::LocalZeroEnvFun(fun) => {
                                let word = heap_scope
                                    .try_alloc_local_fun(dreamvm_term::LocalFunAllocationInput {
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
                                    })
                                    .ok()??;
                                let mut retirement = None;
                                let detached =
                                    heap_scope.detach_owned_term(term_lease, word, &mut retirement);
                                drop(retirement);
                                detached.result.ok()?
                            }
                        };
                        source.push(owned);
                    }
                    Some(())
                });
                if converted.is_none() {
                    drop(source);
                    drop(plan);
                    claim.restore_intent(dreamvm_process::SpawnIntent::FastMfa {
                        module: fast_module,
                        function: fast_function,
                        args: fast_args,
                    });
                    drop(claim);
                    let _ = lease.restore_origin();
                    return SelectedPendingBeamExit::Retry;
                }
            }
            dreamvm_process::SpawnIntent::BadArityFun { closure } => source.push(closure),
            dreamvm_process::SpawnIntent::BadFunTuple { tuple } => source.push(tuple),
        }
        let mut owned = Some(source);
        let mut plan = Some(plan);
        let built = claim.with_heap_scope(|process, mut heap_scope, store| {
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
                    PreparationFailure::Inventory(_)
                    | PreparationFailure::RootScratchAllocationFailure
                    | PreparationFailure::EncodeFenced,
                ) => return Ok(None),
                Err(PreparationFailure::TermDomain(_) | PreparationFailure::Build(_)) => {
                    return Err(());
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
                    return Ok(None);
                }
            };
            let (built, _objects, _words, retirement_incident) = commit.into_parts();
            let (reason, literal_area_admissions) =
                ExitReason::from_selected_process_build(&heap_scope, built);
            drop(retained_zero_roots);
            Ok(Some((reason, literal_area_admissions, retirement_incident)))
        });

        match built {
            Ok(None) => {
                let source = owned.expect("a retry retains every selected terminal source");
                drop(plan);
                let restored = match expected {
                    crate::resident_store::PendingBeamIntentHeader::Mfa {
                        module,
                        function,
                        ..
                    } => dreamvm_process::SpawnIntent::Mfa {
                        module: module.clone(),
                        function: function.clone(),
                        args: source,
                    },
                    crate::resident_store::PendingBeamIntentHeader::BadArityFun => {
                        let mut source = source.into_iter();
                        let closure = source.next().expect("badarity retry retains its closure");
                        debug_assert!(source.next().is_none());
                        dreamvm_process::SpawnIntent::BadArityFun { closure }
                    }
                    crate::resident_store::PendingBeamIntentHeader::BadFunTuple => {
                        let mut source = source.into_iter();
                        let tuple = source.next().expect("badfun retry retains its tuple");
                        debug_assert!(source.next().is_none());
                        dreamvm_process::SpawnIntent::BadFunTuple { tuple }
                    }
                };
                claim.restore_intent(restored);
                drop(claim);
                let _ = lease.restore_origin();
                SelectedPendingBeamExit::Retry
            }
            Err(()) => {
                drop(owned);
                drop(plan);
                claim.commit_taskless();
                lease.finish_parked();
                SelectedPendingBeamExit::Fatal
            }
            Ok(Some((reason, literal_area_admissions, retirement_incident))) => {
                debug_assert!(owned.is_none());
                debug_assert!(plan.is_none());
                claim.commit_taskless();
                lease.finish_parked();
                SelectedPendingBeamExit::Ready {
                    reason,
                    literal_area_admissions,
                    retirement_incident,
                }
            }
        }
    }

    // -----------------------------------------------------------------------
    // Resident enumeration
    // -----------------------------------------------------------------------

    #[cfg(feature = "beam")]
    pub(crate) fn shutdown_resident_seat_count(&self) -> usize {
        self.residents.shutdown_resident_seat_count()
    }

    #[cfg(feature = "beam")]
    pub(crate) fn shutdown_resident_pid_at_seat(
        &self,
        seat: usize,
    ) -> Result<Option<DreamPid>, ResidentSeatError> {
        self.residents.shutdown_resident_pid_at_seat(seat)
    }
}
