//! Host ops, queries, fan-out and staged-ingress drains.

use crate::process_kernel::*;

/// Finish the original ordinary signal prefix after its front has committed.
#[cfg(feature = "beam")]
fn finish_ordinary_staged_signal_boundary(
    resident: &mut crate::resident_store::ActiveBeamResidentScope<'_>,
    owner: dreamvm_process::ArrivalOwnerClaim,
    retirement_incident: bool,
) -> ResidentStagedDrainTransaction {
    let mut suffix = dreamvm_process::ArrivalIngress::begin_guarded_resident_drain(owner);
    let retained = suffix
        .claim_front()
        .map(|front| front.restore_and_take_owner_claim());
    if let Some(owner) = retained {
        resident.process_mut().restore_arrival_owner_claim(owner);
    } else if resident.has_current_pending_action() {
        // The guarded empty probe atomically quiets ingress. The original
        // Service owns this prefix, so no empty Action may wake its receive.
        resident.complete_current_pending_action();
    }
    ResidentStagedDrainTransaction::SignalBoundary {
        retirement_incident,
    }
}

impl ProcessKernel {
    #[cfg(feature = "beam")]
    pub(crate) fn resume_beam_after_autoload(
        &mut self,
        pid: &DreamPid,
        failed: Option<dreamvm_term::AtomIndex>,
    ) -> Result<bool, ResidentSeatError> {
        self.residents.claim_current_thread()?;
        let Some(mut lease) = self.residents.lease_pid(pid)? else {
            return Ok(false);
        };
        let updated = lease
            .with_active_beam_state(|scope| {
                let (task, _encode_fenced, mut resident) = scope.into_parts();
                task.interp.failed_autoload = failed;
                resident.process_mut().status = ProcessStatus::Runnable;
            })
            .is_ok();
        if updated {
            lease.finish_queued(false);
        } else {
            lease.finish_parked();
        }
        Ok(updated)
    }

    /// Fold one native-only arrival prefix through its exact ProcessHeap.
    /// Every front admits the complete process word census while the Store,
    /// state, and native holder proofs remain borrowed through publication.
    #[cfg(not(feature = "beam"))]
    pub(crate) fn drain_native_selected_resident_staging(
        &mut self,
        target: &DreamPid,
        intent: ResidentStagedDrainIntent,
    ) -> ResidentStagedDrainOutcome {
        if self.gc_source_is_frozen(target) {
            let terminal = matches!(intent, ResidentStagedDrainIntent::OwnerExit)
                || self.resident_has_staged_high_priority_signal(target)
                || self
                    .with_resident(target, |process| {
                        process.has_high_priority_signal() || process.has_pending_fatal_exit()
                    })
                    .unwrap_or(false);
            if !terminal {
                return ResidentStagedDrainOutcome::Parked;
            }
            if let Ok(Some(mut lease)) = self.residents.lease_pid(target) {
                lease.body_mut().pending_gc.take();
                lease
                    .restore_origin()
                    .expect("terminal cancels the original native GC seat");
            }
        }
        if matches!(intent, ResidentStagedDrainIntent::OwnerExit) {
            // The caller retains the selected terminal or its exact retry.
            // Retire conversion before intake withdraws any source row, even
            // while that terminal's Process status remains live.
            self.with_resident_mut(target, |process| {
                process.cancel_message_queue_data_conversion_for_owner_exit();
            });
        }
        #[allow(
            clippy::large_enum_variant,
            reason = "a refused or completed arrival retains its exact terminal inline without allocating after effects"
        )]
        enum Step {
            Discarded {
                source: StagedEntry,
            },
            Published {
                retirement_incident: bool,
                signal_boundary: bool,
            },
            Terminal(ResidentStagedDrainOutcome),
        }

        let Self {
            state,
            residents,
            host_attachments,
            fibers,
            ..
        } = self;
        residents
            .claim_current_thread()
            .expect("native arrival staging remains on its Store home");
        let Some(mut lease) = residents
            .lease_pid(target)
            .expect("native arrival staging retains Store identity")
        else {
            return ResidentStagedDrainOutcome::Missing;
        };
        let kind = lease.execution_kind();
        if kind == ResidentExecutionKind::PendingSpawn {
            lease.retain_immediate_general_service();
            lease.finish_parked();
            return ResidentStagedDrainOutcome::PendingSpawn;
        }
        let directory = lease.address().directory_generation();
        let mut retirement_incident = false;
        let result = loop {
            let Some(holder) = native_selected_holder_root_authority(
                kind,
                target,
                directory,
                host_attachments,
                fibers,
            ) else {
                break ResidentStagedDrainOutcome::Parked;
            };
            let term_lease = state.term_domain_lease();
            let atom_table = state.atom_table();
            let state_roots = state.gc_root_authorities();
            let step = lease.with_native_selected_action_gc_scope(
                |process, mut heap_scope, store_roots, mut action| {
                    let Some(owner) = process.take_arrival_owner_claim() else {
                        if let Some(action) = action.take() {
                            action.complete();
                        }
                        return Step::Terminal(ResidentStagedDrainOutcome::Drained {
                            retirement_incident: false,
                        });
                    };
                    let mut drain =
                        dreamvm_process::ArrivalIngress::begin_guarded_resident_drain(owner);
                    let Some(front) = drain.claim_front() else {
                        if let Some(action) = action.take() {
                            action.complete();
                        }
                        return Step::Terminal(ResidentStagedDrainOutcome::Drained {
                            retirement_incident: false,
                        });
                    };
                    let signal_boundary = matches!(intent, ResidentStagedDrainIntent::Service)
                        && front.is_selected_introspect_request()
                        && !matches!(
                            process.status,
                            ProcessStatus::Exiting(_) | ProcessStatus::Exited
                        );
                    let prepared = process.prepare_running_resident_inbox(heap_scope.nil(), front);
                    let mut transaction = match prepared {
                        dreamvm_process::ResidentStagedFrontPreparation::Prepared(transaction) => {
                            transaction
                        }
                        dreamvm_process::ResidentStagedFrontPreparation::Discard(front) => {
                            let (source, owner) = front.discard_and_take_owner_claim();
                            process.restore_arrival_owner_claim(owner);
                            return Step::Discarded { source };
                        }
                        dreamvm_process::ResidentStagedFrontPreparation::MessageQueueDataConversionRequired(front)
                        | dreamvm_process::ResidentStagedFrontPreparation::Retry(front) => {
                            let owner = front.restore_and_take_owner_claim();
                            process.restore_arrival_owner_claim(owner);
                            return Step::Terminal(ResidentStagedDrainOutcome::Parked);
                        }
                        dreamvm_process::ResidentStagedFrontPreparation::Fatal(front) => {
                            let retired = front.seal_admission_and_retire();
                            if let Some(action) = action.take() {
                                action.complete();
                            }
                            return Step::Terminal(ResidentStagedDrainOutcome::Fatal(
                                contain_failed_resident_staged_front(target, retired, None),
                            ));
                        }
                    };
                    if transaction.requires_priority_marker_count_storage()
                        && process.try_prepare_signal_count_units().is_err()
                    {
                        let owner = transaction.restore_and_take_owner_claim();
                        process.restore_arrival_owner_claim(owner);
                        return Step::Terminal(ResidentStagedDrainOutcome::Parked);
                    }
                    let publication = transaction.take_publication();
                    match install_native_selected_resident_inbox_publication(
                        publication,
                        process,
                        &mut heap_scope,
                        term_lease,
                        atom_table,
                        state_roots,
                        store_roots,
                        holder,
                    ) {
                        Ok((postcommit, obsolete_failure)) => {
                            let (incident, marker_units) = process
                                .prepare_scheduler_resident_inbox_postcommit(postcommit)
                                .publish();
                            process.add_signal_count_units(marker_units);
                            let owner = transaction.commit_and_take_owner_claim();
                            process.restore_arrival_owner_claim(owner);
                            Step::Published {
                                retirement_incident: incident
                                    || retire_obsolete_system_task_failure(obsolete_failure)
                                        .is_err(),
                                signal_boundary,
                            }
                        }
                        Err((failure, system_task_failure)) => {
                            match recover_running_resident_inbox_front(failure) {
                                Ok(mut entry) => {
                                    if let Some(failure) = system_task_failure {
                                        entry = StagedEntry::restore_selected_system_task_request(
                                            entry, failure,
                                        );
                                    }
                                    transaction.restore_retry(entry);
                                    let owner = transaction.restore_and_take_owner_claim();
                                    process.restore_arrival_owner_claim(owner);
                                    Step::Terminal(ResidentStagedDrainOutcome::Parked)
                                }
                                Err(()) => {
                                    let retired = transaction.seal_admission_after_source_transit();
                                    if let Some(action) = action.take() {
                                        action.complete();
                                    }
                                    Step::Terminal(ResidentStagedDrainOutcome::Fatal(
                                        contain_failed_resident_staged_front(
                                            target,
                                            retired,
                                            system_task_failure,
                                        ),
                                    ))
                                }
                            }
                        }
                    }
                },
            );
            let step = match step {
                Ok(step) => step,
                Err(_) => break ResidentStagedDrainOutcome::Parked,
            };
            match step {
                Step::Discarded { source } => {
                    retirement_incident |= retire_selected_send_values(source).is_some();
                }
                Step::Published {
                    retirement_incident: incident,
                    signal_boundary,
                } => {
                    retirement_incident |= incident;
                    if signal_boundary {
                        lease.retain_immediate_general_service();
                        break ResidentStagedDrainOutcome::SignalBoundary {
                            retirement_incident,
                        };
                    }
                }
                Step::Terminal(ResidentStagedDrainOutcome::Drained { .. }) => {
                    break ResidentStagedDrainOutcome::Drained {
                        retirement_incident,
                    };
                }
                Step::Terminal(result) => break result,
            }
        };
        lease.finish_parked();
        result
    }

    /// Consume the selected arrival claim under one exact resident owner.
    ///
    /// BEAM and taskless destinations admit the complete root inventory before
    /// installing rooted messages or signal recipes. Native holders consume
    /// rootless identity entries and leave a rooted FIFO front parked until a
    /// heap-owning holder transition nominates it again.
    #[cfg(all(feature = "beam", test))]
    pub(crate) fn drain_selected_resident_staging(
        &mut self,
        target: &DreamPid,
        port_table: Option<&mut dreamvm_port::PortTable>,
    ) -> ResidentStagedDrainOutcome {
        self.drain_selected_resident_staging_with_intent(
            target,
            port_table,
            ResidentStagedDrainIntent::Service,
            None,
            None,
        )
    }

    /// Install the accepted prefix while an exact hard-load barrier retains
    /// its caller. This only publishes inbox entries; it does not apply fatal
    /// signals, service unrelated requests, or resume the saved interpreter.
    #[cfg(feature = "beam")]
    pub(crate) fn drain_retained_load_binary_control_staging(
        &mut self,
        target: &DreamPid,
        port_table: &mut dreamvm_port::PortTable,
        context: &crate::selected_tracer_event::SelectedTracerEventContext,
        scheduler_id: u32,
    ) -> ResidentStagedDrainOutcome {
        let qualified = self
            .with_resident(target, |process| {
                process
                    .rare_opt()
                    .and_then(|rare| rare.pending_purge_scan.as_ref())
                    .is_some_and(|scan| {
                        scan.is_hard
                            && scan.purpose
                                == dreamvm_process::PendingPurgePurpose::ResumeLoadBinary
                    })
            })
            .unwrap_or(false)
            || self
                .with_beam_task(target, |task| {
                    task.interp.has_retained_load_binary_signal_barrier()
                })
                .unwrap_or(false);
        if !qualified {
            return ResidentStagedDrainOutcome::Missing;
        }
        self.drain_selected_resident_staging_with_intent(
            target,
            Some(port_table),
            ResidentStagedDrainIntent::RetainedLoadBinaryControl,
            Some(context),
            Some(scheduler_id),
        )
    }

    #[cfg(feature = "beam")]
    pub(crate) fn drain_selected_resident_staging_with_intent(
        &mut self,
        target: &DreamPid,
        port_table: Option<&mut dreamvm_port::PortTable>,
        intent: ResidentStagedDrainIntent,
        context: Option<&crate::selected_tracer_event::SelectedTracerEventContext>,
        scheduler_id: Option<u32>,
    ) -> ResidentStagedDrainOutcome {
        if matches!(intent, ResidentStagedDrainIntent::OwnerExit) {
            // The caller retains the selected terminal or its exact retry.
            // Retire conversion before intake withdraws any source row, even
            // while that terminal's Process status remains live.
            self.with_resident_mut(target, |process| {
                process.cancel_message_queue_data_conversion_for_owner_exit();
            });
        }
        let intent = if self.has_required_inbox_prefix(target)
            && self.resident_has_staged_high_priority_signal(target)
        {
            // This counted accepted recipe is an unconditional direct kill,
            // excluding alias and linked exits. Keep every source in its FIFO,
            // but retire progress for a task that can no longer resume.
            if !self.cancel_required_inbox_prefix_for_kill(target) {
                return ResidentStagedDrainOutcome::Parked;
            }
            match intent {
                ResidentStagedDrainIntent::RequiredInboxPrefix => {
                    ResidentStagedDrainIntent::Service
                }
                intent => intent,
            }
        } else {
            intent
        };
        // Only the original Service may advance a required self prefix.
        // Action, Port-order and active intake leave that same claim untouched.
        if self.has_required_inbox_prefix(target)
            && !matches!(
                intent,
                ResidentStagedDrainIntent::RequiredInboxPrefix
                    | ResidentStagedDrainIntent::OwnerExit
            )
        {
            return ResidentStagedDrainOutcome::Parked;
        }
        let frozen_gc = self.gc_source_is_frozen(target);
        if frozen_gc {
            let terminal = matches!(intent, ResidentStagedDrainIntent::OwnerExit)
                || self.resident_has_staged_high_priority_signal(target)
                || self
                    .with_resident(target, |process| {
                        process.has_high_priority_signal() || process.has_pending_fatal_exit()
                    })
                    .unwrap_or(false);
            if !terminal {
                return ResidentStagedDrainOutcome::Parked;
            }
            // The staged high-priority scalar certifies a direct kill without
            // importing its prefix. Discard only marks now; the original
            // terminal owner retires the same trace after its heap loan ends.
            self.with_gc_seat_mut(target, |seat| {
                if let Some(pending) = seat.as_mut().and_then(|seat| seat[0].as_mut()) {
                    pending.cancel_source_for_terminal();
                }
            });
        }
        match self.service_selected_receive_trace(target, port_table, context, scheduler_id) {
            SelectedReceiveTraceService::None | SelectedReceiveTraceService::Completed => {}
            SelectedReceiveTraceService::Pending => return ResidentStagedDrainOutcome::Parked,
            SelectedReceiveTraceService::Fatal(fatal) => {
                return ResidentStagedDrainOutcome::Fatal(fatal);
            }
        }
        #[cfg(not(feature = "fault-inject"))]
        let may_finish_action_service = matches!(intent, ResidentStagedDrainIntent::Service)
            && !self.has_selected_receive_trace_batch(target);
        let receive_vm = self.vm_registries.clone();
        let Some(kind) = self.resident_execution_kind(target) else {
            return ResidentStagedDrainOutcome::Missing;
        };
        if kind == ResidentExecutionKind::PendingSpawn {
            self.residents
                .claim_current_thread()
                .expect("the pending child action stays on its exact Store home");
            if let Some(mut lease) = self
                .residents
                .lease_pid(target)
                .expect("a classified pending child retains Store authority")
            {
                lease.retain_immediate_general_service();
                lease
                    .restore_origin()
                    .expect("one pending child retains its exact parked origin");
            }
            return ResidentStagedDrainOutcome::PendingSpawn;
        }

        // An admitted introspection request keeps its original arrival cutoff
        // through result-build or publication refusal. Its Service must finish
        // the reply before a captured cohort installs an ordinary suffix.
        // Terminal owner intake and the existing direct-kill precedence remain.
        if matches!(
            intent,
            ResidentStagedDrainIntent::Service | ResidentStagedDrainIntent::RequiredInboxPrefix
        ) && self
            .with_resident(target, |process| !process.pending_introspect_is_empty())
            .unwrap_or(false)
            && !self.resident_has_staged_high_priority_signal(target)
        {
            if !self.resident_has_pending_service(target) {
                self.nominate_pending_resident_service(target, 0, dreamvm_timer::now_ms())
                    .expect("an admitted introspection retains its original Service");
            }
            return ResidentStagedDrainOutcome::SignalBoundary {
                retirement_incident: false,
            };
        }

        // The original Service, rather than arrival intake, owns accepted
        // signals. In particular, an alias must convert under the trace state
        // before a later TraceChange, even when RECEIVE is currently disabled.
        // Keep the established terminal/system-task intake exceptions; their
        // actual staged prefix must remain eligible behind a retained holder.
        let encode_fenced = self.resident_encode_fenced(target) == Some(true);
        if matches!(intent, ResidentStagedDrainIntent::Service)
            && self
                .with_resident(target, |process| {
                    (if encode_fenced {
                        process.has_pending_control_signals()
                    } else {
                        process.has_pending_signals()
                    }) && !matches!(
                        process.status,
                        ProcessStatus::Exiting(_) | ProcessStatus::Exited
                    )
                })
                .unwrap_or(false)
            && !self.resident_has_staged_high_priority_signal(target)
            && !self.resident_has_staged_system_task_work(target)
        {
            self.nominate_pending_resident_service(target, 0, dreamvm_timer::now_ms())
                .expect("an accepted signal retains its original resident service seat");
            return ResidentStagedDrainOutcome::SignalBoundary {
                retirement_incident: false,
            };
        }

        // One scalar relationship and its following bounded message may enter
        // together. Both stay ordered in Inbox for the original signal fold.
        let scalar_pair_allowed = matches!(intent, ResidentStagedDrainIntent::Service)
            && self
                .residents
                .ordinary_beam_signal_wakeup(target, true)
                .ok()
                .flatten()
                .is_some();
        loop {
            let action_owned = self
                .residents
                .resident_has_pending_action(target)
                .unwrap_or(false);
            #[cfg(not(feature = "fault-inject"))]
            let mut completed_action_service = None;
            let transaction = match kind {
                ResidentExecutionKind::Beam | ResidentExecutionKind::Taskless => {
                    let Ok((state, residents, absence)) = self.split_resident_gc_owner(target)
                    else {
                        return ResidentStagedDrainOutcome::Parked;
                    };
                    let Some(mut lease) = residents
                        .lease_pid(target)
                        .expect("a classified staged destination retains Store authority")
                    else {
                        return ResidentStagedDrainOutcome::Missing;
                    };
                    let atom_table = state.atom_table();
                    let term_lease = state.term_domain_lease();
                    let mut scalar_pair_deferred = false;
                    let mut paired_retirement_incident = false;
                    let transaction = match kind {
                    ResidentExecutionKind::Beam => lease
                        .with_active_beam(|scope| {
                            let (task, mut heap_scope, mut store_roots, mut resident) =
                                scope.into_parts();
                            let required_prefix = matches!(
                                intent,
                                ResidentStagedDrainIntent::RequiredInboxPrefix
                            );
                            let required_prefix_complete = required_prefix && {
                                assert!(resident.has_required_inbox_prefix(),
                                    "required self intake retains its original resident obligation");
                                // No permitted fold precedes this original validation.
                                // A later turn keeps the same fixed count.
                                if resident.self_signal_prefix_requested() {
                                    task.interp.validate_receive_candidate_before_self_signal_drain(
                                        &resident.process().inbox,
                                    ).expect("required self service begins at the original receive seat");
                                    resident.begin_requested_self_signal_prefix();
                                }
                                resident.required_inbox_prefix_frontier_reached()
                            };
                            if required_prefix_complete {
                                if let Some(owner) = resident.process_mut().take_arrival_owner_claim() {
                                    let mut suffix =
                                        dreamvm_process::ArrivalIngress::begin_guarded_resident_drain(
                                            owner,
                                        );
                                    let retained = suffix
                                        .claim_front()
                                        .map(|front| front.restore_and_take_owner_claim());
                                    if let Some(owner) = retained {
                                        resident.process_mut().restore_arrival_owner_claim(owner);
                                    } else if resident.has_current_pending_action() {
                                        // The required prefix excludes this suffix. Its guarded
                                        // empty probe only retires an Action when no later source
                                        // remains to wake the resident.
                                        resident.complete_current_pending_action();
                                    }
                                } else if resident.has_current_pending_action() {
                                    resident.complete_current_pending_action();
                                }
                                return ResidentStagedDrainTransaction::Drained {
                                    retirement_incident: false,
                                };
                            }
                            if required_prefix
                                && resident.required_inbox_prefix_folds_signals()
                                && resident.process().inbox.has_private_receive_signal()
                            {
                                return ResidentStagedDrainTransaction::SignalBoundary { retirement_incident: false };
                            }
                            let Some(owner) = resident.process_mut().take_arrival_owner_claim() else {
                                assert!(
                                    !required_prefix || required_prefix_complete,
                                    "an unfinished required prefix retains the same arrival claim");
                                if resident.has_current_pending_action() {
                                    resident.complete_current_pending_action();
                                }
                                return ResidentStagedDrainTransaction::Drained {
                                    retirement_incident: false,
                                };
                            };
                            if resident.process().has_selected_receive_trace_holder() {
                                resident.process_mut().restore_arrival_owner_claim(owner);
                                return ResidentStagedDrainTransaction::Parked;
                            }
                            let mut drain = dreamvm_process::ArrivalIngress::begin_guarded_resident_drain(owner);
                            let mut retirement_incident = false;
                            loop {
                                if matches!(intent, ResidentStagedDrainIntent::RequiredInboxPrefix)
                                    && resident.required_inbox_prefix_frontier_reached()
                                {
                                    let mut suffix =
                                        dreamvm_process::ArrivalIngress::begin_guarded_resident_drain(
                                            drain.into_owner_claim(),
                                        );
                                    let retained = suffix
                                        .claim_front()
                                        .map(|front| front.restore_and_take_owner_claim());
                                    if let Some(owner) = retained {
                                        resident.process_mut().restore_arrival_owner_claim(owner);
                                    } else if resident.has_current_pending_action() {
                                        // Do not consume beyond the captured prefix. The
                                        // guarded empty probe retires only an exhausted Action.
                                        resident.complete_current_pending_action();
                                    }
                                    break ResidentStagedDrainTransaction::Drained { retirement_incident };
                                }
                                let append = resident.process().inbox.receive_append_positions();
                                let Some(front) = drain.claim_front() else {
                                    assert!(!matches!(intent, ResidentStagedDrainIntent::RequiredInboxPrefix),
                                        "a positive required prefix cannot become empty before commit");
                                    if resident.has_current_pending_action() {
                                        resident.complete_current_pending_action();
                                    }
                                    break ResidentStagedDrainTransaction::Drained {
                                        retirement_incident,
                                    };
                                };
                                if scalar_pair_deferred && !front.is_plain_portable_small_message() {
                                    #[cfg(feature = "test-observability")]
                                    crate::effect_counters::record_scalar_pair_boundary(front.is_scalar_relationship());
                                    resident.process_mut().restore_arrival_owner_claim(front.restore_and_take_owner_claim());
                                    break ResidentStagedDrainTransaction::SignalBoundary { retirement_incident };
                                }
                                let defer_scalar = scalar_pair_allowed
                                    && !scalar_pair_deferred
                                    && front.is_scalar_relationship()
                                    && !resident.process().has_pending_signals()
                                    && resident.process().flags.effective_trace_flags()
                                        & dreamvm_trace::flags::TRACE_RECEIVE == 0;
                                let routes = match prepare_selected_receive_trace_routes_for_drain(
                                    intent,
                                    receive_vm.as_deref(),
                                    resident.process_mut(),
                                ) {
                                    Ok(routes) => routes,
                                    Err(()) => {
                                        let owner = front.restore_and_take_owner_claim();
                                        resident.process_mut().restore_arrival_owner_claim(owner);
                                        break ResidentStagedDrainTransaction::Parked;
                                    }
                                };
                                let signal_boundary = matches!(intent, ResidentStagedDrainIntent::Service | ResidentStagedDrainIntent::RequiredInboxPrefix)
                                    && (!matches!(intent, ResidentStagedDrainIntent::RequiredInboxPrefix)
                                        || resident.required_inbox_prefix_folds_signals())
                                    && front
                                    .is_signal()
                                    && !defer_scalar
                                    && !matches!(
                                        resident.process().status,
                                        ProcessStatus::Exiting(_) | ProcessStatus::Exited
                                    );
                                #[cfg(not(feature = "fault-inject"))]
                                if scalar_pair_allowed && front.is_scalar_relationship() && routes.is_empty() {
                                    let publication = match resident.process_mut().prepare_running_rootless_resident_inbox(front) {
                                        dreamvm_process::ResidentRootlessStagedFrontPreparation::Prepared(publication) => publication,
                                        dreamvm_process::ResidentRootlessStagedFrontPreparation::Rooted(front)
                                        | dreamvm_process::ResidentRootlessStagedFrontPreparation::Retry(front) => {
                                            resident.process_mut().restore_arrival_owner_claim(front.restore_and_take_owner_claim());
                                            break ResidentStagedDrainTransaction::Parked;
                                        }
                                        dreamvm_process::ResidentRootlessStagedFrontPreparation::Discard(front) => {
                                            let (source, owner) = front.discard_and_take_owner_claim();
                                            resident.process_mut().restore_arrival_owner_claim(owner);
                                            break ResidentStagedDrainTransaction::Discarded { source };
                                        }
                                        dreamvm_process::ResidentRootlessStagedFrontPreparation::Fatal(front) => {
                                            let retired = front.seal_admission_and_retire();
                                            if resident.has_current_pending_action() { resident.complete_current_pending_action(); }
                                            break ResidentStagedDrainTransaction::Fatal(contain_failed_resident_staged_front(target, retired, None));
                                        }
                                    };
                                    #[cfg(feature = "test-observability")]
                                    if resident.has_current_pending_action() && take_test_selected_resident_action_install_retry() {
                                        drop(publication);
                                        resident.process_mut().restore_arrival_owner_claim(drain.into_owner_claim());
                                        break ResidentStagedDrainTransaction::Parked;
                                    }
                                    let incident = match resident.process_mut().publish_running_rootless_resident_inbox(publication) {
                                        Ok(incident) => incident,
                                        Err(publication) => {
                                            let retired = publication.seal_admission_and_retire();
                                            if resident.has_current_pending_action() { resident.complete_current_pending_action(); }
                                            break ResidentStagedDrainTransaction::Fatal(contain_failed_resident_staged_front(target, retired, None));
                                        }
                                    };
                                    retirement_incident |= incident;
                                    paired_retirement_incident = retirement_incident;
                                    #[cfg(feature = "test-observability")]
                                    crate::effect_counters::record_rootless_signal_publication();
                                    if signal_boundary {
                                        break finish_ordinary_staged_signal_boundary(&mut resident, drain.into_owner_claim(), retirement_incident);
                                    }
                                    scalar_pair_deferred |= defer_scalar;
                                    continue;
                                }
                                let front = if heap_scope.is_encode_fenced() && !front.is_rootless_identity() {
                                    let front = match resident.process_mut().admit_fenced_staged_signal_fold(front) {
                                        Ok(()) => {
                                            if matches!(intent, ResidentStagedDrainIntent::RequiredInboxPrefix) {
                                                resident.commit_required_inbox_prefix_front(append);
                                            }
                                            break ResidentStagedDrainTransaction::SignalBoundary { retirement_incident };
                                        },
                                        Err(front) => front,
                                    };
                                    let front = match resident.process_mut().admit_fenced_staged_system_task(front) {
                                        Ok(obsolete_failure) => {
                                            if matches!(intent, ResidentStagedDrainIntent::RequiredInboxPrefix) {
                                                resident.commit_required_inbox_prefix_front(append);
                                            }
                                            break ResidentStagedDrainTransaction::OwnedSystemTaskAccepted { obsolete_failure };
                                        },
                                        Err(front) => front,
                                    };
                                    match resident.process_mut().admit_fenced_staged_message(front, routes) {
                                        Ok(()) => {
                                            if matches!(intent, ResidentStagedDrainIntent::RequiredInboxPrefix) {
                                                resident.commit_required_inbox_prefix_front(append);
                                                // Fenced publication returns the exact claim to Process.
                                                break ResidentStagedDrainTransaction::Drained { retirement_incident };
                                            }
                                            continue;
                                        },
                                        Err(front) => {
                                            resident.process_mut().restore_arrival_owner_claim(front.restore_and_take_owner_claim());
                                            break ResidentStagedDrainTransaction::Parked;
                                        }
                                    }
                                } else { front };
                                let preparation = resident
                                    .process_mut()
                                    .prepare_running_resident_inbox(heap_scope.nil(), front);
                                let mut transaction = match preparation {
                                    dreamvm_process::ResidentStagedFrontPreparation::Prepared(
                                        transaction,
                                    ) => transaction,
                                    dreamvm_process::ResidentStagedFrontPreparation::MessageQueueDataConversionRequired(front) => {
                                        let owner = front.restore_and_take_owner_claim();
                                        resident.process_mut().restore_arrival_owner_claim(owner);
                                        break ResidentStagedDrainTransaction::MessageQueueDataConversionRequired;
                                    }
                                    dreamvm_process::ResidentStagedFrontPreparation::Discard(front) => {
                                        let (source, owner) = front.discard_and_take_owner_claim();
                                        resident.process_mut().restore_arrival_owner_claim(owner);
                                        if matches!(intent, ResidentStagedDrainIntent::RequiredInboxPrefix) {
                                            resident.commit_required_inbox_prefix_front(append);
                                        }
                                        break ResidentStagedDrainTransaction::Discarded { source };
                                    }
                                    dreamvm_process::ResidentStagedFrontPreparation::Retry(
                                        front,
                                    ) => {
                                        let owner = front.restore_and_take_owner_claim();
                                        resident.process_mut().restore_arrival_owner_claim(owner);
                                        break ResidentStagedDrainTransaction::Parked;
                                    }
                                    dreamvm_process::ResidentStagedFrontPreparation::Fatal(
                                        front,
                                    ) => {
                                        let retired = front.seal_admission_and_retire();
                                        if resident.has_current_pending_action() {
                                            resident.complete_current_pending_action();
                                        }
                                        break ResidentStagedDrainTransaction::Fatal(
                                            contain_failed_resident_staged_front(target, retired, None),
                                        );
                                    }
                                };
                                #[cfg(feature = "test-observability")]
                                if resident.has_current_pending_action()
                                    && take_test_selected_resident_action_install_retry()
                                {
                                    let owner = transaction.restore_and_take_owner_claim();
                                    resident.process_mut().restore_arrival_owner_claim(owner);
                                    break ResidentStagedDrainTransaction::Parked;
                                }
                                if transaction.requires_priority_marker_count_storage()
                                    && resident
                                        .process_mut()
                                        .try_prepare_signal_count_units()
                                        .is_err()
                                {
                                    let owner = transaction.restore_and_take_owner_claim();
                                    resident.process_mut().restore_arrival_owner_claim(owner);
                                    break ResidentStagedDrainTransaction::Parked;
                                }
                                if scalar_pair_deferred && transaction.requires_priority_marker_count_storage() {
                                    resident.process_mut().restore_arrival_owner_claim(transaction.restore_and_take_owner_claim());
                                    break ResidentStagedDrainTransaction::SignalBoundary { retirement_incident };
                                }
                                let publication = transaction.take_publication();
                                let incoming_message_allocation =
                                    publication.message_data_mode().and_then(|mode| heap_scope.incoming_message_allocation(!mode.is_off_heap(), task.interp.stack_words));
                                let (x_extent, y_extent) =
                                    task.interp.suspended_execution_root_extents();
                                let authorities = BeamResidentRootAuthorities {
                                    state: state.gc_root_authorities(),
                                    store: store_roots.reborrow(),
                                };
                                let mut task_roots = task.split_gc_roots();
                                let scope = RootScope::split_running(
                                    resident.process_mut(),
                                    &mut task_roots,
                                    TaskNativeOwnerAuthority {
                                        absence: absence.reborrow(),
                                    },
                                    x_extent,
                                    y_extent,
                                    authorities,
                                );
                                let inventory = RunningInboxRootInventory::new(scope);
                                match install_running_resident_inbox_publication(
                                    publication,
                                    &mut heap_scope,
                                    term_lease,
                                    incoming_message_allocation,
                                    atom_table,
                                    inventory,
                                ) {
                                    Ok(installed) => {
                                        let (postcommit, obsolete_failure) =
                                            installed.into_postcommit_parts();
                                        let receive_trace =
                                            selected_receive_trace_after_install(&postcommit, routes);
                                        let (incident, marker_units) = resident
                                            .process_mut()
                                            .prepare_scheduler_resident_inbox_postcommit(postcommit)
                                            .publish();
                                        resident.process_mut().add_signal_count_units(marker_units);
                                        retirement_incident |= incident;
                                        retirement_incident |= retire_obsolete_system_task_failure(
                                            obsolete_failure,
                                        )
                                        .is_err();
                                        paired_retirement_incident = retirement_incident;
                                        if let Some(receive_trace) = receive_trace {
                                            resident.process_mut().install_selected_receive_trace_holder(receive_trace);
                                            let owner = transaction.commit_and_take_owner_claim();
                                            if matches!(intent, ResidentStagedDrainIntent::RequiredInboxPrefix) {
                                                resident.commit_required_inbox_prefix_front(append);
                                            }
                                            resident.process_mut().restore_arrival_owner_claim(owner);
                                            break ResidentStagedDrainTransaction::Parked;
                                        }
                                        if signal_boundary || scalar_pair_deferred {
                                            let owner = transaction.commit_and_take_owner_claim();
                                            if matches!(intent, ResidentStagedDrainIntent::RequiredInboxPrefix) {
                                                resident.commit_required_inbox_prefix_front(append);
                                                resident.process_mut().restore_arrival_owner_claim(owner);
                                                break ResidentStagedDrainTransaction::SignalBoundary { retirement_incident };
                                            }
                                            break finish_ordinary_staged_signal_boundary(&mut resident, owner, retirement_incident);
                                        }
                                        transaction.commit();
                                        scalar_pair_deferred |= defer_scalar;
                                        if matches!(intent, ResidentStagedDrainIntent::RequiredInboxPrefix) {
                                            resident.commit_required_inbox_prefix_front(append);
                                        }
                                    }
                                    Err((failure, system_task_failure)) => {
                                        match recover_running_resident_inbox_front(failure) {
                                            Ok(mut entry) => {
                                                if let Some(failure) = system_task_failure {
                                                    entry = StagedEntry::restore_selected_system_task_request(
                                                        entry, failure,
                                                    );
                                                }
                                                transaction.restore_retry(entry);
                                                let owner = transaction.restore_and_take_owner_claim();
                                                resident.process_mut().restore_arrival_owner_claim(owner);
                                                break ResidentStagedDrainTransaction::Parked;
                                            }
                                            Err(()) => {
                                                let retired = transaction
                                                    .seal_admission_after_source_transit();
                                                if resident.has_current_pending_action() {
                                                    resident.complete_current_pending_action();
                                                }
                                                break ResidentStagedDrainTransaction::Fatal(
                                                    contain_failed_resident_staged_front(
                                                        target, retired,
                                                        system_task_failure,
                                                    ),
                                                );
                                            }
                                        }
                                    }
                                }
                            }
                        })
                        .expect("the classified BEAM resident keeps its execution"),
                    ResidentExecutionKind::Taskless => {
                        let mut retirement_incident = false;
                        loop {
                            let run = |process: &mut dreamvm_process::Process,
                                       mut heap_scope: dreamvm_gc::ProcessTermScope<'_>,
                                       store_roots: crate::resident_store::TasklessResidentStoreRootAuthority<'_>,
                                       action: Option<crate::resident_store::CurrentPendingResidentAction<'_>>| {
                                    let mut action = action;
                                    let Some(owner) = process.take_arrival_owner_claim() else {
                                        if let Some(action) = action.take() {
                                            action.complete();
                                        }
                                        return ResidentRootedStagedDrainStep::Terminal(
                                            ResidentStagedDrainTransaction::Drained {
                                                retirement_incident: false,
                                            },
                                        );
                                    };
                                    if process.has_selected_receive_trace_holder() {
                                        process.restore_arrival_owner_claim(owner);
                                        return ResidentRootedStagedDrainStep::Terminal(
                                            ResidentStagedDrainTransaction::Parked,
                                        );
                                    }
                                    let mut drain = dreamvm_process::ArrivalIngress::begin_guarded_resident_drain(owner);
                                    let Some(front) = drain.claim_front() else {
                                        if let Some(action) = action.take() {
                                            action.complete();
                                        }
                                        return ResidentRootedStagedDrainStep::Terminal(
                                            ResidentStagedDrainTransaction::Drained {
                                                retirement_incident: false,
                                            },
                                        );
                                    };
                                    let routes = match prepare_selected_receive_trace_routes_for_drain(
                                    intent,
                                        receive_vm.as_deref(),
                                        process,
                                    ) {
                                        Ok(routes) => routes,
                                        Err(()) => {
                                            let owner = front.restore_and_take_owner_claim();
                                            process.restore_arrival_owner_claim(owner);
                                            return ResidentRootedStagedDrainStep::Terminal(
                                                ResidentStagedDrainTransaction::Parked,
                                            );
                                        }
                                    };
                                    let signal_boundary = matches!(intent, ResidentStagedDrainIntent::Service | ResidentStagedDrainIntent::RequiredInboxPrefix)
                                    && front
                                        .is_signal()
                                        && !matches!(
                                            process.status,
                                            ProcessStatus::Exiting(_) | ProcessStatus::Exited
                                        );
                                    let prepared_front = process
                                        .prepare_running_resident_inbox(heap_scope.nil(), front);
                                    let mut transaction = match prepared_front {
                                        dreamvm_process::ResidentStagedFrontPreparation::Prepared(
                                            transaction,
                                        ) => transaction,
                                        dreamvm_process::ResidentStagedFrontPreparation::MessageQueueDataConversionRequired(front) => {
                                            let owner = front.restore_and_take_owner_claim();
                                            process.restore_arrival_owner_claim(owner);
                                            return ResidentRootedStagedDrainStep::Terminal(
                                                ResidentStagedDrainTransaction::MessageQueueDataConversionRequired,
                                            );
                                        }
                                        dreamvm_process::ResidentStagedFrontPreparation::Discard(front) => {
                                            let (source, owner) = front.discard_and_take_owner_claim();
                                            process.restore_arrival_owner_claim(owner);
                                            return ResidentRootedStagedDrainStep::Terminal(
                                                ResidentStagedDrainTransaction::Discarded { source });
                                        }
                                        dreamvm_process::ResidentStagedFrontPreparation::Retry(
                                            front,
                                        ) => {
                                            let owner = front.restore_and_take_owner_claim();
                                            process.restore_arrival_owner_claim(owner);
                                            return ResidentRootedStagedDrainStep::Terminal(
                                                ResidentStagedDrainTransaction::Parked,
                                            );
                                        }
                                        dreamvm_process::ResidentStagedFrontPreparation::Fatal(
                                            front,
                                        ) => {
                                            let retired = front.seal_admission_and_retire();
                                            if let Some(action) = action.take() {
                                                action.complete();
                                            }
                                            return ResidentRootedStagedDrainStep::Terminal(
                                                ResidentStagedDrainTransaction::Fatal(
                                                    contain_failed_resident_staged_front(
                                                        target, retired, None,
                                                    ),
                                                ),
                                            );
                                        }
                                    };
                                    #[cfg(feature = "test-observability")]
                                    if action.is_some()
                                        && take_test_selected_resident_action_install_retry()
                                    {
                                        let owner = transaction.restore_and_take_owner_claim();
                                        process.restore_arrival_owner_claim(owner);
                                        return ResidentRootedStagedDrainStep::Terminal(
                                            ResidentStagedDrainTransaction::Parked,
                                        );
                                    }
                                    if transaction.requires_priority_marker_count_storage()
                                        && process.try_prepare_signal_count_units().is_err()
                                    {
                                        let owner = transaction.restore_and_take_owner_claim();
                                        process.restore_arrival_owner_claim(owner);
                                        return ResidentRootedStagedDrainStep::Terminal(
                                            ResidentStagedDrainTransaction::Parked,
                                        );
                                    }
                                    let publication = transaction.take_publication();
                                    let incoming_message_allocation =
                                        publication.message_data_mode().and_then(|mode| heap_scope.incoming_message_allocation(!mode.is_off_heap(), 0));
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
                                    let installed = install_running_resident_inbox_publication(
                                        publication,
                                        &mut heap_scope,
                                        term_lease,
                                        incoming_message_allocation,
                                        atom_table,
                                        inventory,
                                    )
                                    .map(InstalledRunningResidentInboxPublication::into_postcommit_parts);
                                    match installed {
                                        Ok((postcommit, obsolete_failure)) => {
                                            let receive_trace =
                                                selected_receive_trace_after_install(&postcommit, routes);
                                            let (incident, marker_units) = process
                                                .prepare_scheduler_resident_inbox_postcommit(
                                                    postcommit,
                                                )
                                                .publish();
                                            process.add_signal_count_units(marker_units);
                                            let owner = transaction.commit_and_take_owner_claim();
                                            process.restore_arrival_owner_claim(owner);
                                            let retirement_incident = incident
                                                || retire_obsolete_system_task_failure(
                                                    obsolete_failure,
                                                )
                                                .is_err();
                                            if let Some(receive_trace) = receive_trace {
                                                process.install_selected_receive_trace_holder(receive_trace);
                                                return ResidentRootedStagedDrainStep::Terminal(
                                                    ResidentStagedDrainTransaction::Parked,
                                                );
                                            }
                                            ResidentRootedStagedDrainStep::Published {
                                                retirement_incident,
                                                signal_boundary,
                                            }
                                        }
                                        Err((failure, system_task_failure)) => {
                                            match recover_running_resident_inbox_front(failure) {
                                                Ok(mut entry) => {
                                                    if let Some(failure) = system_task_failure {
                                                        entry = StagedEntry::restore_selected_system_task_request(
                                                            entry, failure,
                                                        );
                                                    }
                                                    transaction.restore_retry(entry);
                                                    let owner = transaction.restore_and_take_owner_claim();
                                                    process.restore_arrival_owner_claim(owner);
                                                    ResidentRootedStagedDrainStep::Terminal(
                                                        ResidentStagedDrainTransaction::Parked,
                                                    )
                                                }
                                                Err(()) => {
                                                    let retired = transaction
                                                        .seal_admission_after_source_transit();
                                                    if let Some(action) = action.take() {
                                                        action.complete();
                                                    }
                                                    ResidentRootedStagedDrainStep::Terminal(
                                                        ResidentStagedDrainTransaction::Fatal(
                                                            contain_failed_resident_staged_front(
                                                                target, retired,
                                                                system_task_failure,
                                                            ),
                                                        ),
                                                    )
                                                }
                                            }
                                        }
                                    }
                                };
                            let step = if matches!(intent, ResidentStagedDrainIntent::OwnerExit) {
                                lease.with_taskless_owner_exit_action_gc_scope(run)
                            } else {
                                lease.with_taskless_action_gc_scope(run)
                            }
                                .unwrap_or_else(|block| match block {
                                    crate::resident_store::ResidentRootAuthorityBlock::LiteralRelease =>
                                        ResidentRootedStagedDrainStep::Terminal(ResidentStagedDrainTransaction::Parked),
                                    other => panic!("the classified taskless resident keeps its execution: {other:?}"),
                                });
                            match step {
                                ResidentRootedStagedDrainStep::Published {
                                    retirement_incident: step_incident,
                                    signal_boundary,
                                } => {
                                    retirement_incident |= step_incident;
                                    if signal_boundary {
                                        break ResidentStagedDrainTransaction::SignalBoundary {
                                            retirement_incident,
                                        };
                                    }
                                }
                                ResidentRootedStagedDrainStep::Terminal(
                                    ResidentStagedDrainTransaction::Drained { .. },
                                ) => {
                                    break ResidentStagedDrainTransaction::Drained {
                                        retirement_incident,
                                    };
                                }
                                ResidentRootedStagedDrainStep::Terminal(terminal) => {
                                    break terminal;
                                }
                            }
                        }
                    }
                    ResidentExecutionKind::Fiber
                    | ResidentExecutionKind::RustHost
                    | ResidentExecutionKind::PendingSpawn => unreachable!(),
                };
                    let transaction = if scalar_pair_deferred
                        && matches!(transaction,
                        ResidentStagedDrainTransaction::Parked
                        | ResidentStagedDrainTransaction::MessageQueueDataConversionRequired)
                    {
                        // The following source is restored, but the already accepted
                        // scalar must settle before retrying that source's admission.
                        ResidentStagedDrainTransaction::SignalBoundary {
                            retirement_incident: paired_retirement_incident,
                        }
                    } else {
                        transaction
                    };
                    #[cfg(not(feature = "fault-inject"))]
                    if may_finish_action_service
                        && action_owned
                        && kind == ResidentExecutionKind::Beam
                        && lease.can_start_action_signal_service()
                        && matches!(
                            transaction,
                            ResidentStagedDrainTransaction::SignalBoundary {
                                retirement_incident: false
                            }
                        )
                    {
                        // Mint the same General Service which the Action's
                        // disposition otherwise publishes. An older Service
                        // keeps its FIFO position and its existing consumer.
                        lease.retain_immediate_general_service();
                        let mut progress = false;
                        if let Some((charge, runnable)) = lease
                            .try_complete_ordinary_beam_signal_service(state, target, &mut progress)
                        {
                            lease.clear_pending_service();
                            lease
                                .finish_ordinary_signal_service_membership(runnable)
                                .expect("completed Action service retains its original membership");
                            completed_action_service = Some(charge);
                            ResidentStagedDrainTransaction::Drained {
                                retirement_incident: false,
                            }
                        } else {
                            finish_selected_staged_action_lease(
                                lease,
                                kind,
                                &transaction,
                                action_owned,
                            )
                            .expect("a refused Action service retains its original continuation");
                            transaction
                        }
                    } else {
                        finish_selected_staged_action_lease(
                            lease,
                            kind,
                            &transaction,
                            action_owned,
                        )
                        .expect("one staged action consumes its exact lease disposition");
                        transaction
                    }
                    #[cfg(feature = "fault-inject")]
                    {
                        finish_selected_staged_action_lease(
                            lease,
                            kind,
                            &transaction,
                            action_owned,
                        )
                        .expect("one staged action consumes its exact lease disposition");
                        transaction
                    }
                }
                ResidentExecutionKind::RustHost => {
                    let owner_exit = matches!(intent, ResidentStagedDrainIntent::OwnerExit);
                    let identity = if owner_exit {
                        self.residents
                            .observe(target)
                            .ok()
                            .flatten()
                            .and_then(|observation| {
                                let directory = observation.directory_generation();
                                self.host_attachments
                                    .owner_exit_identity(target, directory)
                                    .map(|key| (directory, key))
                            })
                    } else {
                        self.host_attachments.active_identity(target)
                    };
                    let Some((directory, key)) = identity else {
                        return ResidentStagedDrainOutcome::Parked;
                    };
                    let Ok((state, residents, native_owner)) = self
                        .split_rust_host_gc_owner_for_source(
                            target,
                            directory,
                            RustHostEffectPurpose::Live,
                            None,
                            owner_exit.then_some(key),
                        )
                    else {
                        return ResidentStagedDrainOutcome::Parked;
                    };
                    let Some(mut lease) = residents
                        .lease_pid(target)
                        .expect("an active RustHost Action retains Store authority")
                    else {
                        return ResidentStagedDrainOutcome::Missing;
                    };
                    let atom_table = state.atom_table();
                    let term_lease = state.term_domain_lease();
                    let mut retirement_incident = false;
                    let transaction = loop {
                        let step = lease
                            .with_rust_host_action_gc_scope(
                                key,
                                |process, mut heap_scope, mut store_roots, action| {
                                    let mut action = action;
                                    let Some(owner) = process.take_arrival_owner_claim() else {
                                        if let Some(action) = action.take() {
                                            action.complete();
                                        }
                                        return ResidentRootedStagedDrainStep::Terminal(
                                            ResidentStagedDrainTransaction::Drained {
                                                retirement_incident: false,
                                            },
                                        );
                                    };
                                    if process.has_selected_receive_trace_holder() {
                                        process.restore_arrival_owner_claim(owner);
                                        return ResidentRootedStagedDrainStep::Terminal(
                                            ResidentStagedDrainTransaction::Parked,
                                        );
                                    }
                                    let mut drain =
                                        dreamvm_process::ArrivalIngress::begin_guarded_resident_drain(
                                            owner,
                                        );
                                    let Some(front) = drain.claim_front() else {
                                        if let Some(action) = action.take() {
                                            action.complete();
                                        }
                                        return ResidentRootedStagedDrainStep::Terminal(
                                            ResidentStagedDrainTransaction::Drained {
                                                retirement_incident: false,
                                            },
                                        );
                                    };
                                    let signal_boundary = matches!(intent, ResidentStagedDrainIntent::Service | ResidentStagedDrainIntent::RequiredInboxPrefix)
                                        && front.is_signal()
                                        && !matches!(process.status, ProcessStatus::Exiting(_) | ProcessStatus::Exited);
                                    let front = match front
                                        .retire_selected_system_task_request_and_take_owner()
                                    {
                                        Ok((retired, owner)) => {
                                            process.restore_arrival_owner_claim(owner);
                                            return ResidentRootedStagedDrainStep::Terminal(
                                                ResidentStagedDrainTransaction::NativeSystemTaskRejected {
                                                    retired,
                                                },
                                            );
                                        }
                                        Err(front) => front,
                                    };
                                    let routes = match prepare_selected_receive_trace_routes_for_drain(
                                    intent,
                                        receive_vm.as_deref(),
                                        process,
                                    ) {
                                        Ok(routes) => routes,
                                        Err(()) => {
                                            let owner = front.restore_and_take_owner_claim();
                                            process.restore_arrival_owner_claim(owner);
                                            return ResidentRootedStagedDrainStep::Terminal(
                                                ResidentStagedDrainTransaction::Parked,
                                            );
                                        }
                                    };
                                    let prepared_front = process
                                        .prepare_running_resident_inbox(heap_scope.nil(), front);
                                    let mut transaction = match prepared_front {
                                        dreamvm_process::ResidentStagedFrontPreparation::Prepared(
                                            transaction,
                                        ) => transaction,
                                        dreamvm_process::ResidentStagedFrontPreparation::MessageQueueDataConversionRequired(front) => {
                                            let owner = front.restore_and_take_owner_claim();
                                            process.restore_arrival_owner_claim(owner);
                                            return ResidentRootedStagedDrainStep::Terminal(
                                                ResidentStagedDrainTransaction::MessageQueueDataConversionRequired,
                                            );
                                        }
                                        dreamvm_process::ResidentStagedFrontPreparation::Discard(front) => {
                                            let (source, owner) = front.discard_and_take_owner_claim();
                                            process.restore_arrival_owner_claim(owner);
                                            return ResidentRootedStagedDrainStep::Terminal(
                                                ResidentStagedDrainTransaction::Discarded { source });
                                        }
                                        dreamvm_process::ResidentStagedFrontPreparation::Retry(
                                            front,
                                        ) => {
                                            let owner = front.restore_and_take_owner_claim();
                                            process.restore_arrival_owner_claim(owner);
                                            return ResidentRootedStagedDrainStep::Terminal(
                                                ResidentStagedDrainTransaction::Parked,
                                            );
                                        }
                                        dreamvm_process::ResidentStagedFrontPreparation::Fatal(
                                            front,
                                        ) => {
                                            let retired = front.seal_admission_and_retire();
                                            if let Some(action) = action.take() {
                                                action.complete();
                                            }
                                            return ResidentRootedStagedDrainStep::Terminal(
                                                ResidentStagedDrainTransaction::Fatal(
                                                    contain_failed_resident_staged_front(
                                                        target, retired, None,
                                                    ),
                                                ),
                                            );
                                        }
                                    };
                                    #[cfg(feature = "test-observability")]
                                    if action.is_some()
                                        && take_test_selected_resident_action_install_retry()
                                    {
                                        let owner = transaction.restore_and_take_owner_claim();
                                        process.restore_arrival_owner_claim(owner);
                                        return ResidentRootedStagedDrainStep::Terminal(
                                            ResidentStagedDrainTransaction::Parked,
                                        );
                                    }
                                    if transaction.requires_priority_marker_count_storage()
                                        && process.try_prepare_signal_count_units().is_err()
                                    {
                                        let owner = transaction.restore_and_take_owner_claim();
                                        process.restore_arrival_owner_claim(owner);
                                        return ResidentRootedStagedDrainStep::Terminal(
                                            ResidentStagedDrainTransaction::Parked,
                                        );
                                    }
                                    let publication = transaction.take_publication();
                                    let incoming_message_allocation =
                                        publication.message_data_mode().and_then(|mode| heap_scope.incoming_message_allocation(!mode.is_off_heap(), 0));
                                    let plan = RootCountPlan::rust_host(process);
                                    let authorities = RustHostResidentRootAuthorities {
                                        state: state.gc_root_authorities(),
                                        store: store_roots.reborrow(),
                                    };
                                    let scope = RootScope::split_rust_host(
                                        process,
                                        authorities,
                                        native_owner.reborrow(),
                                    );
                                    let inventory = RustHostRootInventory::new(scope, plan);
                                    let installed = install_running_resident_inbox_publication(
                                        publication,
                                        &mut heap_scope,
                                        term_lease,
                                        incoming_message_allocation,
                                        atom_table,
                                        inventory,
                                    )
                                    .map(
                                        InstalledRunningResidentInboxPublication::into_postcommit_parts,
                                    );
                                    match installed {
                                        Ok((postcommit, obsolete_failure)) => {
                                            let receive_trace =
                                                selected_receive_trace_after_install(&postcommit, routes);
                                            let (incident, marker_units) = process
                                                .prepare_scheduler_resident_inbox_postcommit(
                                                    postcommit,
                                                )
                                                .publish();
                                            process.add_signal_count_units(marker_units);
                                            let owner =
                                                transaction.commit_and_take_owner_claim();
                                            process.restore_arrival_owner_claim(owner);
                                            let retirement_incident = incident
                                                || retire_obsolete_system_task_failure(
                                                    obsolete_failure,
                                                )
                                                .is_err();
                                            if let Some(receive_trace) = receive_trace {
                                                process.install_selected_receive_trace_holder(receive_trace);
                                                return ResidentRootedStagedDrainStep::Terminal(
                                                    ResidentStagedDrainTransaction::Parked,
                                                );
                                            }
                                            ResidentRootedStagedDrainStep::Published {
                                                retirement_incident,
                                                signal_boundary,
                                            }
                                        }
                                        Err((failure, system_task_failure)) => {
                                            match recover_running_resident_inbox_front(failure) {
                                                Ok(mut entry) => {
                                                    if let Some(failure) = system_task_failure {
                                                        entry = StagedEntry::restore_selected_system_task_request(
                                                            entry, failure,
                                                        );
                                                    }
                                                    transaction.restore_retry(entry);
                                                    let owner = transaction
                                                        .restore_and_take_owner_claim();
                                                    process.restore_arrival_owner_claim(owner);
                                                    ResidentRootedStagedDrainStep::Terminal(
                                                        ResidentStagedDrainTransaction::Parked,
                                                    )
                                                }
                                                Err(()) => {
                                                    let retired = transaction
                                                        .seal_admission_after_source_transit();
                                                    if let Some(action) = action.take() {
                                                        action.complete();
                                                    }
                                                    ResidentRootedStagedDrainStep::Terminal(
                                                        ResidentStagedDrainTransaction::Fatal(
                                                            contain_failed_resident_staged_front(
                                                                target, retired,
                                                                system_task_failure,
                                                            ),
                                                        ),
                                                    )
                                                }
                                            }
                                        }
                                    }
                                },
                            )
                            .expect("the classified RustHost retains its exact attachment");
                        match step {
                            ResidentRootedStagedDrainStep::Published {
                                retirement_incident: step_incident,
                                signal_boundary: false,
                            } => {
                                retirement_incident |= step_incident;
                            }
                            ResidentRootedStagedDrainStep::Published {
                                retirement_incident: step_incident,
                                signal_boundary: true,
                            } => {
                                retirement_incident |= step_incident;
                                lease.retain_immediate_general_service();
                                break ResidentStagedDrainTransaction::SignalBoundary {
                                    retirement_incident,
                                };
                            }
                            ResidentRootedStagedDrainStep::Terminal(
                                ResidentStagedDrainTransaction::Drained { .. },
                            ) => {
                                break ResidentStagedDrainTransaction::Drained {
                                    retirement_incident,
                                };
                            }
                            ResidentRootedStagedDrainStep::Terminal(terminal) => break terminal,
                        }
                    };
                    finish_selected_staged_action_lease(lease, kind, &transaction, action_owned)
                        .expect("one RustHost staged action consumes its exact lease disposition");
                    transaction
                }
                ResidentExecutionKind::Fiber => {
                    self.residents
                        .claim_current_thread()
                        .expect("the staging consumer runs on its resident owner");
                    let Some(mut lease) = self
                        .residents
                        .lease_pid(target)
                        .expect("a classified native destination retains Store authority")
                    else {
                        return ResidentStagedDrainOutcome::Missing;
                    };
                    let transaction = lease.with_exact_resident(|mut resident, _heap_scope| {
                    let mut retirement_incident = false;
                    let Some(owner) = resident.process_mut().take_arrival_owner_claim() else {
                        if resident.has_current_pending_action() {
                            resident.complete_current_pending_action();
                        }
                        return ResidentStagedDrainTransaction::Drained {
                            retirement_incident: false,
                        };
                    };
                    let mut drain = dreamvm_process::ArrivalIngress::begin_guarded_resident_drain(owner);
                    loop {
                        let Some(front) = drain.claim_front() else {
                            if resident.has_current_pending_action() {
                                resident.complete_current_pending_action();
                            }
                            break ResidentStagedDrainTransaction::Drained {
                                retirement_incident,
                            };
                        };
                        if front.is_selected_introspect_request() {
                            match front.retire_selected_introspect_request_and_take_owner() {
                                Ok((retired, owner)) => {
                                    resident.process_mut().restore_arrival_owner_claim(owner);
                                    break ResidentStagedDrainTransaction::NativeIntrospectRejected {
                                        retired,
                                    };
                                }
                                Err(_) => unreachable!(
                                    "an introspection front retains its exact request carrier"
                                ),
                            }
                        }
                        let preparation = resident
                            .process_mut()
                            .prepare_running_rootless_resident_inbox(front);
                        let publication = match preparation {
                            dreamvm_process::ResidentRootlessStagedFrontPreparation::Prepared(
                                publication,
                            ) => publication,
                            dreamvm_process::ResidentRootlessStagedFrontPreparation::Discard(front) => {
                                let (source, owner) = front.discard_and_take_owner_claim();
                                resident.process_mut().restore_arrival_owner_claim(owner);
                                break ResidentStagedDrainTransaction::Discarded { source };
                            }
                            dreamvm_process::ResidentRootlessStagedFrontPreparation::Rooted(
                                front,
                            ) => {
                                match front.retire_selected_system_task_request_and_take_owner() {
                                    Ok((retired, owner)) => {
                                        resident.process_mut().restore_arrival_owner_claim(owner);
                                        break ResidentStagedDrainTransaction::NativeSystemTaskRejected {
                                            retired,
                                        };
                                    }
                                    Err(front) => {
                                        let owner = front.restore_and_take_owner_claim();
                                        resident.process_mut().restore_arrival_owner_claim(owner);
                                        break ResidentStagedDrainTransaction::Parked;
                                    }
                                }
                            }
                            dreamvm_process::ResidentRootlessStagedFrontPreparation::Retry(front) => {
                                let owner = front.restore_and_take_owner_claim();
                                resident.process_mut().restore_arrival_owner_claim(owner);
                                break ResidentStagedDrainTransaction::Parked;
                            }
                            dreamvm_process::ResidentRootlessStagedFrontPreparation::Fatal(
                                front,
                            ) => {
                                let retired = front.seal_admission_and_retire();
                                if resident.has_current_pending_action() {
                                    resident.complete_current_pending_action();
                                }
                                break ResidentStagedDrainTransaction::Fatal(
                                    contain_failed_resident_staged_front(target, retired, None),
                                );
                            }
                        };
                        let publication = resident
                            .process_mut()
                            .publish_running_rootless_resident_inbox(publication);
                        match publication {
                            Ok(incident) => retirement_incident |= incident,
                            Err(publication) => {
                                let retired = publication.seal_admission_and_retire();
                                if resident.has_current_pending_action() {
                                    resident.complete_current_pending_action();
                                }
                                break ResidentStagedDrainTransaction::Fatal(
                                    contain_failed_resident_staged_front(target, retired, None),
                                );
                            }
                        };
                    }
                });
                    finish_selected_staged_action_lease(lease, kind, &transaction, action_owned)
                        .expect("one native staged action consumes its exact lease disposition");
                    transaction
                }
                ResidentExecutionKind::PendingSpawn => unreachable!(),
            };

            #[cfg(not(feature = "fault-inject"))]
            if let Some(charge) = completed_action_service {
                #[cfg(feature = "test-observability")]
                crate::effect_counters::record_fitting_signal_service();
                if charge != 0 {
                    self.vm_registries
                        .as_ref()
                        .expect("BEAM signal service retains its VM registries")
                        .runtime_metrics
                        .add_reductions(u64::from(charge));
                }
            }
            return match transaction {
                ResidentStagedDrainTransaction::OwnedSystemTaskAccepted { obsolete_failure } => {
                    if let Err(incident) = retire_obsolete_system_task_failure(obsolete_failure) {
                        std::panic::resume_unwind(incident);
                    }
                    continue;
                }
                ResidentStagedDrainTransaction::Discarded { source } => {
                    if let Some(incident) = retire_selected_send_values(source) {
                        std::panic::resume_unwind(incident);
                    }
                    continue;
                }
                ResidentStagedDrainTransaction::Drained {
                    retirement_incident,
                } => ResidentStagedDrainOutcome::Drained {
                    retirement_incident,
                },
                ResidentStagedDrainTransaction::SignalBoundary {
                    retirement_incident,
                } => ResidentStagedDrainOutcome::SignalBoundary {
                    retirement_incident,
                },
                ResidentStagedDrainTransaction::MessageQueueDataConversionRequired => {
                    ResidentStagedDrainOutcome::MessageQueueDataConversionRequired
                }
                ResidentStagedDrainTransaction::Parked => ResidentStagedDrainOutcome::Parked,
                ResidentStagedDrainTransaction::NativeSystemTaskRejected { retired } => {
                    if let Err(incident) = self.with_resident_owner(|owner| {
                        commit_retired_system_task_request(owner, retired)
                    }) {
                        std::panic::resume_unwind(incident);
                    }
                    continue;
                }
                ResidentStagedDrainTransaction::NativeIntrospectRejected { retired } => {
                    match self.with_resident_owner(|owner| {
                        commit_retired_introspect_request(owner, retired)
                    }) {
                        Ok(()) => continue,
                        Err(incident) => {
                            return ResidentStagedDrainOutcome::Fatal({
                                let mut containment = contain_unstaged_resident_failure();
                                containment.preclose_panic = Some(incident);
                                containment
                            });
                        }
                    }
                }
                ResidentStagedDrainTransaction::Fatal(containment) => {
                    ResidentStagedDrainOutcome::Fatal(containment)
                }
            };
        }
    }

    /// Clone the trusted native-host effect sender.
    #[must_use]
    pub fn host_op_sender(&self) -> dreamvm_node_substrate::HostOpSender {
        self.external_ingress_active.store(true, Ordering::Relaxed);
        self.captured_host_op_sender()
    }

    /// Capture this home's sender without activating application ingress.
    pub(crate) fn captured_host_op_sender(&self) -> dreamvm_node_substrate::HostOpSender {
        HostOpSenderCapture {
            tx: &self.host_op_tx,
            notify: &self.external_ingress_notify,
            doorbell: self.scheduler_doorbell.as_ref(),
            reply_scope: &self.reply_scope,
            live_node: &self.live_node,
            directory: self.state().pid_directory_handle(),
            ingress_gate: &self.selected_ingress_gate,
            #[cfg(feature = "beam")]
            vm_registries: self.vm_registries.as_deref(),
        }
        .into_sender()
    }

    /// Select the trusted ingress owned by one exact live resident.
    ///
    /// Scheduler-local teardown uses this after ETS ownership has committed.
    /// A sibling heir must receive the semantic transfer through its own open
    /// ingress rather than through the retiring scheduler's receiver.
    #[cfg(feature = "beam")]
    pub(crate) fn host_op_sender_for_resident(
        &self,
        resident: &DreamPid,
    ) -> Option<dreamvm_node_substrate::HostOpSender> {
        if self.contains_resident(resident) {
            // Standalone residents have no scheduler-set coordination row.
            // Their installed Store is the exact local ingress authority.
            return Some(self.host_op_sender());
        }
        let home = self.state.coordination_owner_home(resident)?;
        let Some(router) = &self.host_op_router else {
            return Some(self.host_op_sender());
        };
        if home == router.home {
            return Some(self.host_op_sender());
        }
        router.senders.get(home).cloned()
    }

    #[cfg(feature = "beam")]
    pub(crate) fn raw_host_op_sender(&self) -> dreamvm_node_substrate::HostOpSender {
        self.captured_host_op_sender()
    }

    #[cfg(feature = "beam")]
    pub(crate) fn install_host_op_router(
        &mut self,
        home: usize,
        senders: Vec<RoutedHostOpSender>,
        notifies: Vec<Arc<tokio::sync::Notify>>,
        home_of: Arc<dyn Fn(&DreamPid) -> usize + Send + Sync>,
        activity: Arc<CrossSchedulerActivity>,
        quiescence_wakes: Vec<Arc<AtomicBool>>,
    ) {
        self.host_op_router = Some(HostOpRouter {
            home,
            senders,
            notifies,
            home_of,
            activity,
            quiescence_wakes,
        });
    }

    #[cfg(feature = "beam")]
    pub(crate) fn quiescence_wake_handle(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.quiescence_wake)
    }

    /// Clone the shutdown-fenced bounded off-VM ingress sender.
    #[must_use]
    pub fn host_op_bounded_sender(&self) -> dreamvm_node_substrate::SelectedBoundedHostOpSender {
        self.external_ingress_active.store(true, Ordering::Relaxed);
        let sender = dreamvm_node_substrate::SelectedBoundedHostOpSender::new(
            self.bounded_tx.clone(),
            self.selected_ingress_gate.clone(),
        );
        match &self.scheduler_doorbell {
            Some(doorbell) => sender.with_doorbell(Arc::clone(doorbell)),
            None => sender,
        }
    }

    /// Clone the authoritative process-query sender.
    #[must_use]
    pub fn substrate_query_sender(&self) -> SubstrateQuerySender {
        self.query_tx.clone()
    }

    #[cfg(feature = "beam")]
    pub(crate) fn install_substrate_query_router(
        &mut self,
        home: usize,
        senders: Vec<SubstrateQuerySender>,
        notifies: Vec<Arc<tokio::sync::Notify>>,
    ) {
        debug_assert!(home < senders.len());
        debug_assert_eq!(senders.len(), notifies.len());
        self.query_router = Some(SubstrateQueryRouter {
            home,
            senders,
            notifies,
        });
    }

    /// Forward a query to `home`, returning it only when this kernel owns it.
    ///
    /// A closed destination consumes and drops the request so its one-shot
    /// receiver observes scheduler shutdown. Answering from this scheduler's
    /// non-owning table would turn shutdown into a false authoritative result.
    #[cfg(feature = "beam")]
    pub(crate) fn route_substrate_query(
        &self,
        home: usize,
        query: SubstrateQuery,
    ) -> Option<SubstrateQuery> {
        let Some(router) = &self.query_router else {
            return Some(query);
        };
        if home == router.home {
            return Some(query);
        }
        if let Some(sender) = router.senders.get(home)
            && sender.send(query).is_ok()
            && let Some(notify) = router.notifies.get(home)
        {
            notify.notify_one();
        }
        None
    }

    /// Apply a binding notification only on its exact current normal home.
    pub(crate) fn service_selected_scheduler_binding(
        &mut self,
        domain: dreamvm_term::VmIdentityDomain,
        home: usize,
        generation: u64,
        core: Option<u32>,
    ) -> dreamvm_node_substrate::SchedulerBindingControlResult {
        use dreamvm_node_substrate::SchedulerBindingControlResult as Result;
        #[cfg(feature = "beam")]
        {
            let Some(router) = self.query_router.as_ref() else {
                return Result::Domain;
            };
            let Some(vm) = self.vm_registries.as_deref() else {
                return Result::Domain;
            };
            if !self.state.identity_domain().same_vm(&domain)
                || home != router.home
                || home >= router.senders.len()
            {
                return Result::Domain;
            }
            match crate::affinity::apply_current_binding(
                &vm.scheduler_bindings,
                home,
                generation,
                core,
            ) {
                Ok(_) => Result::Applied,
                Err(crate::affinity::BindingApplyFailure::Stale) => Result::Stale,
                Err(crate::affinity::BindingApplyFailure::Unsupported) => Result::Unsupported,
                Err(crate::affinity::BindingApplyFailure::Os) => {
                    tracing::warn!(
                        home,
                        generation,
                        "scheduler CPU binding syscall failed; prior realized binding remains current"
                    );
                    Result::OsFailure
                }
                Err(crate::affinity::BindingApplyFailure::Owner) => Result::Domain,
            }
        }
        #[cfg(not(feature = "beam"))]
        {
            let _ = (domain, home, generation, core);
            Result::Unsupported
        }
    }

    /// Commit one preadmitted allocator response on its actual normal home.
    pub(crate) fn service_selected_allocator_observation(
        &mut self,
        domain: dreamvm_term::VmIdentityDomain,
        home: usize,
        delivery: dreamvm_process::PreparedResidentSignalDelivery,
    ) -> Result<usize, dreamvm_node_substrate::AllocatorObservationFailure> {
        use dreamvm_node_substrate::AllocatorObservationFailure as Failure;
        #[cfg(feature = "beam")]
        {
            let router = self.query_router.as_ref().ok_or(Failure::Domain)?;
            if !self.state.identity_domain().same_vm(&domain)
                || router.home != home
                || home >= router.senders.len()
            {
                return Err(Failure::Domain);
            }
            match self.with_resident_owner(|owner| {
                dreamvm_process::commit_prepared_resident_signal_delivery(owner, delivery)
            }) {
                Ok(true) => Ok(home),
                Ok(false) => Err(Failure::DestinationGone),
                Err(incident) => {
                    crate::host_attachment::retire_panic_contained(incident);
                    Err(Failure::Publication)
                }
            }
        }
        #[cfg(not(feature = "beam"))]
        {
            let _ = (domain, home, delivery);
            Err(Failure::Domain)
        }
    }

    /// Observe only original installed heaps on this exact normal home.
    pub(crate) fn service_process_heap_allocated_bytes(
        &self,
        domain: &dreamvm_term::VmIdentityDomain,
        home: usize,
    ) -> Option<(usize, usize)> {
        #[cfg(feature = "beam")]
        {
            let router = self.query_router.as_ref()?;
            if !self.state.identity_domain().same_vm(domain)
                || router.home != home
                || home >= router.senders.len()
            {
                return None;
            }
            let mut bytes = Some(0usize);
            self.residents
                .visit_residents_with_heap_observation(|_, heap| {
                    bytes = bytes.and_then(|sum| {
                        heap.and_then(|heap| sum.checked_add(heap.allocated_backing_bytes))
                    });
                });
            bytes.map(|bytes| (home, bytes))
        }
        #[cfg(not(feature = "beam"))]
        {
            let _ = (domain, home);
            None
        }
    }

    /// Snapshot resident processes on this exact normal home for `system_info(procs)`.
    pub(crate) fn service_process_snapshots(
        &self,
        domain: &dreamvm_term::VmIdentityDomain,
        home: usize,
    ) -> Option<(usize, Vec<dreamvm_process::ProcessSnapshot>)> {
        #[cfg(feature = "beam")]
        {
            let router = self.query_router.as_ref()?;
            if !self.state.identity_domain().same_vm(domain)
                || router.home != home
                || home >= router.senders.len()
            {
                return None;
            }
            Some((home, self.process_snapshots()))
        }
        #[cfg(not(feature = "beam"))]
        {
            let _ = (domain, home);
            None
        }
    }

    /// Observe one home's heap-backed live processes without exporting words.
    pub(crate) fn largest_local_process_memory(&self) -> Option<(DreamPid, usize)> {
        let mut largest: Option<(DreamPid, usize)> = None;
        self.residents
            .visit_residents_with_heap_observation(|process, heap| {
                if matches!(
                    process.status,
                    ProcessStatus::Exiting(_) | ProcessStatus::Exited
                ) {
                    return;
                }
                let Some(heap) = heap else {
                    return;
                };
                let bytes = heap
                    .heap_bytes
                    .saturating_add(process.inbox.message_len().saturating_mul(8));
                let replace = largest.as_ref().is_none_or(|(pid, size)| {
                    bytes > *size
                        || (bytes == *size
                            && (process.pid.id(), process.pid.serial()) < (pid.id(), pid.serial()))
                });
                if replace {
                    largest = Some((process.pid.clone(), bytes));
                }
            });
        largest
    }

    /// Complete the original largest-process query only after every home replies.
    #[cfg(feature = "beam")]
    pub(crate) fn fanout_largest_process_memory_query(&self, query: SubstrateQuery) {
        let SubstrateQuery::LargestProcessMemory { reply } = query else {
            unreachable!("largest-process fan-out retains the original query");
        };
        let Some(router) = &self.query_router else {
            let _ = reply.send(self.largest_local_process_memory());
            return;
        };
        let aggregation = Arc::new(
            dreamvm_node_substrate::LargestProcessMemoryAggregation::new(
                router.senders.len(),
                reply,
            ),
        );
        for (home, sender) in router.senders.iter().enumerate() {
            if sender
                .send(SubstrateQuery::LargestProcessMemoryPart {
                    aggregation: Arc::clone(&aggregation),
                })
                .is_err()
            {
                aggregation.fail();
                return;
            }
            if let Some(notify) = router.notifies.get(home) {
                notify.notify_one();
            }
        }
    }

    /// Fan a node-wide memory read out to every scheduler.
    ///
    /// Each destination computes its own resident totals on its scheduler thread.
    /// The last contribution completes the caller's original one-shot. A
    /// closed destination aborts the aggregate so the caller observes
    /// scheduler shutdown instead of a plausible but incomplete total.
    #[cfg(feature = "beam")]
    pub(crate) fn fanout_memory_query(&self, query: SubstrateQuery) {
        let SubstrateQuery::Memory { reply } = query else {
            unreachable!("memory fan-out requires a Memory query");
        };
        let Some(router) = &self.query_router else {
            let _ = reply.send(self.resident_memory_stats());
            return;
        };
        let aggregation = Arc::new(MemoryQueryAggregation::new(router.senders.len(), reply));
        for (home, sender) in router.senders.iter().enumerate() {
            if sender
                .send(SubstrateQuery::MemoryPart {
                    aggregation: Arc::clone(&aggregation),
                })
                .is_err()
            {
                aggregation.fail();
                return;
            }
            if let Some(notify) = router.notifies.get(home) {
                notify.notify_one();
            }
        }
    }

    /// Fan a node-wide process break-info or killer-list read out to every
    /// scheduler.
    ///
    /// Each destination renders only records from its owned resident Store. The
    /// shared aggregate orders those structured records globally after every
    /// scheduler contributes. A closed destination aborts the aggregate so the
    /// caller never receives a plausible but incomplete listing.
    #[cfg(feature = "beam")]
    pub(crate) fn fanout_process_list_query(
        &self,
        query: SubstrateQuery,
    ) -> Option<SubstrateQuery> {
        let Some(router) = &self.query_router else {
            return Some(query);
        };
        let aggregation = Arc::new(match query {
            SubstrateQuery::BreakInfo {
                kind: dreamvm_node_substrate::BreakInfoKind::ProcInfo,
                reply,
            } => ProcessListQueryAggregation::proc_info(router.senders.len(), reply),
            SubstrateQuery::ProcessKillerList { reply } => {
                ProcessListQueryAggregation::killer_list(router.senders.len(), reply)
            }
            _ => unreachable!("process-list fan-out requires ProcInfo or ProcessKillerList"),
        });

        for (home, sender) in router.senders.iter().enumerate() {
            if sender
                .send(SubstrateQuery::ProcessListPart {
                    aggregation: Arc::clone(&aggregation),
                })
                .is_err()
            {
                aggregation.fail();
                return None;
            }
            if let Some(notify) = router.notifies.get(home) {
                notify.notify_one();
            }
        }
        None
    }

    /// Gather the process-owned portion of break-menu system info from every
    /// scheduler while retaining one snapshot of the shared environment.
    #[cfg(feature = "beam")]
    pub(crate) fn fanout_system_info_query(
        &self,
        reply: std::sync::mpsc::Sender<String>,
        shared: SystemInfoShared,
    ) -> Option<(std::sync::mpsc::Sender<String>, SystemInfoShared)> {
        let Some(router) = &self.query_router else {
            return Some((reply, shared));
        };
        let aggregation = Arc::new(SystemInfoQueryAggregation::new(
            router.senders.len(),
            shared,
            reply,
        ));
        for (home, sender) in router.senders.iter().enumerate() {
            if sender
                .send(SubstrateQuery::SystemInfoPart {
                    aggregation: Arc::clone(&aggregation),
                })
                .is_err()
            {
                aggregation.fail();
                return None;
            }
            if let Some(notify) = router.notifies.get(home) {
                notify.notify_one();
            }
        }
        None
    }

    /// Complete an ETS or port break-menu view across every scheduler.
    ///
    /// ETS entries are a single snapshot of the shared environment; the
    /// fan-out is an availability barrier and siblings acknowledge with empty
    /// contributions. Port entries start empty and come from each scheduler's
    /// owned table. Either view aborts if a sibling has stopped.
    #[cfg(feature = "beam")]
    pub(crate) fn fanout_break_info_query(
        &self,
        kind: BreakInfoKind,
        reply: std::sync::mpsc::Sender<String>,
        shared_entries: Vec<BreakInfoEntry>,
    ) -> Option<(BreakInfoKind, std::sync::mpsc::Sender<String>)> {
        let Some(router) = &self.query_router else {
            return Some((kind, reply));
        };
        let aggregation = Arc::new(match kind {
            BreakInfoKind::DbTables => {
                BreakInfoQueryAggregation::db_tables(router.senders.len(), shared_entries, reply)
            }
            BreakInfoKind::PortInfo => {
                debug_assert!(shared_entries.is_empty());
                BreakInfoQueryAggregation::ports(router.senders.len(), reply)
            }
            _ => unreachable!("break-info fan-out requires DbTables or PortInfo"),
        });
        for (home, sender) in router.senders.iter().enumerate() {
            if sender
                .send(SubstrateQuery::BreakInfoPart {
                    kind,
                    aggregation: Arc::clone(&aggregation),
                })
                .is_err()
            {
                aggregation.fail();
                return None;
            }
            if let Some(notify) = router.notifies.get(home) {
                notify.notify_one();
            }
        }
        None
    }

    /// Clone the VM identity carried by reply capabilities and fibers.
    #[cfg(any(test, feature = "beam"))]
    pub(crate) fn reply_scope(&self) -> ReplyScope {
        self.reply_scope.clone()
    }

    /// Borrow the wake signal used by application-facing ingress.
    #[cfg(feature = "beam")]
    pub(crate) fn external_ingress_notify(&self) -> &Arc<tokio::sync::Notify> {
        &self.external_ingress_notify
    }

    pub(crate) fn external_ingress_notify_handle(&self) -> Arc<tokio::sync::Notify> {
        Arc::clone(&self.external_ingress_notify)
    }

    #[cfg(not(feature = "beam"))]
    #[doc(hidden)]
    pub fn host_runtime_wake_notify(&self) -> Arc<tokio::sync::Notify> {
        self.external_ingress_notify_handle()
    }

    #[cfg(any(test, feature = "beam"))]
    pub(crate) fn external_ingress_is_active(&self) -> bool {
        self.external_ingress_active.load(Ordering::Relaxed)
    }

    /// Join a qualified endpoint prompt to its original resident Service.
    pub(crate) fn accept_native_service_wake(
        &mut self,
        pid: &DreamPid,
        generation: DirectoryGeneration,
    ) {
        if self.state.pid_directory_handle().directory_generation(pid) != Some(generation)
            || !self.host_attachments.contains(pid)
        {
            return;
        }
        self.release_runtime_host_gate_for_effect(pid, generation);
        match self
            .residents
            .nominate_pending_service(pid, 0, dreamvm_timer::now_ms())
        {
            Ok(()) | Err(ResidentSeatError::StaleDirectory) => {}
            Err(error) => panic!("an admitted native owner retains Service capacity: {error:?}"),
        }
    }

    /// Whether one retained Rust-host send blocks every later HostOp.
    pub(crate) fn selected_host_op_cutoff_active(&self) -> bool {
        self.host_attachments.selected_operation_pending()
            || self.pending_selected_host_relationship.is_some()
            || {
                #[cfg(feature = "beam")]
                {
                    self.pending_selected_off_vm_call.is_some()
                        || self.pending_selected_off_vm_send.is_some()
                        || self.pending_selected_off_vm_eval.is_some()
                }
                #[cfg(not(feature = "beam"))]
                {
                    self.pending_selected_off_vm_call.is_some()
                        || self.pending_selected_off_vm_send.is_some()
                }
            }
    }

    #[cfg(feature = "beam")]
    pub(crate) fn selected_off_vm_operation_pending(&self) -> bool {
        self.pending_selected_off_vm_call.is_some()
            || self.pending_selected_off_vm_send.is_some()
            || self.pending_selected_off_vm_eval.is_some()
    }

    /// Inspect executable channel heads without crossing a refused cutoff.
    #[cfg(feature = "beam")]
    pub(crate) fn has_queued_host_work(&mut self, host_ops_admissible: bool) -> bool {
        let host_ready = if !host_ops_admissible || self.selected_host_op_cutoff_active() {
            false
        } else {
            if self.peeked_trusted_host_op.is_none() {
                self.peeked_trusted_host_op = self.host_op_rx.try_recv().ok();
            }
            self.peeked_trusted_host_op.is_some()
                || (self.external_ingress_active.load(Ordering::Relaxed)
                    && !self.bounded_rx.is_empty())
        };
        // Reuse the child owner to distinguish a ready local head from a
        // retained Moving/unavailable route. Forwarding keeps its ordinary
        // destination ingress; only a ready local head prevents parking.
        let child_ready = if let Some(request) = self.take_one_spawn_child_request() {
            self.retained_spawn_child_request = Some(request);
            true
        } else {
            false
        };
        host_ready || child_ready
    }

    #[cfg(feature = "beam")]
    pub(crate) fn selected_rust_host_operation_pending(&self) -> bool {
        self.host_attachments.selected_operation_pending()
    }

    /// Take at most one trusted HostOp without crossing the selected cutoff.
    pub(crate) fn take_one_trusted_host_op(&mut self) -> Option<HostOp> {
        if self.selected_host_op_cutoff_active() {
            return None;
        }
        let operation = if self.peeked_trusted_host_op.is_some() {
            self.peeked_trusted_host_op
                .take()
                .expect("an observed trusted operation stays owned")
        } else {
            let Ok(operation) = self.host_op_rx.try_recv() else {
                return None;
            };
            operation
        };
        #[cfg(feature = "beam")]
        let mut operation = operation;
        // Channel acceptance establishes queued execution. Same-head retries
        // bypass this boundary and preserve genuine immediate admission.
        #[cfg(feature = "beam")]
        if let HostOp::SelectedPortHome(request) = &mut operation {
            request.command_execution =
                dreamvm_node_substrate::selected_port_home::SelectedPortCommandExecution::Queued;
        }
        Some(operation)
    }

    /// Take at most one bounded HostOp without crossing the selected cutoff.
    pub(crate) fn take_one_bounded_host_op(&mut self) -> Option<HostOp> {
        if self.selected_host_op_cutoff_active()
            || !self.external_ingress_active.load(Ordering::Relaxed)
        {
            return None;
        }
        let Ok(operation) = self.bounded_rx.try_recv() else {
            return None;
        };
        #[cfg(feature = "beam")]
        let mut operation = operation;
        // Channel acceptance establishes queued execution. Same-head retries
        // bypass this boundary and preserve genuine immediate admission.
        #[cfg(feature = "beam")]
        if let HostOp::SelectedPortHome(request) = &mut operation {
            request.command_execution =
                dreamvm_node_substrate::selected_port_home::SelectedPortCommandExecution::Queued;
        }
        Some(operation)
    }

    /// Accept a quiescence marker and fan its first round across the scheduler set.
    pub(crate) fn accept_quiescence_fence(&mut self, ack: dreamvm_node_substrate::QuiescenceAck) {
        let armed = if let Some(router) = &self.host_op_router {
            ack.arm_with_snapshot(router.senders.len(), || router.activity.snapshot())
        } else {
            ack.arm_with_snapshot(1, || vec![0].into_boxed_slice())
        };
        if armed && let Some(router) = &self.host_op_router {
            for (home, ((sender, notify), wake)) in router
                .senders
                .iter()
                .zip(&router.notifies)
                .zip(&router.quiescence_wakes)
                .enumerate()
            {
                if home != router.home
                    && sender
                        .send(HostOp::QuiescenceFence { ack: ack.clone() })
                        .is_ok()
                {
                    wake.store(true, Ordering::Release);
                    notify.notify_one();
                }
            }
        }
        self.pending_quiescence_acks.push(ack);
    }

    /// Complete a stable applied-quiescence round, or start another round when
    /// a scheduler routed new sibling work during the one that just finished.
    pub(crate) fn finish_quiescence_fences(&mut self) {
        #[cfg(feature = "beam")]
        if self.has_pending_owner_transfer() {
            return;
        }
        for ack in std::mem::take(&mut self.pending_quiescence_acks) {
            let repeat = if let Some(router) = &self.host_op_router {
                ack.finish_round_with_snapshot(|| router.activity.snapshot())
            } else {
                ack.finish_round_with_snapshot(|| vec![0].into_boxed_slice())
            };
            if repeat {
                if let Some(router) = &self.host_op_router {
                    for ((sender, notify), wake) in router
                        .senders
                        .iter()
                        .zip(&router.notifies)
                        .zip(&router.quiescence_wakes)
                    {
                        if sender
                            .send(HostOp::QuiescenceFence { ack: ack.clone() })
                            .is_ok()
                        {
                            wake.store(true, Ordering::Release);
                            notify.notify_one();
                        }
                    }
                } else {
                    self.pending_quiescence_acks.push(ack);
                }
            }
        }
    }

    #[cfg(all(test, feature = "beam"))]
    pub(crate) fn replace_bounded_ingress_for_test(
        &mut self,
        capacity: usize,
    ) -> dreamvm_node_substrate::SelectedBoundedHostOpSender {
        let (sender, receiver) = tokio::sync::mpsc::channel(capacity);
        self.bounded_tx = sender;
        self.bounded_rx = receiver;
        self.external_ingress_active.store(true, Ordering::Relaxed);
        self.host_op_bounded_sender()
    }

    #[cfg(all(test, feature = "beam"))]
    pub(crate) fn bounded_ingress_len_for_test(&self) -> usize {
        self.bounded_rx.len()
    }

    #[cfg(not(feature = "beam"))]
    pub(crate) fn drain_host_ops(&mut self) -> bool {
        {
            let mut progressed = false;
            let mut external_taken = 0usize;
            loop {
                let mut round_progressed = false;
                if let Some(pending) = self.pending_selected_host_relationship.take() {
                    self.apply_host_op(pending.take());
                    if self.pending_selected_host_relationship.is_some() {
                        // The same FIFO head still owns its source and ack. A
                        // capacity refusal cannot count as drain progress.
                        break;
                    }
                    progressed = true;
                    round_progressed = true;
                }
                if self.drive_selected_off_vm_send() {
                    progressed = true;
                    round_progressed = true;
                }
                match self.drive_selected_off_vm_call() {
                    SelectedOffVmCallDrive::PhaseAdvanced => {
                        progressed = true;
                        continue;
                    }
                    SelectedOffVmCallDrive::Attempted => {
                        progressed = true;
                        round_progressed = true;
                    }
                    SelectedOffVmCallDrive::Idle => {}
                }
                if self.selected_host_op_cutoff_active() {
                    break;
                }
                if let Some(op) = self.take_one_trusted_host_op() {
                    self.apply_host_op(op);
                    progressed = true;
                    round_progressed = true;
                }
                if self.selected_host_op_cutoff_active() {
                    break;
                }
                if external_taken < EXTERNAL_INGRESS_BOUND
                    && let Some(op) = self.take_one_bounded_host_op()
                {
                    self.apply_host_op(op);
                    external_taken += 1;
                    progressed = true;
                    round_progressed = true;
                }
                if self.selected_host_op_cutoff_active() || !round_progressed {
                    break;
                }
            }
            progressed
        }
    }

    #[cfg(not(feature = "beam"))]
    pub(crate) fn apply_host_op(&mut self, op: HostOp) {
        let op = match op {
            HostOp::Resident {
                subject,
                generation,
                op,
            } => {
                self.release_runtime_host_gate_for_effect(&subject, generation);
                let Some(op) =
                    self.defer_resident_effect_until_idle(subject.clone(), generation, *op)
                else {
                    return;
                };
                let op = match op {
                    dreamvm_node_substrate::ResidentHostOp::Service => {
                        self.accept_native_service_wake(&subject, generation);
                        return;
                    }
                    dreamvm_node_substrate::ResidentHostOp::PrimitivePortConnectCompleted {
                        outcome,
                        ..
                    } => {
                        if let Err(incident) = outcome.retire() {
                            crate::host_attachment::retire_panic_contained(incident);
                        }
                        return;
                    }
                    dreamvm_node_substrate::ResidentHostOp::CompleteHostedExitOwned => {
                        if self.hosted_terminal_effect_matches(&subject, generation, false) {
                            self.apply_host_op(HostOp::CompleteHostedExitOwned { pid: subject });
                        }
                        return;
                    }
                    dreamvm_node_substrate::ResidentHostOp::SupervisedHostTaskStopped {
                        role,
                        outcome,
                    } => {
                        if self.hosted_terminal_effect_matches(&subject, generation, true) {
                            self.apply_host_op(HostOp::SupervisedHostTaskStopped {
                                pid: subject,
                                role,
                                outcome,
                            });
                        }
                        return;
                    }
                    dreamvm_node_substrate::ResidentHostOp::HostedCallbackSendSource {
                        dest,
                        source,
                    } => {
                        self.accept_hosted_callback_send_source(subject, generation, dest, source);
                        return;
                    }
                    dreamvm_node_substrate::ResidentHostOp::HostedCallbackCancelNativeTimer {
                        ref_,
                    } => {
                        self.cancel_hosted_callback_timer(subject, generation, ref_);
                        return;
                    }
                    dreamvm_node_substrate::ResidentHostOp::SendSource { dest, source } => {
                        self.accept_selected_rust_host_send_source(
                            subject, generation, dest, source,
                        );
                        return;
                    }
                    dreamvm_node_substrate::ResidentHostOp::ReplySource { target, source } => {
                        self.accept_selected_rust_host_reply_source(
                            subject, generation, target, source,
                        );
                        return;
                    }
                    dreamvm_node_substrate::ResidentHostOp::ExitSource { to, source, ack } => {
                        self.accept_selected_host_exit_source(subject, generation, to, source, ack);
                        return;
                    }
                    dreamvm_node_substrate::ResidentHostOp::TerminateSelfSource { envelope } => {
                        #[cfg(feature = "beam")]
                        self.accept_selected_native_exit_source(
                            subject,
                            generation,
                            envelope.into_source(),
                            None,
                        );
                        #[cfg(not(feature = "beam"))]
                        {
                            self.accept_selected_native_exit_source(
                                subject,
                                generation,
                                envelope.into_source(),
                                None,
                            );
                        }
                        return;
                    }
                    dreamvm_node_substrate::ResidentHostOp::ArmNativeTimerSource {
                        ref_,
                        destination,
                        after_ms,
                        source,
                        wrapped,
                        deferred,
                        ack,
                    } => {
                        self.accept_selected_native_timer_source(
                            subject,
                            generation,
                            ref_,
                            destination,
                            after_ms,
                            source,
                            wrapped,
                            deferred,
                            ack,
                        );
                        return;
                    }
                    dreamvm_node_substrate::ResidentHostOp::CommitNativeTimer { ref_ } => {
                        self.commit_selected_native_timer(subject, generation, ref_);
                        return;
                    }
                    dreamvm_node_substrate::ResidentHostOp::CancelNativeTimer { ref_, ack } => {
                        self.access_selected_native_timer(subject, generation, ref_, true, ack);
                        return;
                    }
                    dreamvm_node_substrate::ResidentHostOp::ReadNativeTimer { ref_, ack } => {
                        self.access_selected_native_timer(
                            subject,
                            generation,
                            ref_,
                            false,
                            Some(ack),
                        );
                        return;
                    }
                    dreamvm_node_substrate::ResidentHostOp::BeginHostedExitSource {
                        source,
                        ack,
                    } => {
                        self.accept_selected_rust_host_exit_source(
                            subject, generation, source, ack,
                        );
                        return;
                    }
                    op => op,
                };
                if self
                    .state()
                    .pid_directory_handle()
                    .directory_generation(&subject)
                    != Some(generation)
                    || !self.contains_resident(&subject)
                {
                    op.reject_process_gone();
                    return;
                }
                self.apply_host_op(op.into_host_op(subject));
                return;
            }
            op => op,
        };
        let Some(op) = self.route_substrate_timer_op(op) else {
            return;
        };
        #[cfg(not(feature = "beam"))]
        let Some(op) = self.apply_selected_native_host_relationship(op) else {
            return;
        };
        match op {
            HostOp::OffVmSendSource { from, dest, source } => {
                self.accept_selected_off_vm_send(from, dest, source)
            }

            HostOp::Register { name, pid } => {
                if let Ok(name) = self.atom_table.intern(name.as_str()) {
                    let _ = self.with_resident_ops(|residents| residents.register_name(name, pid));
                }
            }
            HostOp::Unregister { name } => {
                let _ = self.services.unregister_name(&AtomIndex::pack(name, 0, 0));
            }

            HostOp::CompleteHostedExitOwned { pid } => {
                if pid.local_parts(self.state().identity_domain()).is_some() {
                    match self
                        .select_hosted_exit_owned_completion(&pid)
                        .expect("owned host completion retains exact terminal authority")
                    {
                        ResidentTerminalStart::Prepared(prepared) => {
                            #[cfg(feature = "beam")]
                            self.park_prepared_selected_owner_exit_retry(
                                prepared,
                                0,
                                dreamvm_timer::now_ms(),
                            );
                            #[cfg(not(feature = "beam"))]
                            self.finish_prepared_selected_resident_terminal(prepared);
                        }
                        ResidentTerminalStart::Missing => {}
                        ResidentTerminalStart::Ready(_) | ResidentTerminalStart::Deferred => {
                            unreachable!(
                                "an owned host completion returns its prepared transaction"
                            )
                        }
                    }
                }
            }

            HostOp::BeginHostedExitSource { source, ack, .. } => {
                // Selected hosted exits enter with an exact resident
                // generation and settle in the Resident arm above. The
                // generation-free direct form cannot safely attach an exit
                // source to a recycled resident.
                if let Some(ack) = ack {
                    ack.complete(dreamvm_node_substrate::SelectedHostedExitBuildOutcome::Rejected);
                }
                if let Some(incident) = source.retire_with_incident() {
                    crate::host_attachment::retire_panic_contained(incident);
                }
            }
            HostOp::SupervisedHostTaskStopped { pid, role, outcome } => {
                if pid.local_parts(self.state().identity_domain()).is_none() {
                    return;
                }
                match self
                    .select_supervised_host_task_stopped(&pid, role, outcome)
                    .expect("a supervised host watcher retains exact terminal authority")
                {
                    ResidentTerminalStart::Ready(selected) => {
                        self.finish_selected_resident_terminal(selected)
                    }

                    ResidentTerminalStart::Prepared(prepared) => {
                        self.finish_prepared_selected_resident_terminal(prepared)
                    }
                    ResidentTerminalStart::Missing => {}
                    ResidentTerminalStart::Deferred => {}
                }
            }
            #[cfg(not(feature = "beam"))]
            HostOp::Monitor { .. }
            | HostOp::CommitMonitor { .. }
            | HostOp::Demonitor { .. }
            | HostOp::Link { .. }
            | HostOp::CommitLink { .. }
            | HostOp::Unlink { .. } => {
                unreachable!("selected native relationships settle at the HostOp FIFO cutoff")
            }

            HostOp::MonitorNodes { subscriber, ack } => {
                let subscriber = self.local_pid_key(&subscriber);
                let subscribed = subscriber.and_then(|subscriber| {
                    self.with_resident_mut(subscriber, |process| {
                        process.flags.monitor_nodes_subscribe(
                            dreamvm_process::MonitorNodesOpts::NATIVE_FULL,
                        );
                        process.flags.arm_kernel(dreamvm_process::KernelMask::NODES);
                    })
                });
                if subscribed.is_some() {
                    ack.complete(Ok(ProcessEffectOutcome::NodeSnapshot(Vec::new())));
                } else {
                    ack.complete(Err(ProcessEffectError::ProcessGone));
                }
            }
            HostOp::TrapSignal { ack, .. } => {
                ack.complete(Err(ProcessEffectError::SignalUnsupported));
            }

            HostOp::ArmSubstrateTimer {
                owner: _,
                dest,
                after_ms,
                msg,
                wrapped,
                ack,
            } => match self.arm_selected_substrate_timer(dest, after_ms, msg, wrapped) {
                Some(ref_) => {
                    ack.complete(dreamvm_node_substrate::SubstrateTimerOutcome::Armed(ref_))
                }
                None => ack.complete(dreamvm_node_substrate::SubstrateTimerOutcome::Rejected),
            },

            HostOp::CancelSubstrateTimer {
                owner: _,
                ref_,
                ack,
            } => {
                let remaining = self.state_mut().access_native_timer(&ref_, true);
                ack.complete(dreamvm_node_substrate::SubstrateTimerOutcome::Cancelled(
                    remaining,
                ));
            }

            HostOp::MaterializeCallRequest {
                alias,
                from,
                source,
            } => {
                self.accept_selected_off_vm_materialize(alias, from, source);
            }
            HostOp::Call {
                alias,
                from,
                dest,
                envelope,
            } => {
                self.accept_selected_off_vm_call(alias, from, dest, envelope);
            }
            HostOp::Wait {
                alias,
                watcher: _,
                target,
            } => {
                if alias.local_parts(self.state().identity_domain()).is_none() {
                    return;
                }
                let sender = self
                    .eval_pending
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .remove(&alias);
                if let Some(sender) = sender {
                    if target.local_parts(self.state().identity_domain()).is_none() {
                        sender.server_down_owned(OwnedTerm::portable_atom(
                            erly_symbols::Atom::known("noconnection"),
                        ));
                        return;
                    }
                    if let Err(sender) = self
                        .state_mut()
                        .insert_monitored_channel_alias(alias, target, sender)
                    {
                        sender.server_down_owned(OwnedTerm::portable_atom(
                            erly_symbols::Atom::known("noproc"),
                        ));
                    }
                }
            }
            HostOp::CancelChannelAlias { alias } => {
                self.eval_pending
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .remove(&alias);
                let _ = self.state_mut().take_channel_alias(&alias);
            }
            HostOp::QuiescenceFence { ack } => self.accept_quiescence_fence(ack),
            HostOp::Eval { alias, .. } => {
                self.eval_pending
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .remove(&alias);
            }
            HostOp::RequestInProcess { pid, request } => self.apply_process_request(pid, request),
            HostOp::ApplyInProcess { pid, request } => {
                if let Some(request) = self.defer_process_apply_until_idle(pid, request) {
                    request
                        .ack
                        .complete(Err(dreamvm_node_substrate::ProcessApplyError::Unavailable));
                }
            }
            HostOp::CancelProcessApply { .. } => {}
            HostOp::SpawnReply { .. }
            | HostOp::ApplyMfa { .. }
            | HostOp::ApplyMfaNative { .. }
            | HostOp::ApplyFunNative { .. } => {
                tracing::warn!("ignored BEAM-only host operation in native process kernel");
            }
            HostOp::Resident { .. } => {
                unreachable!("resident effects are generation-validated before lowering")
            }
        }
    }

    /// Admit one source-free Rustler NIF send onto its parked caller's exact
    /// running-owner transaction.
    #[cfg(feature = "beam")]
    pub(crate) fn admit_rustler_nif_send(
        &mut self,
        caller: DreamPid,
        target: DreamPid,
        source: dreamvm_nif::EncodeSource,
        reply: std::sync::mpsc::Sender<bool>,
    ) -> bool {
        let local = self.services.identity_domain();
        let parked = caller.local_parts(local).is_some()
            && target.local_parts(local).is_some()
            && self.with_resident(&caller, |process| {
                process.status == ProcessStatus::TrapWaiting && process.pending_trap.is_some()
            }) == Some(true)
            && self.with_beam_task(&caller, |task| {
                task.pending_resident_materialization.is_none()
            }) == Some(true);
        if !parked {
            drop(source);
            let _ = reply.send(false);
            return false;
        }

        if self.with_beam_task_mut(&caller, |task| {
            task.pending_resident_materialization.try_admit().is_ok()
        }) != Some(true)
        {
            drop(source);
            let _ = reply.send(false);
            return false;
        }

        let recipe = match source.seal_in(self.services.identity_domain()) {
            Ok(recipe) => recipe,
            Err(failure) => {
                drop(failure);
                let _ = reply.send(false);
                return false;
            }
        };
        let mut pending = Some(crate::task::PendingResidentSend::rustler_nif(
            target, recipe, reply,
        ));
        let installed = self.with_beam_task_mut(&caller, |task| {
            if task.pending_resident_materialization.is_some() {
                return false;
            }
            task.pending_resident_materialization.set(Some(
                crate::task::PendingResidentMaterialization::Send(
                    pending
                        .take()
                        .expect("one Rustler NIF query owns one pending send"),
                ),
            ));
            true
        }) == Some(true);
        if !installed {
            pending
                .take()
                .expect("a rejected Rustler NIF admission retains its send")
                .reject_rustler_nif();
            return false;
        }

        let scheduled = self.with_rescheduled_resident_mut(&caller, |process| {
            if process.status != ProcessStatus::TrapWaiting || process.pending_trap.is_none() {
                return false;
            }
            process.status = ProcessStatus::Runnable;
            true
        }) == Some(true);
        if !scheduled {
            let restored = self
                .with_beam_task_mut(&caller, |task| task.pending_resident_materialization.take())
                .flatten();
            if let Some(crate::task::PendingResidentMaterialization::Send(pending)) = restored {
                pending.reject_rustler_nif();
            }
            return false;
        }
        true
    }

    pub(crate) fn take_queries(&mut self) -> Vec<SubstrateQuery> {
        self.query_rx.try_iter().collect()
    }

    #[cfg(not(feature = "beam"))]
    pub(crate) fn drain_queries(&mut self) -> bool {
        let queries = self.take_queries();
        let progressed = !queries.is_empty();
        for query in queries {
            match query {
                SubstrateQuery::BindDistSpawnConnection { reply, .. } => {
                    let _ = reply
                        .send(dreamvm_node_substrate::SelectedDistSpawnConnectionBinding::Retired);
                }
                SubstrateQuery::RustlerNifSend {
                    caller,
                    target,
                    msg,
                    reply,
                } => {
                    #[cfg(feature = "beam")]
                    self.admit_rustler_nif_send(caller, target, msg, reply);

                    #[cfg(not(feature = "beam"))]
                    {
                        let _ = (caller, target, msg);
                        let _ = reply.send(false);
                    }
                }
                SubstrateQuery::IsProcessAlive { pid, reply } => {
                    let alive = pid.local_parts(self.services.identity_domain()).is_some()
                        && self.with_resident_ops(|residents| residents.is_alive(&pid));
                    let _ = reply.send(alive);
                }
                SubstrateQuery::CanonicalLocalPid { pid, reply } => {
                    let canonical = self.services.canonical_local_pid(&pid);
                    let _ = reply.send(canonical);
                }
                SubstrateQuery::Whereis { name, reply } => {
                    let pid = match self.services.whereis_name(&AtomIndex::pack(name, 0, 0)) {
                        Some(dreamvm_process::RegName::Pid(pid)) => Some(pid),
                        _ => None,
                    };
                    let _ = reply.send(pid);
                }
                SubstrateQuery::Registered { reply } => {
                    let _ = reply.send(self.services.registered_atoms());
                }
                SubstrateQuery::Nodes { reply } => {
                    let _ = reply.send(Vec::new());
                }
                SubstrateQuery::ProcessSummary { pid, reply } => {
                    let summary =
                        self.with_resident_ops(|residents| residents.process_summary(&pid));
                    let _ = reply.send(summary);
                }

                SubstrateQuery::SchedulerBindChange {
                    domain,
                    home,
                    generation,
                    core,
                    reply,
                } => {
                    let _ = reply.send(
                        self.service_selected_scheduler_binding(domain, home, generation, core),
                    );
                }

                SubstrateQuery::ProcessHeapAllocatedBytes {
                    domain,
                    home,
                    reply,
                } => {
                    let _ = reply.send(self.service_process_heap_allocated_bytes(&domain, home));
                }
                SubstrateQuery::ProcessSnapshots {
                    domain,
                    home,
                    reply,
                } => {
                    let _ = reply.send(self.service_process_snapshots(&domain, home));
                }
                SubstrateQuery::AllocatorObservation {
                    domain,
                    home,
                    delivery,
                    reply,
                } => {
                    let _ = reply
                        .send(self.service_selected_allocator_observation(domain, home, *delivery));
                }
                SubstrateQuery::LargestProcessMemory { reply } => {
                    #[cfg(feature = "beam")]
                    self.fanout_largest_process_memory_query(
                        SubstrateQuery::LargestProcessMemory { reply },
                    );
                    #[cfg(not(feature = "beam"))]
                    let _ = reply.send(self.largest_local_process_memory());
                }
                SubstrateQuery::LargestProcessMemoryPart { aggregation } => {
                    aggregation.contribute(self.largest_local_process_memory());
                }
                SubstrateQuery::Memory { reply } => {
                    let _ = reply.send(self.resident_memory_stats());
                }
                SubstrateQuery::MemoryPart { aggregation } => {
                    aggregation.contribute(self.resident_memory_stats());
                }

                SubstrateQuery::KillProcess { pid, reply } => {
                    if self.local_pid_key(&pid).is_none() {
                        let _ = reply.send(false);
                        continue;
                    }
                    let alive = self.resident_is_alive(&pid);
                    if alive {
                        self.exit_process(&pid, ExitReason::Kill);
                    }
                    let _ = reply.send(alive);
                }
                SubstrateQuery::BreakInfo { reply, .. } => {
                    let _ = reply.send("native DREAM process kernel\n".into());
                }
                SubstrateQuery::ProcessKillerList { reply } => {
                    let _ = reply.send(Vec::new());
                }
                SubstrateQuery::ProcessListPart { aggregation } => {
                    aggregation.contribute(Vec::new());
                }
                SubstrateQuery::SystemInfoPart { aggregation } => {
                    aggregation.contribute(Default::default());
                }
                SubstrateQuery::BreakInfoPart { aggregation, .. } => {
                    aggregation.contribute(Vec::new());
                }
            }
        }
        progressed
    }

    #[cfg(all(feature = "beam", feature = "test-observability"))]
    pub(crate) const fn resident_wake_observation(
        &self,
    ) -> crate::authority_observation::WakeMembershipSnapshot {
        self.residents.wake_observation()
    }

    #[cfg(all(feature = "beam", feature = "test-observability"))]
    pub(crate) fn take_resident_wake_observation(
        &mut self,
    ) -> crate::authority_observation::WakeMembershipSnapshot {
        self.residents.take_wake_observation()
    }

    /// Decide what this scheduler does with a native notice for `pid`: take it
    /// when the process is resident here, leave it for a sibling scheduler
    /// while the process is alive elsewhere, and discard it once the process
    /// is gone from the VM, since no scheduler will ever hold it again.
    #[cfg(feature = "beam")]
    pub(crate) fn drain_disposition(&self, pid: &DreamPid) -> DrainDisposition {
        if pid.local_parts(self.state().identity_domain()).is_none() {
            return DrainDisposition::Leave;
        }
        if self.contains_resident(pid) {
            DrainDisposition::Take
        } else if self.state().live_set_handle().contains(pid) {
            DrainDisposition::Leave
        } else {
            DrainDisposition::Discard
        }
    }

    /// Route one cross-scheduler signal to its owning sibling.
    #[cfg(feature = "beam")]
    pub(crate) fn try_route_cross_sched(
        &self,
        signal: dreamvm_resources::cross_sched::CrossSchedSignal,
    ) -> bool {
        if self.contains_resident(signal.target()) {
            return false;
        };

        {
            let Some(home) = self.state.coordination_owner_home(signal.target()) else {
                return false;
            };
            if self.state.cross_sched_home() == Some(home) {
                return false;
            }
            self.state.route_control_to_home(home, signal)
        }
    }
}

#[cfg(all(test, feature = "beam"))]
mod self_signal_drain_tests {
    use super::*;

    fn receiver() -> (crate::Scheduler, DreamPid) {
        let mut bifs = dreamvm_bif_erlang::BifTable::new();
        bifs.extend_process_bif_resolver();
        let mut scheduler = crate::Scheduler::new(AtomTable::default(), bifs).unwrap();
        let beam =
            dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("receive_self_probe"))
                .unwrap();
        let module =
            dreamvm_ir::lower(&beam, scheduler.arc_environment().bifs.bif_table.as_ref()).unwrap();
        let module = scheduler
            .activate_portable_module(Arc::new(module))
            .unwrap();
        let pid = scheduler.spawn_activated_module(
            module,
            crate::EntryPoint {
                function: scheduler.atom_table().intern("run").unwrap(),
                args: Vec::new(),
            },
            dreamvm_process::SpawnOpts::default(),
        );

        scheduler.kernel.residents.claim_current_thread().unwrap();
        (scheduler, pid)
    }

    fn delivered_monitor_and_plain_message() -> (crate::Scheduler, DreamPid, DreamRef) {
        let (mut scheduler, pid) = receiver();
        let observer = scheduler.kernel.spawn_resident(SpawnOpts::default());
        let reference = scheduler.kernel.state.mint_ref();
        let small = {
            let term_lease = scheduler.kernel.state.term_domain_lease();
            let mut lease = scheduler.kernel.residents.lease_pid(&pid).unwrap().unwrap();
            let small = lease
                .with_active_beam(|scope| {
                    let (_, heap, _, _) = scope.into_parts();
                    let word = heap.small(73).unwrap();
                    heap.try_detach_portable_small_message(term_lease, word)
                        .unwrap()
                })
                .unwrap();
            lease.restore_origin().unwrap();
            small
        };
        let message = dreamvm_process::ResidentStagedMessage::from_portable_small(
            small,
            false,
            dreamvm_resources::SelectedMessageFrom::Process(observer.clone()),
        );
        scheduler.kernel.with_resident_owner(|owner| {
            let mut delivery = owner
                .state
                .prepare_resident_delivery_route(&pid)
                .unwrap()
                .unwrap()
                .prepare_user_message(message)
                .unwrap();
            delivery
                .prepend_process_monitor(reference.clone(), observer.clone(), None)
                .unwrap();
            assert!(matches!(
                dreamvm_process::commit_prepared_resident_delivery_recover(owner, delivery),
                Ok(Ok(true))
            ));
        });
        (scheduler, pid, reference)
    }

    fn admitted_monitor_and_plain_message() -> (crate::Scheduler, DreamPid) {
        let (mut scheduler, pid, reference) = delivered_monitor_and_plain_message();
        // A retained Service keeps the original split intake/fold contract.
        scheduler
            .kernel
            .nominate_pending_resident_service(&pid, 0, 0)
            .unwrap();
        assert!(matches!(
            scheduler
                .kernel
                .drain_selected_resident_staging_with_intent(
                    &pid,
                    None,
                    ResidentStagedDrainIntent::Service,
                    None,
                    None
                ),
            ResidentStagedDrainOutcome::SignalBoundary {
                retirement_incident: false
            }
        ));
        assert!(
            !scheduler.kernel.resident_has_staged_ingress(&pid),
            "the plain suffix enters during the monitor's original intake"
        );
        scheduler.kernel.with_resident(&pid, |process| {
            assert!(!process.inbox.message_is_empty());
            assert!(matches!(process.inbox.signal_iter().next(), Some(dreamvm_process::Signal::Monitor { ref_id, .. }) if ref_id == &reference));
        }).unwrap();
        (scheduler, pid)
    }

    #[cfg(not(feature = "fault-inject"))]
    #[test]
    fn action_signal_service_settles_its_original_receipt_and_membership() {
        let (mut scheduler, pid, _) = delivered_monitor_and_plain_message();
        scheduler.kernel.with_resident_mut(&pid, |process| {
            process.try_prepare_signal_count_units().unwrap();
            process.add_signal_count_units(2);
        });
        assert!(matches!(
            scheduler.kernel.drain_selected_resident_staging(&pid, None),
            ResidentStagedDrainOutcome::Drained {
                retirement_incident: false
            }
        ));
        assert!(!scheduler.kernel.resident_has_pending_service(&pid));
        assert!(!scheduler.kernel.has_required_inbox_prefix(&pid));
        assert!(!scheduler.kernel.resident_has_staged_ingress(&pid));
        scheduler
            .kernel
            .with_resident(&pid, |process| {
                assert_eq!(process.status, ProcessStatus::Runnable);
                assert!(!process.has_pending_signals());
                assert!(!process.inbox.message_is_empty());
                // Original outer monitor unit, its two fold units, and the prior
                // raw pair share the same single / 4 + 1 conversion.
                assert_eq!(process.reductions, 2);
            })
            .unwrap();
        let lease = scheduler.kernel.residents.dequeue().unwrap().unwrap();
        assert_eq!(lease.process().pid, pid);
        lease.finish_parked();
        assert!(scheduler.kernel.residents.dequeue().unwrap().is_none());
        assert_eq!(
            scheduler
                .kernel
                .residents
                .settle_signal_count_units(&pid)
                .unwrap(),
            Some(0)
        );
    }

    #[cfg(not(feature = "fault-inject"))]
    #[test]
    fn action_signal_service_keeps_an_older_service_in_order() {
        let (mut scheduler, pid, _) = delivered_monitor_and_plain_message();
        let older = scheduler.kernel.spawn_resident(SpawnOpts::default());
        scheduler
            .kernel
            .nominate_pending_resident_service(&older, 3, 17)
            .unwrap();
        assert!(matches!(
            scheduler.kernel.drain_selected_resident_staging(&pid, None),
            ResidentStagedDrainOutcome::SignalBoundary {
                retirement_incident: false
            }
        ));
        assert!(scheduler.kernel.resident_has_pending_service(&pid));
        let front = scheduler
            .kernel
            .pending_resident_service_due(u64::MAX)
            .unwrap();
        assert_eq!(front.pid(), &older);
        assert_eq!(front.retry.attempt, 3);
        assert_eq!(front.retry.retry_not_before_ms, 17);
    }

    #[test]
    fn scalar_monitor_and_plain_message_share_intake_before_original_fold() {
        let (mut scheduler, pid) = admitted_monitor_and_plain_message();
        assert!(
            scheduler
                .kernel
                .drain_native_process_signals_without_service(&pid)
        );
        assert!(scheduler.kernel.complete_required_inbox_prefix(&pid));
        scheduler
            .kernel
            .with_resident(&pid, |process| {
                assert!(!process.has_pending_signals());
                assert!(!process.inbox.message_is_empty());
            })
            .unwrap();
    }

    #[cfg(all(feature = "test-observability", not(feature = "fault-inject")))]
    #[test]
    fn drained_general_service_retires_its_original_retry_after_scalar_intake() {
        let (mut scheduler, pid) = admitted_monitor_and_plain_message();
        scheduler
            .kernel
            .nominate_pending_resident_service(&pid, 3, 0)
            .unwrap();
        assert_eq!(
            scheduler
                .kernel
                .pending_resident_service_due(u64::MAX)
                .unwrap()
                .retry
                .attempt,
            3
        );
        scheduler.test_drain_resident_actions_and_services();
        assert!(
            !scheduler.kernel.resident_has_pending_service(&pid),
            "completed scalar intake must retire its original General Service retry"
        );
        assert_eq!(
            scheduler.kernel.with_resident(&pid, |process| (
                process.has_pending_signals(),
                process.inbox.message_is_empty()
            )),
            Some((false, false))
        );
        assert!(!scheduler.kernel.has_required_inbox_prefix(&pid));
    }

    #[cfg(not(feature = "fault-inject"))]
    #[test]
    fn ordinary_alias_service_preserves_live_payload_and_stale_fallback() {
        for (live, prior_units, expected) in
            [(false, 0, None), (true, 1, Some(1)), (true, 2, Some(2))]
        {
            let (mut scheduler, pid) = receiver();
            let alias = scheduler.kernel.state.mint_ref();
            assert!(
                scheduler
                    .kernel
                    .state
                    .insert_alias(alias.clone(), pid.clone())
            );
            let small = {
                let term_lease = scheduler.kernel.state.term_domain_lease();
                let mut lease = scheduler.kernel.residents.lease_pid(&pid).unwrap().unwrap();
                let small = lease
                    .with_active_beam(|scope| {
                        let (_, heap, _, _) = scope.into_parts();
                        heap.try_detach_portable_small_message(term_lease, heap.small(73).unwrap())
                            .unwrap()
                    })
                    .unwrap();
                lease.restore_origin().unwrap();
                small
            };
            let recipe =
                dreamvm_process::ResidentSignalPublicationRecipe::from_portable_small_alias(
                    alias.clone(),
                    small,
                    dreamvm_resources::SelectedMessageFrom::Process(pid.clone()),
                    false,
                );
            scheduler.kernel.with_resident_owner(|owner| {
                let route = owner
                    .state
                    .prepare_resident_delivery_route(&pid)
                    .unwrap()
                    .unwrap();
                let delivery = route
                    .prepare_signal_recipe_recover(recipe)
                    .unwrap_or_else(|_| panic!("the actual alias recipe prepares"));
                assert!(matches!(
                    dreamvm_process::commit_prepared_resident_signal_delivery(owner, delivery),
                    Ok(true)
                ));
            });
            // Exercise the retained-Service consumer independently from the
            // fresh Action/Service join below it.
            scheduler
                .kernel
                .nominate_pending_resident_service(&pid, 0, 0)
                .unwrap();
            assert!(matches!(
                scheduler.kernel.drain_selected_resident_staging(&pid, None),
                ResidentStagedDrainOutcome::SignalBoundary {
                    retirement_incident: false
                }
            ));
            if !live {
                assert_eq!(
                    scheduler.kernel.state.remove_alias(&alias),
                    Some(pid.clone())
                );
            }
            scheduler.kernel.with_resident_mut(&pid, |process| {
                process.try_prepare_signal_count_units().unwrap();
                process.add_signal_count_units(prior_units);
            });
            let mut progress = false;
            let fitted = scheduler
                .kernel
                .finish_ordinary_beam_signal_service(&pid, &mut progress)
                .unwrap();
            assert_eq!(fitted, expected);
            assert_eq!(progress, live);
            if live {
                assert_eq!(
                    scheduler.kernel.state.resolve_alias(&alias),
                    Some(pid.clone())
                );
                let mut lease = scheduler.kernel.residents.lease_pid(&pid).unwrap().unwrap();
                lease
                    .with_active_beam(|scope| {
                        let (_, mut heap, _, resident) = scope.into_parts();
                        let mut seen = false;
                        resident.process().inbox.visit_inner_message_words(|word| {
                            assert_eq!(
                                heap.with_term_ref(word, |value| value.as_small()),
                                Ok(Some(73))
                            );
                            seen = true;
                        });
                        assert!(seen, "the original alias payload becomes an inner message");
                        assert!(!resident.process().has_pending_signals());
                    })
                    .unwrap();
                lease.restore_origin().unwrap();
            } else {
                assert_eq!(
                    scheduler.kernel.with_resident(&pid, |process| process
                        .resident_signal_fold_request()
                        .is_none()),
                    Some(true),
                    "stale refusal leaves original source retirement to its owning path"
                );
                assert!(
                    scheduler
                        .kernel
                        .drain_native_process_signals_without_service(&pid)
                );
                assert!(scheduler.kernel.complete_required_inbox_prefix(&pid));
                assert_eq!(
                    scheduler.kernel.with_resident(&pid, |process| (
                        !process.has_pending_signals(),
                        process.inbox.message_is_empty()
                    )),
                    Some((true, true))
                );
            }
        }
    }

    #[test]
    fn required_self_signal_prefix_retains_later_arrival_and_original_claim() {
        let (mut scheduler, pid) = receiver();

        let append = |kernel: &mut ProcessKernel, id| {
            let delivery = kernel
                .state
                .prepare_resident_delivery_route(&pid)
                .unwrap()
                .unwrap()
                .prepare_dist_unlink_ack(pid.clone(), id)
                .unwrap_or_else(|_| panic!("prepare original signal"));
            kernel.with_resident_owner(|owner| {
                assert!(
                    dreamvm_process::commit_prepared_resident_signal_delivery(owner, delivery)
                        .unwrap()
                );
            });
        };
        append(&mut scheduler.kernel, 1);
        let mut lease = scheduler.kernel.residents.lease_pid(&pid).unwrap().unwrap();
        lease
            .with_active_beam(|scope| {
                let (_, _, _, mut resident) = scope.into_parts();
                resident.request_self_signal_drain();
            })
            .unwrap();
        lease.restore_origin().unwrap();

        assert!(matches!(
            scheduler
                .kernel
                .drain_selected_resident_staging_with_intent(
                    &pid,
                    None,
                    ResidentStagedDrainIntent::RequiredInboxPrefix,
                    None,
                    None,
                ),
            ResidentStagedDrainOutcome::SignalBoundary { .. }
        ));
        assert!(scheduler.kernel.has_required_inbox_prefix(&pid));
        assert!(
            !scheduler.kernel.complete_required_inbox_prefix(&pid),
            "publishing the original signal is not completing its fold"
        );

        append(&mut scheduler.kernel, 2);
        assert!(
            matches!(
                scheduler.kernel.drain_selected_resident_staging(&pid, None),
                ResidentStagedDrainOutcome::Parked
            ),
            "ordinary intake cannot bypass the fixed prefix"
        );
        assert!(matches!(
            scheduler
                .kernel
                .drain_selected_resident_staging_with_intent(
                    &pid,
                    None,
                    ResidentStagedDrainIntent::RequiredInboxPrefix,
                    None,
                    None,
                ),
            ResidentStagedDrainOutcome::Drained { .. }
        ));
        assert!(
            scheduler
                .kernel
                .residents
                .resident_has_pending_action(&pid)
                .unwrap()
        );
        let staged = scheduler.kernel.with_resident_mut(&pid, |process| {
            let owner = process
                .take_arrival_owner_claim()
                .expect("zero does not probe or retire the original claim");
            let staged = owner.pending_len();
            // A refused front keeps the same source and does not affect the
            // required prefix's already completed intake.
            let mut drain = dreamvm_process::ArrivalIngress::begin_guarded_resident_drain(owner);
            let front = drain.claim_front().expect("the later suffix remains");
            process.restore_arrival_owner_claim(front.restore_and_take_owner_claim());
            staged
        });
        assert_eq!(staged, Some(1));
        assert!(
            scheduler
                .kernel
                .drain_native_process_signals_without_service(&pid)
        );
        assert!(scheduler.kernel.complete_required_inbox_prefix(&pid));
        assert!(!scheduler.kernel.has_required_inbox_prefix(&pid));
        assert_eq!(
            scheduler.kernel.with_resident_mut(&pid, |process| {
                assert!(!process.has_pending_signals());
                let owner = process.take_arrival_owner_claim().unwrap();
                let left = owner.pending_len();
                process.restore_arrival_owner_claim(owner);
                left
            }),
            Some(1),
            "later external work is retained without an arbitrary flush"
        );
    }

    #[test]
    fn exhausted_required_prefix_quiets_empty_ingress_and_retires_action() {
        use dreamvm_process::{ResidentInboxFetchKind, ResidentInboxFetchStep};

        let (mut scheduler, pid) = receiver();
        let delivery = scheduler
            .kernel
            .state
            .prepare_resident_delivery_route(&pid)
            .unwrap()
            .unwrap()
            .prepare_dist_unlink_ack(pid.clone(), 1)
            .unwrap_or_else(|_| panic!("prepare original signal"));
        scheduler.kernel.with_resident_owner(|owner| {
            assert!(
                dreamvm_process::commit_prepared_resident_signal_delivery(owner, delivery).unwrap()
            );
        });
        assert!(
            scheduler
                .kernel
                .residents
                .resident_has_pending_action(&pid)
                .unwrap()
        );

        let mut lease = scheduler.kernel.residents.lease_pid(&pid).unwrap().unwrap();
        assert_eq!(
            lease
                .with_active_beam(|scope| {
                    let (_, _, _, mut resident) = scope.into_parts();
                    resident.begin_inbox_fetch(ResidentInboxFetchKind::Receive)
                })
                .unwrap(),
            ResidentInboxFetchStep::Service { charge: true }
        );
        lease.restore_origin().unwrap();

        assert!(matches!(
            scheduler
                .kernel
                .drain_selected_resident_staging_with_intent(
                    &pid,
                    None,
                    ResidentStagedDrainIntent::RequiredInboxPrefix,
                    None,
                    None,
                ),
            ResidentStagedDrainOutcome::Drained { .. }
        ));
        assert!(
            !scheduler
                .kernel
                .residents
                .resident_has_pending_action(&pid)
                .unwrap()
        );
        assert_eq!(
            scheduler.kernel.with_resident_mut(&pid, |process| {
                match process.take_arrival_owner_claim() {
                    None => true,
                    Some(owner) => {
                        process.restore_arrival_owner_claim(owner);
                        false
                    }
                }
            }),
            Some(true),
            "the guarded empty probe leaves no empty owner claim"
        );
        assert!(scheduler.kernel.complete_required_inbox_prefix(&pid));
        assert_eq!(
            scheduler
                .kernel
                .with_resident(&pid, |process| process.inbox.signal_len()),
            Some(1),
            "prefix completion keeps the installed signal in its original inbox"
        );

        let later = scheduler
            .kernel
            .state
            .prepare_resident_delivery_route(&pid)
            .unwrap()
            .unwrap()
            .prepare_dist_unlink_ack(pid.clone(), 2)
            .unwrap_or_else(|_| panic!("a later signal uses the quiet ingress"));
        scheduler.kernel.with_resident_owner(|owner| {
            assert!(
                dreamvm_process::commit_prepared_resident_signal_delivery(owner, later).unwrap()
            );
        });
        assert!(
            scheduler
                .kernel
                .residents
                .resident_has_pending_action(&pid)
                .unwrap()
        );
        assert_eq!(
            scheduler.kernel.with_resident_mut(&pid, |process| {
                let owner = process
                    .take_arrival_owner_claim()
                    .expect("the later signal installs a fresh owner claim");
                let pending = owner.pending_len();
                process.restore_arrival_owner_claim(owner);
                pending
            }),
            Some(1)
        );
    }

    fn receiver_with_staged_queue_conversion() -> (crate::Scheduler, DreamPid) {
        use dreamvm_gc::ProcessSameOwnerMessageConversionAttempt as CopyAttempt;

        let (mut scheduler, pid) = receiver();
        let term_lease = scheduler.kernel.state.term_domain_lease();
        let mut lease = scheduler.kernel.residents.lease_pid(&pid).unwrap().unwrap();
        lease
            .with_active_beam(|scope| {
                let (_, mut heap, _, mut resident) = scope.into_parts();
                let process = resident.process_mut();
                let (arrival, batch) = process
                    .inbox
                    .prepare_owner_local_same_owner_arrival(
                        heap.nil(),
                        false,
                        dreamvm_resources::SelectedMessageFrom::Process(pid.clone()),
                        dreamvm_process::inbox::InboxMessageDataMode::OnHeap,
                    )
                    .expect("reserve the original on-heap row and staged FIFO entry");
                let payload = heap.nil();
                let built = heap
                    .with_prepared_same_owner_message_conversion(
                        term_lease,
                        payload,
                        None,
                        |attempt| match attempt {
                            CopyAttempt::Fit(copy) => copy
                                .commit()
                                .expect("the immediate source fits without allocation"),
                            CopyAttempt::NeedsInventory(_) => {
                                panic!("an immediate source needs no moving inventory")
                            }
                        },
                    )
                    .expect("qualify the source under its actual heap");
                process
                    .prepare_same_owner_arrival_install(&arrival)
                    .expect("the reserved root stays original")
                    .install(built)
                    .unwrap_or_else(|_| panic!("install the exact original payload"));
                let marker = process
                    .prepare_message_queue_data_conversion()
                    .expect("admit the ordered conversion");
                process
                    .try_commit_direct_message_queue_data_conversion(marker, &mut || true)
                    .unwrap_or_else(|_| panic!("publish the ordered conversion"));
                process.try_reserve_selected_internal_system_task().unwrap();
                assert!(process.commit_next_selected_internal_system_task(false));
                process
                    .commit_owner_local_arrival(batch)
                    .unwrap_or_else(|_| panic!("retain the original staged arrival"));
                let Some(dreamvm_process::MessageQueueDataConversionStep::Copy {
                    candidate, ..
                }) = process.next_message_queue_data_conversion_step(false)
                else {
                    panic!("the installed spanless SameOwner row needs conversion");
                };
                assert_eq!(
                    candidate.lane(),
                    dreamvm_term::RegionSetLiteralMessageLane::SameOwner
                );
                // A refused copy retains this exact selection and its once-only
                // handler entry while the already accepted FIFO stays staged.
            })
            .unwrap();
        lease.retain_immediate_general_service();
        lease.restore_origin().unwrap();
        assert!(matches!(
            scheduler.kernel.drain_selected_resident_staging(&pid, None),
            ResidentStagedDrainOutcome::SignalBoundary { .. }
        ));

        (scheduler, pid)
    }

    #[test]
    fn normal_owner_exit_retires_conversion_before_initial_and_retry_intake() {
        for retry in [false, true] {
            let (mut scheduler, pid) = receiver_with_staged_queue_conversion();
            if retry {
                let selected = match scheduler
                    .kernel
                    .select_resident_exit(&pid, ExitReason::Normal)
                    .expect("select the ordinary terminal under its original owner")
                {
                    ResidentTerminalStart::Ready(selected) => selected,
                    _ => panic!("the ordinary scalar terminal is ready for original prefix intake"),
                };
                assert_eq!(
                    scheduler.kernel.with_resident(&pid, |process| {
                        matches!(
                            process.status,
                            ProcessStatus::Exiting(_) | ProcessStatus::Exited
                        )
                    }),
                    Some(false),
                    "the selected terminal does not forge a lifecycle status"
                );
                scheduler
                    .kernel
                    .park_selected_owner_exit_retry(selected, 0, 0);
                assert!(scheduler.kernel.resident_has_pending_owner_exit(&pid));
            } else {
                scheduler.terminate_process(&pid, ExitReason::Normal);
            }
            for _ in 0..32 {
                if !scheduler.kernel.contains_resident(&pid) {
                    break;
                }
                let _ = scheduler.run_one();
            }
            assert!(
                !scheduler.kernel.contains_resident(&pid),
                "the original normal terminal drains its staged source and closes"
            );
        }
    }

    #[test]
    fn late_direct_kill_retires_conversion_before_staged_source_changes_lanes() {
        let (mut scheduler, pid) = receiver_with_staged_queue_conversion();
        let peer = scheduler
            .kernel
            .spawn_resident(dreamvm_process::SpawnOpts::default());
        let link = scheduler
            .kernel
            .state
            .prepare_resident_delivery_route(&pid)
            .unwrap()
            .unwrap()
            .prepare_identity(dreamvm_process::Signal::link(peer.clone()))
            .unwrap_or_else(|_| panic!("prepare the preceding identity link"));
        let kill = scheduler
            .kernel
            .state
            .prepare_resident_delivery_route(&pid)
            .unwrap()
            .unwrap()
            .prepare_hard_purge_kill(peer.clone())
            .unwrap_or_else(|_| panic!("prepare the typed direct kill"));
        for delivery in [link, kill] {
            scheduler.kernel.with_resident_owner(|owner| {
                assert!(
                    dreamvm_process::commit_prepared_resident_signal_delivery(owner, delivery)
                        .unwrap()
                );
            });
        }
        assert!(
            scheduler
                .kernel
                .resident_has_staged_high_priority_signal(&pid)
        );
        assert!(matches!(
            scheduler.kernel.drain_selected_resident_staging(&pid, None),
            ResidentStagedDrainOutcome::SignalBoundary { .. }
        ));
        scheduler
            .kernel
            .with_resident(&pid, |process| {
                assert!(
                    !process.has_pending_message_queue_data_conversion(),
                    "irrevocable kill retires the original task before its source root is withdrawn"
                );
                assert_eq!(process.inbox.message_len(), 1);
            })
            .unwrap();
        assert!(
            scheduler
                .kernel
                .drain_native_process_signals_without_service(&pid)
        );
        assert_eq!(
            scheduler.kernel.with_resident(&pid, |process| {
                process
                    .rare_opt()
                    .is_some_and(|rare| rare.links.contains(&peer))
            }),
            Some(true),
            "the earlier Link effect commits before kill"
        );
        assert!(!scheduler.kernel.resident_has_pending_owner_exit(&pid));
        assert!(
            scheduler
                .kernel
                .resident_has_staged_high_priority_signal(&pid)
        );
        assert!(matches!(
            scheduler.kernel.drain_selected_resident_staging(&pid, None),
            ResidentStagedDrainOutcome::SignalBoundary { .. }
        ));
        assert!(
            scheduler
                .kernel
                .drain_native_process_signals_without_service(&pid)
        );
        assert!(scheduler.kernel.resident_has_pending_owner_exit(&pid));
        assert_eq!(
            scheduler.kernel.with_resident_mut(&pid, |process| {
                process
                    .take_signal_count_reductions()
                    .map(|charge| charge.visible_reductions)
            }),
            Some(Some(2)),
            "the retained ADJ entry, Link, and kill round together once"
        );
    }

    #[test]
    fn late_direct_kill_retires_self_prefix_before_ordered_terminal_intake() {
        let (mut scheduler, pid) = receiver();
        let enqueue = |kernel: &mut ProcessKernel, signal| {
            let delivery = kernel
                .state
                .prepare_resident_delivery_route(&pid)
                .unwrap()
                .unwrap()
                .prepare_identity(signal)
                .unwrap_or_else(|_| panic!("prepare original identity signal"));
            kernel.with_resident_owner(|owner| {
                assert!(
                    dreamvm_process::commit_prepared_resident_signal_delivery(owner, delivery)
                        .unwrap()
                );
            });
        };
        enqueue(
            &mut scheduler.kernel,
            dreamvm_process::Signal::UnlinkAck {
                from: pid.clone(),
                id: 1,
            },
        );
        let mut lease = scheduler.kernel.residents.lease_pid(&pid).unwrap().unwrap();
        lease
            .with_active_beam(|scope| {
                let (_, _, _, mut resident) = scope.into_parts();
                resident.process_mut().flags.trap_exit = true;
                resident.request_self_signal_drain();
            })
            .unwrap();
        lease.restore_origin().unwrap();
        assert!(matches!(
            scheduler
                .kernel
                .drain_selected_resident_staging_with_intent(
                    &pid,
                    None,
                    ResidentStagedDrainIntent::RequiredInboxPrefix,
                    None,
                    None,
                ),
            ResidentStagedDrainOutcome::SignalBoundary { .. }
        ));
        assert!(matches!(
            scheduler
                .kernel
                .drain_selected_resident_staging_with_intent(
                    &pid,
                    None,
                    ResidentStagedDrainIntent::RequiredInboxPrefix,
                    None,
                    None,
                ),
            ResidentStagedDrainOutcome::Drained { .. }
        ));
        assert!(
            !scheduler.kernel.complete_required_inbox_prefix(&pid),
            "zero intake still retains its unfinished original signal fold"
        );

        let peer = scheduler
            .kernel
            .spawn_resident(dreamvm_process::SpawnOpts::default());
        enqueue(
            &mut scheduler.kernel,
            dreamvm_process::Signal::link(peer.clone()),
        );
        let kill = scheduler
            .kernel
            .state
            .prepare_resident_delivery_route(&pid)
            .unwrap()
            .unwrap()
            .prepare_hard_purge_kill(pid.clone())
            .unwrap_or_else(|_| panic!("prepare unconditional kill"));
        scheduler.kernel.with_resident_owner(|owner| {
            assert!(
                dreamvm_process::commit_prepared_resident_signal_delivery(owner, kill).unwrap()
            );
        });
        assert!(
            scheduler
                .kernel
                .resident_has_staged_high_priority_signal(&pid)
        );
        assert_eq!(
            scheduler.kernel.with_resident_mut(&pid, |process| {
                let owner = process.take_arrival_owner_claim().unwrap();
                let left = owner.pending_len();
                process.restore_arrival_owner_claim(owner);
                left
            }),
            Some(2),
            "the preceding link and accepted kill retain their original FIFO"
        );
        let runnable = scheduler.kernel.runnable_resident_count();

        // The wake/Action path uses ordinary Service intent. Certified terminal
        // intake passes the installed-signal boundary and installs the earlier
        // late link, retaining the kill rather than debiting the self prefix.
        assert!(matches!(
            scheduler.kernel.drain_selected_resident_staging(&pid, None),
            ResidentStagedDrainOutcome::SignalBoundary { .. }
        ));
        assert!(!scheduler.kernel.has_required_inbox_prefix(&pid));
        assert!(scheduler.kernel.resident_has_pending_service(&pid));
        assert_eq!(
            scheduler.kernel.runnable_resident_count(),
            runnable - 1,
            "terminal retry parks the original task before abandoning self progress"
        );
        assert_eq!(
            scheduler.kernel.with_resident_mut(&pid, |process| {
                assert_eq!(process.status, ProcessStatus::Waiting);
                {
                    let mut signals = process.inbox.signal_iter();
                    assert!(matches!(
                        signals.next(),
                        Some(dreamvm_process::Signal::UnlinkAck { from, id: 1 }) if from == &pid
                    ));
                    assert!(matches!(
                        signals.next(),
                        Some(dreamvm_process::Signal::Link { from, .. }) if from == &peer
                    ));
                    assert!(signals.next().is_none());
                }
                assert!(
                    !process
                        .rare_opt()
                        .is_some_and(|rare| rare.links.contains(&peer))
                );
                let owner = process
                    .take_arrival_owner_claim()
                    .expect("terminal retry retains the original arrival claim");
                let left = owner.pending_len();
                process.restore_arrival_owner_claim(owner);
                left
            }),
            Some(1),
            "only the accepted kill remains staged behind the installed link"
        );
        assert!(
            scheduler
                .kernel
                .drain_native_process_signals_without_service(&pid)
        );
        assert!(!scheduler.kernel.resident_has_pending_owner_exit(&pid));

        // The original signal and earlier late effect settle before the kill.
        // Neither late source belongs to the exhausted captured self prefix.
        assert_eq!(
            scheduler.kernel.with_resident(&pid, |process| {
                process
                    .rare_opt()
                    .is_some_and(|rare| rare.links.contains(&peer))
            }),
            Some(true)
        );
        assert!(!scheduler.kernel.resident_has_pending_owner_exit(&pid));
        assert!(
            scheduler
                .kernel
                .resident_has_staged_high_priority_signal(&pid)
        );
        assert!(matches!(
            scheduler.kernel.drain_selected_resident_staging(&pid, None),
            ResidentStagedDrainOutcome::SignalBoundary { .. }
        ));
        assert!(
            scheduler
                .kernel
                .drain_native_process_signals_without_service(&pid)
        );
        assert!(
            scheduler.kernel.resident_has_pending_owner_exit(&pid),
            "the same ordered kill reaches the existing retryable terminal"
        );
    }

    #[test]
    fn receive_fetch_retains_one_debit_receipt_and_the_late_original_claim() {
        use dreamvm_process::{ResidentInboxFetchKind, ResidentInboxFetchStep};
        let (mut scheduler, pid) = receiver();
        let append = |kernel: &mut ProcessKernel, id| {
            let delivery = kernel
                .state
                .prepare_resident_delivery_route(&pid)
                .unwrap()
                .unwrap()
                .prepare_dist_unlink_ack(pid.clone(), id)
                .unwrap_or_else(|_| panic!("prepare original signal"));
            kernel.with_resident_owner(|owner| {
                dreamvm_process::commit_prepared_resident_signal_delivery(owner, delivery).unwrap();
            });
        };
        append(&mut scheduler.kernel, 1);
        let mut lease = scheduler.kernel.residents.lease_pid(&pid).unwrap().unwrap();
        assert_eq!(
            lease
                .with_active_beam(|scope| {
                    let (_, _, _, mut resident) = scope.into_parts();
                    resident.begin_inbox_fetch(ResidentInboxFetchKind::Receive)
                })
                .unwrap(),
            ResidentInboxFetchStep::Service { charge: true }
        );
        lease.restore_origin().unwrap();
        append(&mut scheduler.kernel, 2);
        assert!(matches!(
            scheduler
                .kernel
                .drain_selected_resident_staging_with_intent(
                    &pid,
                    None,
                    ResidentStagedDrainIntent::RequiredInboxPrefix,
                    None,
                    None,
                ),
            ResidentStagedDrainOutcome::Drained { .. }
        ));
        assert!(
            !scheduler
                .kernel
                .drain_native_process_signals_without_service(&pid),
            "fetch normalizes without folding controls"
        );
        assert!(scheduler.kernel.complete_required_inbox_prefix(&pid));
        assert!(scheduler.kernel.required_inbox_prefix_ready(&pid));
        assert!(matches!(
            scheduler
                .kernel
                .drain_selected_resident_staging_with_intent(
                    &pid,
                    None,
                    ResidentStagedDrainIntent::RequiredInboxPrefix,
                    None,
                    None,
                ),
            ResidentStagedDrainOutcome::Drained { .. }
        ));
        let key =
            dreamvm_process::LocalPidKey::validated(scheduler.kernel.state.identity_domain(), &pid)
                .unwrap();
        let mut lease = scheduler.kernel.residents.lease_pid(&pid).unwrap().unwrap();
        lease
            .with_active_beam(|scope| {
                let (_, _, _, mut resident) = scope.into_parts();
                let owner = resident
                    .process_mut()
                    .take_arrival_owner_claim()
                    .expect("zero retains the exact claim without probing");
                assert_eq!(owner.pending_len(), 1);
                resident.process_mut().restore_arrival_owner_claim(owner);
                assert_eq!(
                    resident.begin_inbox_fetch(ResidentInboxFetchKind::Receive),
                    ResidentInboxFetchStep::Complete { charge: false },
                    "resuming the same opcode consumes its paid receipt"
                );
                assert!(!resident.has_required_inbox_prefix());
                assert!(resident.begin_current_private_signal_drain(&key, true));
            })
            .unwrap();
        lease.restore_origin().unwrap();
        assert!(
            scheduler
                .kernel
                .drain_native_process_signals_without_service(&pid)
        );
        assert!(scheduler.kernel.complete_required_inbox_prefix(&pid));
        let mut lease = scheduler.kernel.residents.lease_pid(&pid).unwrap().unwrap();
        lease
            .with_active_beam(|scope| {
                let (_, _, _, mut resident) = scope.into_parts();
                assert!(!resident.begin_current_private_signal_drain(&key, false));
                assert_eq!(
                    resident.begin_inbox_fetch(ResidentInboxFetchKind::Receive),
                    ResidentInboxFetchStep::Service { charge: true },
                    "a new fetch captures the previously excluded suffix"
                );
            })
            .unwrap();
        lease.restore_origin().unwrap();
    }

    #[test]
    fn free_fetch_normalizes_without_folding_and_empty_receive_attempts_each_charge() {
        use dreamvm_process::{ResidentInboxFetchKind, ResidentInboxFetchStep};
        let (mut scheduler, pid) = receiver();
        let mut lease = scheduler.kernel.residents.lease_pid(&pid).unwrap().unwrap();
        lease
            .with_active_beam(|scope| {
                let (_, _, _, mut resident) = scope.into_parts();
                for _ in 0..2 {
                    assert_eq!(
                        resident.begin_inbox_fetch(ResidentInboxFetchKind::Receive),
                        ResidentInboxFetchStep::Complete { charge: true }
                    );
                }
                assert_eq!(
                    resident.begin_inbox_fetch(ResidentInboxFetchKind::Free),
                    ResidentInboxFetchStep::Complete { charge: false }
                );
            })
            .unwrap();
        lease.restore_origin().unwrap();
        let delivery = scheduler
            .kernel
            .state
            .prepare_resident_delivery_route(&pid)
            .unwrap()
            .unwrap()
            .prepare_dist_unlink_ack(pid.clone(), 3)
            .unwrap_or_else(|_| panic!("prepare original signal"));
        scheduler.kernel.with_resident_owner(|owner| {
            dreamvm_process::commit_prepared_resident_signal_delivery(owner, delivery).unwrap();
        });
        let mut lease = scheduler.kernel.residents.lease_pid(&pid).unwrap().unwrap();
        assert_eq!(
            lease
                .with_active_beam(|scope| {
                    let (_, _, _, mut resident) = scope.into_parts();
                    resident.begin_inbox_fetch(ResidentInboxFetchKind::Free)
                })
                .unwrap(),
            ResidentInboxFetchStep::Service { charge: false }
        );
        lease.restore_origin().unwrap();
        assert!(matches!(
            scheduler
                .kernel
                .drain_selected_resident_staging_with_intent(
                    &pid,
                    None,
                    ResidentStagedDrainIntent::RequiredInboxPrefix,
                    None,
                    None,
                ),
            ResidentStagedDrainOutcome::Drained { .. }
        ));
        assert!(scheduler.kernel.complete_required_inbox_prefix(&pid));
        assert_eq!(
            scheduler
                .kernel
                .with_resident(&pid, |process| process.inbox.signal_len()),
            Some(1)
        );
        let mut lease = scheduler.kernel.residents.lease_pid(&pid).unwrap().unwrap();
        lease
            .with_active_beam(|scope| {
                let (_, _, _, mut resident) = scope.into_parts();
                assert!(resident.acknowledge_current_inbox_fetch(ResidentInboxFetchKind::Free));
                assert!(!resident.acknowledge_current_inbox_fetch(ResidentInboxFetchKind::Free));
            })
            .unwrap();
        lease.restore_origin().unwrap();
    }

    #[test]
    fn fixed_prefix_reasons_keep_a_direct_unlink_suffix_unapplied() {
        use dreamvm_process::{ResidentInboxFetchKind, ResidentInboxFetchStep};
        for reason in 0..4 {
            let (mut scheduler, pid) = receiver();
            let peer = scheduler
                .kernel
                .spawn_resident(dreamvm_process::SpawnOpts::default());
            assert!(
                scheduler
                    .kernel
                    .with_resident_ops(|ops| ops.link(&pid, &peer))
            );
            let delivery = scheduler
                .kernel
                .state
                .prepare_resident_delivery_route(&pid)
                .unwrap()
                .unwrap()
                .prepare_dist_unlink_ack(peer.clone(), 1)
                .unwrap_or_else(|_| panic!("prepare the original fixed front"));
            scheduler.kernel.with_resident_owner(|owner| {
                dreamvm_process::commit_prepared_resident_signal_delivery(owner, delivery).unwrap();
            });
            let mut lease = scheduler.kernel.residents.lease_pid(&pid).unwrap().unwrap();
            lease
                .with_active_beam(|scope| {
                    let (_, _, _, mut resident) = scope.into_parts();
                    match reason {
                        0 | 1 => assert!(matches!(
                            resident.begin_inbox_fetch(if reason == 0 {
                                ResidentInboxFetchKind::Receive
                            } else {
                                ResidentInboxFetchKind::Free
                            }),
                            ResidentInboxFetchStep::Service { .. }
                        )),
                        2 => resident.begin_control_signal_fetch(),
                        _ => resident.request_self_signal_drain(),
                    }
                })
                .unwrap();
            lease.restore_origin().unwrap();
            assert!(
                scheduler
                    .kernel
                    .with_resident_ops(|ops| ops.enqueue_unlink_signal(&pid, peer.clone(), 2))
            );
            let outcome = scheduler
                .kernel
                .drain_selected_resident_staging_with_intent(
                    &pid,
                    None,
                    ResidentStagedDrainIntent::RequiredInboxPrefix,
                    None,
                    None,
                );
            if reason < 2 {
                assert!(matches!(
                    outcome,
                    ResidentStagedDrainOutcome::Drained { .. }
                ));
                assert!(scheduler.kernel.complete_required_inbox_prefix(&pid));
                let key = dreamvm_process::LocalPidKey::validated(
                    scheduler.kernel.state.identity_domain(),
                    &pid,
                )
                .unwrap();
                let mut lease = scheduler.kernel.residents.lease_pid(&pid).unwrap().unwrap();
                lease
                    .with_active_beam(|scope| {
                        let (_, _, _, mut resident) = scope.into_parts();
                        assert!(resident.acknowledge_current_inbox_fetch(if reason == 0 {
                            ResidentInboxFetchKind::Receive
                        } else {
                            ResidentInboxFetchKind::Free
                        }));
                        assert!(resident.begin_current_private_signal_drain(&key, true));
                    })
                    .unwrap();
                lease.restore_origin().unwrap();
            } else {
                assert!(matches!(
                    outcome,
                    ResidentStagedDrainOutcome::SignalBoundary { .. }
                ));
            }
            assert!(
                scheduler
                    .kernel
                    .drain_native_process_signals_without_service(&pid)
            );
            assert!(scheduler.kernel.complete_required_inbox_prefix(&pid));
            scheduler
                .kernel
                .with_resident(&pid, |process| {
                    assert!(
                        process.rare_opt().unwrap().links.contains(&peer),
                        "the later unlink is not part of the fixed fold"
                    );
                    assert!(matches!(
                        process.inbox.signal_iter().next(),
                        Some(dreamvm_process::Signal::Unlink { id: 2, .. })
                    ));
                    assert!(!process.inbox.next_signal_is_private(false));
                })
                .unwrap();
        }
    }

    #[test]
    fn self_alias_snapshot_builds_captured_deferred_data_around_raw_and_retained_aliases() {
        use dreamvm_process::{ResidentInboxFetchKind, ResidentInboxFetchStep};
        for (deferred_first, retained_alias) in [(true, false), (false, false), (false, true)] {
            let (mut scheduler, pid) = receiver();
            let alias = scheduler.kernel.state.mint_ref();
            assert!(
                scheduler
                    .kernel
                    .state
                    .insert_priority_alias(alias.clone(), pid.clone())
            );
            let port = scheduler
                .kernel
                .state
                .identity_domain()
                .mint_port(1)
                .unwrap();
            if deferred_first {
                assert!(matches!(
                    scheduler.kernel.install_selected_http_delivery(
                        &pid,
                        dreamvm_resources::http_delivery::HttpParsed::Error(vec![b'x'; 300]),
                        dreamvm_resources::socket_delivery::SocketIdentity::Port(port.clone()),
                        dreamvm_resources::socket_delivery::SocketKind::Tcp,
                        true,
                    ),
                    SelectedSocketDataAdmission::Installed
                ));
            }
            let recipe = dreamvm_process::ResidentOwnedSendPayload::from_owned_message(
                dreamvm_term::OwnedTerm::portable_small(73).unwrap(),
            )
            .into_alias_signal_with_storage(
                alias,
                dreamvm_resources::SelectedMessageFrom::Process(pid.clone()),
                true,
                Vec::with_capacity(1),
            );
            let delivery = scheduler
                .kernel
                .state
                .prepare_resident_delivery_route(&pid)
                .unwrap()
                .unwrap()
                .prepare_signal_recipe(recipe)
                .unwrap_or_else(|_| panic!("the exact self alias reserves its arrival"));
            scheduler.kernel.with_resident_owner(|owner| {
                assert!(
                    dreamvm_process::commit_prepared_resident_signal_delivery(owner, delivery)
                        .unwrap()
                );
            });
            if !deferred_first {
                assert!(matches!(
                    scheduler.kernel.drain_selected_resident_staging(&pid, None),
                    ResidentStagedDrainOutcome::SignalBoundary {
                        retirement_incident: false
                    }
                ));
                assert!(matches!(
                    scheduler.kernel.install_selected_http_delivery(
                        &pid,
                        dreamvm_resources::http_delivery::HttpParsed::Error(vec![b'x'; 300]),
                        dreamvm_resources::socket_delivery::SocketIdentity::Port(port),
                        dreamvm_resources::socket_delivery::SocketKind::Tcp,
                        true,
                    ),
                    SelectedSocketDataAdmission::Installed
                ));
            }
            let mut lease = scheduler.kernel.residents.lease_pid(&pid).unwrap().unwrap();
            let fetch = lease
                .with_active_beam(|scope| {
                    let (_, _, _, mut resident) = scope.into_parts();
                    resident.begin_inbox_fetch(ResidentInboxFetchKind::Free)
                })
                .unwrap();
            lease.restore_origin().unwrap();
            if matches!(fetch, ResidentInboxFetchStep::Service { charge: false }) {
                assert!(matches!(
                    scheduler
                        .kernel
                        .drain_selected_resident_staging_with_intent(
                            &pid,
                            None,
                            ResidentStagedDrainIntent::RequiredInboxPrefix,
                            None,
                            None,
                        ),
                    ResidentStagedDrainOutcome::Drained {
                        retirement_incident: false
                    }
                ));
                assert!(scheduler.kernel.complete_required_inbox_prefix(&pid));
            } else {
                assert_eq!(fetch, ResidentInboxFetchStep::Complete { charge: false });
            }
            let mut lease = scheduler.kernel.residents.lease_pid(&pid).unwrap().unwrap();
            lease
                .with_active_beam(|scope| {
                    let (_, _, _, mut resident) = scope.into_parts();
                    if retained_alias {
                        assert!(matches!(
                            resident
                                .process_mut()
                                .admit_next_resident_signal_fold(false),
                            dreamvm_process::ResidentSignalFoldAdmission::Accepted(_)
                        ));
                    }
                    assert!(resident.process().has_deferred_message_builders());
                    assert!(!resident.prepare_self_snapshot());
                    assert!(
                        !resident.self_snapshot_prefix(),
                        "self aliases use the private deferred selector"
                    );
                })
                .unwrap();
            lease.restore_origin().unwrap();
            let late = scheduler
                .kernel
                .state
                .prepare_resident_delivery_route(&pid)
                .unwrap()
                .unwrap()
                .prepare_dist_unlink_ack(pid.clone(), 9)
                .unwrap_or_else(|_| panic!("the later suffix remains accepted"));
            scheduler.kernel.with_resident_owner(|owner| {
                assert!(
                    dreamvm_process::commit_prepared_resident_signal_delivery(owner, late).unwrap()
                );
            });
            let mut completed = false;
            for _ in 0..16 {
                scheduler
                    .kernel
                    .drain_native_process_signals_without_service(&pid);
                if scheduler.kernel.complete_required_inbox_prefix(&pid) {
                    completed = true;
                    break;
                }
            }
            assert!(
                completed,
                "the captured alias and bounded deferred source both settle"
            );
            let mut lease = scheduler.kernel.residents.lease_pid(&pid).unwrap().unwrap();
            lease
                .with_active_beam(|scope| {
                    let (_, _, _, mut resident) = scope.into_parts();
                    assert!(!resident.process().has_deferred_message_builders());
                    assert!(!resident.process().has_pending_signals());
                    assert_eq!(resident.process().inbox.inner_message_count(), 3);
                    {
                        // Inspect through the public BEAM receive installer while
                        // the inbox retains its root and no collection can run.
                        let proof = dreamvm_term::execution_word_proof();
                        let mut selected = proof.nil();
                        resident
                            .process()
                            .inbox
                            .install_current_resident_receive_candidate(&mut selected)
                            .unwrap()
                            .expect("the priority alias remains the first candidate");
                        assert_eq!(selected, proof.small(73).unwrap());
                    }
                    for _ in 0..2 {
                        assert!(
                            resident.prepare_self_snapshot(),
                            "reuse the completed Free receipt"
                        );
                    }
                    let owner = resident.process_mut().take_arrival_owner_claim().unwrap();
                    assert_eq!(
                        owner.pending_len(),
                        1,
                        "the later suffix is never recaptured"
                    );
                    resident.process_mut().restore_arrival_owner_claim(owner);
                    assert!(resident.acknowledge_current_inbox_fetch(ResidentInboxFetchKind::Free));
                })
                .unwrap();
            lease.restore_origin().unwrap();
        }
    }

    #[test]
    fn self_snapshot_builds_only_inner_data_and_retains_its_free_fetch_on_retry() {
        use dreamvm_process::ResidentInboxFetchKind;
        for behind_control in [false, true] {
            let (mut scheduler, pid) = receiver();
            let port = scheduler
                .kernel
                .state
                .identity_domain()
                .mint_port(1)
                .unwrap();
            if behind_control {
                scheduler.kernel.with_resident_mut(&pid, |process| {
                    process
                        .inbox
                        .push_signal(dreamvm_process::Signal::UnlinkAck {
                            from: pid.clone(),
                            id: 1,
                        })
                });
            }
            assert!(matches!(
                scheduler.kernel.install_selected_http_delivery(
                    &pid,
                    dreamvm_resources::http_delivery::HttpParsed::Error(vec![b'x'; 300]),
                    dreamvm_resources::socket_delivery::SocketIdentity::Port(port),
                    dreamvm_resources::socket_delivery::SocketKind::Tcp,
                    true,
                ),
                SelectedSocketDataAdmission::Installed
            ));
            let mut lease = scheduler.kernel.residents.lease_pid(&pid).unwrap().unwrap();
            lease
                .with_active_beam(|scope| {
                    let (_, _, _, mut resident) = scope.into_parts();
                    if !behind_control {
                        assert_eq!(
                            resident.begin_inbox_fetch(ResidentInboxFetchKind::Free),
                            dreamvm_process::ResidentInboxFetchStep::Complete { charge: false }
                        );
                        resident.process_mut().inbox.push_signal(
                            dreamvm_process::Signal::UnlinkAck {
                                from: pid.clone(),
                                id: 1,
                            },
                        );
                    }
                    assert_eq!(resident.prepare_self_snapshot(), behind_control);
                    assert_eq!(resident.self_snapshot_prefix(), !behind_control);
                })
                .unwrap();
            lease.restore_origin().unwrap();
            let late = scheduler
                .kernel
                .state
                .prepare_resident_delivery_route(&pid)
                .unwrap()
                .unwrap()
                .prepare_dist_unlink_ack(pid.clone(), 2)
                .unwrap_or_else(|_| panic!("retain the later accepted suffix"));
            scheduler.kernel.with_resident_owner(|owner| {
                dreamvm_process::commit_prepared_resident_signal_delivery(owner, late).unwrap();
            });
            if !behind_control {
                let mut completed = false;
                for _ in 0..8 {
                    scheduler
                        .kernel
                        .drain_native_process_signals_without_service(&pid);
                    if scheduler.kernel.complete_required_inbox_prefix(&pid) {
                        completed = true;
                        break;
                    }
                }
                assert!(completed, "the original bounded data builder must settle");
            }
            let mut lease = scheduler.kernel.residents.lease_pid(&pid).unwrap().unwrap();
            lease
                .with_active_beam(|scope| {
                    let (_, _, _, mut resident) = scope.into_parts();
                    for _ in 0..2 {
                        assert!(
                            resident.prepare_self_snapshot(),
                            "a refused result build reuses its original completed fetch"
                        );
                        assert_eq!(
                            resident.process().inbox.inner_message_count(),
                            if behind_control { 0 } else { 2 }
                        );
                    }
                    assert_eq!(
                        resident.process().has_deferred_message_builders(),
                        behind_control
                    );
                    assert!(
                        matches!(
                            resident.process().inbox.signal_iter().next(),
                            Some(dreamvm_process::Signal::UnlinkAck { id: 1, .. })
                        ),
                        "self inspection does not fold the actual control"
                    );
                    let owner = resident.process_mut().take_arrival_owner_claim().unwrap();
                    assert_eq!(
                        owner.pending_len(),
                        1,
                        "later accepted control remains outside the original snapshot"
                    );
                    resident.process_mut().restore_arrival_owner_claim(owner);
                    assert!(resident.acknowledge_current_inbox_fetch(ResidentInboxFetchKind::Free));
                })
                .unwrap();
            lease.restore_origin().unwrap();
        }
    }
}
