//! run_one, the drive_*_beam* slots, limits and pending traps.

use crate::process_kernel::*;

impl ProcessKernel {
    /// Dequeue and drive one exact production BEAM resident lease.
    ///
    /// The Store owns both task selection and queue membership. The fresh
    /// callback scope joins its withdrawn task with the same current process,
    /// resident peers, and ProcessState. The caller returns only an owned
    /// disposition, after which this method consumes the lease exactly once.
    #[cfg(all(feature = "beam", test))]
    pub(crate) fn drive_next_beam<R>(
        &mut self,
        online_count: usize,
        dist_buf_busy_limit: &std::sync::atomic::AtomicU64,
        run: impl for<'scope> FnOnce(ActiveBeamKernelScope<'scope>) -> R,
    ) -> Result<Option<DrivenBeam<R>>, ResidentSeatError> {
        self.drive_selected_beam(
            None,
            online_count,
            None,
            false,
            &Cell::new(false),
            dist_buf_busy_limit,
            None,
            run,
            |_, _, _| {},
        )
    }

    #[cfg(feature = "beam")]
    pub(crate) fn drive_native_local_call(
        &mut self,
        pid: &DreamPid,
        address: crate::resident_store::ResidentAddress,
        environment: &Arc<crate::Environment>,
        request: dreamvm_interp::NativeLocalCallEntryRequest,
        zero_charge_lexical_root_admissions: &mut usize,
    ) -> Result<NativeStepOutcome, ResidentSeatError> {
        assert_ne!(
            request.entry_mode(),
            dreamvm_interp::NativeLocalCallEntryMode::Direct,
            "Direct entry has only its in-slot Dispatcher consumer"
        );
        let executor = environment
            .native_executor
            .as_deref()
            .expect("native nomination requires the paired execution consumer");
        let Some(mut lease) = self.residents.lease_exact(pid, address)? else {
            return Err(ResidentSeatError::AdmissionMismatch);
        };
        if !lease.origin_is_queued()
            || !matches!(
                lease.process().status,
                ProcessStatus::Running | ProcessStatus::Runnable
            )
        {
            lease.restore_origin()?;
            return Err(ResidentSeatError::AdmissionMismatch);
        }
        let returned = request.is_return_resume();
        let continuation = if returned {
            lease
                .with_active_beam_state(|scope| {
                    let (task, _encode_fenced, _resident) = scope.into_parts();
                    task.parked_native_callers
                        .iter()
                        .rposition(|control| control.matches(&request))
                        .and_then(|index| task.parked_native_callers.remove(index).take())
                })
                .expect("native return retains its BEAM resident")
        } else {
            None
        };
        let capsule = crate::SelectedNativeRunLease::new(
            lease,
            Arc::clone(environment),
            self.state.term_domain_lease(),
            self.state.identity_domain(),
            zero_charge_lexical_root_admissions,
        );
        let result = match continuation {
            Some(continuation) if returned => {
                drop(request);
                continuation.resume(capsule)
            }
            None if returned => {
                drop(request);
                crate::SelectedNativeRunResult::new(
                    capsule,
                    crate::SelectedNativeOutcome::ContinueBytecode,
                )
            }
            None => executor.enter(capsule, request),
            _ => unreachable!("one cold native entry or returned caller owns this lease"),
        };
        let (mut lease, outcome) = result.into_parts();
        let outcome = lease
            .with_active_beam_state(|scope| {
                let (task, _encode_fenced, _resident) = scope.into_parts();
                assert!(task.pending_native_execution.is_none());
                match outcome {
                    crate::SelectedNativeOutcome::Yield(continuation) => {
                        task.pending_native_execution = Some(continuation);
                        // The caller settles this yield through ordinary schedule-out.
                        // Its control remains in Task until the next real slot.
                        NativeStepOutcome::Yield
                    }
                    crate::SelectedNativeOutcome::ParkExternal(control) => {
                        assert!(
                            task.parked_native_callers.len()
                                < task.parked_native_callers.capacity()
                        );
                        task.parked_native_callers.push(control);
                        NativeStepOutcome::ContinueBytecode
                    }
                    crate::SelectedNativeOutcome::Pending(error) => {
                        NativeStepOutcome::Pending(error)
                    }
                    #[cfg(feature = "scoped-transaction-jit")]
                    crate::SelectedNativeOutcome::Transaction(outcome) => outcome.into_step(),
                    crate::SelectedNativeOutcome::FrameworkPanic { payload, displaced } => {
                        NativeStepOutcome::FrameworkPanic { payload, displaced }
                    }
                    crate::SelectedNativeOutcome::Return(request) => {
                        match task.interp.install_native_term_return(request) {
                            Ok(()) => NativeStepOutcome::ContinueBytecode,
                            Err(_request) => NativeStepOutcome::ProtocolFailure { displaced: None },
                        }
                    }
                    crate::SelectedNativeOutcome::ContinueBytecode => {
                        NativeStepOutcome::ContinueBytecode
                    }
                    crate::SelectedNativeOutcome::ProtocolFailure { displaced } => {
                        NativeStepOutcome::ProtocolFailure { displaced }
                    }
                }
            })
            .expect("native execution returns the original BEAM lease");
        lease.restore_origin()?;
        Ok(outcome)
    }

    #[cfg(feature = "beam")]
    #[cfg(test)]
    pub(crate) fn drive_next_beam_slot<R>(
        &mut self,
        online_count: usize,
        restore_origin: &Cell<bool>,
        dist_buf_busy_limit: &std::sync::atomic::AtomicU64,
        native_executor: Option<&dyn crate::SelectedNativeExecutor>,
        run: impl for<'scope> FnOnce(ActiveBeamKernelScope<'scope>) -> R,
        halt_cleanup: impl FnOnce(&mut Self, &DreamPid, &mut SelectedResidentHalt),
    ) -> Result<Option<DrivenBeam<R>>, ResidentSeatError> {
        self.drive_selected_beam(
            None,
            online_count,
            None,
            false,
            restore_origin,
            dist_buf_busy_limit,
            native_executor,
            run,
            halt_cleanup,
        )
    }

    #[cfg(feature = "beam")]
    #[allow(
        clippy::too_many_arguments,
        reason = "original runtime owner and slot lenders stay separate"
    )]
    pub(crate) fn drive_next_beam_slot_in_runtime<R>(
        &mut self,
        runtime_owner: &dreamvm_term::VmIdentityRuntimeOwner,
        online_count: usize,
        restore_origin: &Cell<bool>,
        dist_buf_busy_limit: &std::sync::atomic::AtomicU64,
        native_executor: Option<&dyn crate::SelectedNativeExecutor>,
        run: impl for<'scope> FnOnce(ActiveBeamKernelScope<'scope>) -> R,
        halt_cleanup: impl FnOnce(&mut Self, &DreamPid, &mut SelectedResidentHalt),
    ) -> Result<Option<DrivenBeam<R>>, ResidentSeatError> {
        self.drive_selected_beam(
            Some(runtime_owner),
            online_count,
            None,
            false,
            restore_origin,
            dist_buf_busy_limit,
            native_executor,
            run,
            halt_cleanup,
        )
    }

    /// Continue a cleanup-only interruption of this exact selected owner.
    /// The caller retains scalar slot accounting only; the prior RunLease has
    /// been restored before arbitrary source retirement runs.
    #[cfg(feature = "beam")]
    #[allow(
        clippy::too_many_arguments,
        reason = "exact slot identity and original accounting lenders remain separate from callbacks"
    )]
    #[cfg(test)]
    pub(crate) fn drive_same_beam_slot<R>(
        &mut self,
        online_count: usize,
        pid: &DreamPid,
        address: crate::resident_store::ResidentAddress,
        restore_origin: &Cell<bool>,
        dist_buf_busy_limit: &std::sync::atomic::AtomicU64,
        native_executor: Option<&dyn crate::SelectedNativeExecutor>,
        run: impl for<'scope> FnOnce(ActiveBeamKernelScope<'scope>) -> R,
        halt_cleanup: impl FnOnce(&mut Self, &DreamPid, &mut SelectedResidentHalt),
    ) -> Result<Option<DrivenBeam<R>>, ResidentSeatError> {
        self.drive_selected_beam(
            None,
            online_count,
            Some((pid, address)),
            false,
            restore_origin,
            dist_buf_busy_limit,
            native_executor,
            run,
            halt_cleanup,
        )
    }

    #[cfg(feature = "beam")]
    #[allow(
        clippy::too_many_arguments,
        reason = "original runtime owner and slot lenders stay separate"
    )]
    pub(crate) fn drive_same_beam_slot_in_runtime<R>(
        &mut self,
        runtime_owner: &dreamvm_term::VmIdentityRuntimeOwner,
        online_count: usize,
        pid: &DreamPid,
        address: crate::resident_store::ResidentAddress,
        restore_origin: &Cell<bool>,
        dist_buf_busy_limit: &std::sync::atomic::AtomicU64,
        native_executor: Option<&dyn crate::SelectedNativeExecutor>,
        run: impl for<'scope> FnOnce(ActiveBeamKernelScope<'scope>) -> R,
        halt_cleanup: impl FnOnce(&mut Self, &DreamPid, &mut SelectedResidentHalt),
    ) -> Result<Option<DrivenBeam<R>>, ResidentSeatError> {
        self.drive_selected_beam(
            Some(runtime_owner),
            online_count,
            Some((pid, address)),
            false,
            restore_origin,
            dist_buf_busy_limit,
            native_executor,
            run,
            halt_cleanup,
        )
    }

    #[cfg(feature = "beam")]
    #[allow(
        clippy::too_many_arguments,
        reason = "one selected owner drive joins exact slot accounting and original cleanup callbacks"
    )]
    pub(crate) fn drive_selected_beam<R>(
        &mut self,
        runtime_owner: Option<&dreamvm_term::VmIdentityRuntimeOwner>,
        online_count: usize,
        exact: Option<(&DreamPid, crate::resident_store::ResidentAddress)>,
        trace_lifecycle_progress: bool,
        restore_origin: &Cell<bool>,
        dist_buf_busy_limit: &std::sync::atomic::AtomicU64,
        native_executor: Option<&dyn crate::SelectedNativeExecutor>,
        run: impl for<'scope> FnOnce(ActiveBeamKernelScope<'scope>) -> R,
        halt_cleanup: impl FnOnce(&mut Self, &DreamPid, &mut SelectedResidentHalt),
    ) -> Result<Option<DrivenBeam<R>>, ResidentSeatError> {
        let capture_directory = self.state().pid_directory_handle();
        let Self {
            state,
            residents,
            shutdown_authority: _,
            services,
            atom_table: _,
            host_op_tx,
            host_op_rx: _,
            peeked_trusted_host_op: _,
            host_op_router,
            bounded_tx: _,
            bounded_rx: _,
            external_ingress_active,
            #[cfg(feature = "beam")]
                quiescence_wake: _,
            pending_quiescence_acks: _,

            pending_selected_timer_delivery,
            scratch_build_heap: _,
            gc_scratch,
            #[cfg(feature = "beam")]
            pending_selected_off_vm_call,
            #[cfg(feature = "beam")]
            pending_selected_off_vm_send,
            pending_selected_host_relationship,
            #[cfg(feature = "beam")]
                prepared_selected_native_timers: _,
            #[cfg(feature = "beam")]
                selected_native_timer_owners: _,
            #[cfg(feature = "beam")]
            pending_selected_off_vm_eval,
            #[cfg(feature = "beam")]
                pending_selected_receive_traces: _,
            query_tx,
            query_rx: _,
            #[cfg(feature = "beam")]
            query_router,
            #[cfg(feature = "beam")]
            beam_birth_routes,
            #[cfg(feature = "beam")]
            beam_birth_cursor,
            #[cfg(feature = "beam")]
            online_transitions,
            #[cfg(feature = "beam")]
            migration_home,
            #[cfg(feature = "beam")]
                dist_outbox_publisher: _,
            spawn_child_tx: _,
            spawn_child_rx: _,
            #[cfg(feature = "beam")]
            retained_spawn_child_request,
            host_attachments,
            #[cfg(feature = "beam")]
                file_device_service: _,
            fibers,
            #[cfg(all(test, feature = "beam"))]
                native_gc_owner_proof_checks: _,
            eval_pending: _,
            live_node,
            external_ingress_notify,
            scheduler_doorbell,
            reply_scope,
            resource_owner_registry: _,
            #[cfg(feature = "native-processes")]
                gc_accounting: _,
            #[cfg(feature = "beam")]
            vm_registries,
            #[cfg(feature = "beam")]
            persistent_term_table,
            #[cfg(feature = "beam")]
            code_server,
            literal_release_queue: _,

            exclusive_trace_probe: _,
            selected_tracer_runtime,
            selected_ingress_gate,
        } = self;
        let classic_datagram_home = LazyHostOpSender {
            capture: HostOpSenderCapture {
                tx: host_op_tx,
                notify: external_ingress_notify,
                doorbell: scheduler_doorbell.as_ref(),
                reply_scope,
                live_node,
                directory: capture_directory,
                ingress_gate: selected_ingress_gate,
                vm_registries: vm_registries.as_deref(),
            },
            sender: std::cell::OnceCell::new(),
        };
        residents.claim_current_thread()?;
        let Some(mut lease) = (match exact {
            Some((pid, address)) => residents.lease_exact(pid, address)?,
            None if trace_lifecycle_progress => residents.dequeue_trace_lifecycle_progress()?,
            None => residents.dequeue_online(online_count)?,
        }) else {
            return Ok(None);
        };
        // Exact restoration finishes the already-open slot's cleanup and
        // settlement receipts. Binding suspension starts at the next slot.
        if exact.is_none()
            && !trace_lifecycle_progress
            && lease
                .process()
                .scheduler_binding()
                .is_some_and(|home| home > online_count)
        {
            lease.restore_origin()?;
            return Ok(None);
        }
        if exact.is_some()
            && (!lease.origin_is_queued()
                || !matches!(
                    lease.process().status,
                    ProcessStatus::Running | ProcessStatus::Runnable
                ))
        {
            lease.restore_origin()?;
            return Ok(None);
        }
        let mut terminal = None;
        let mut arrival_retirement = None;
        let driven = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            lease.with_active_beam_owner(runtime_owner, |scope| {
                let (task, heap_scope, store_roots, resident) = scope.into_parts();
                let slot_requests = resident.slot_requests();

                let context = ResidentCallbackContext {
                    state,
                    residents: ResidentAccess::Current(resident),
                    current_disposition: &Cell::new(CurrentLeaseDisposition::Restore),
                    pending_selected_timer_delivery: Some(pending_selected_timer_delivery),
                };
                run(ActiveBeamKernelScope {
                    task,
                    gc_scratch,

                    heap_scope,
                    resident: ActiveBeamKernelResidentScope {
                        native_executor,
                        arrival_retirement: Some(&mut arrival_retirement),
                        port_birth_trace_head: Some(pending_selected_host_relationship),
                        native_quiet_pending: Some(NativeSelectedPendingWork {
                            relationship: None,
                            off_vm_call: pending_selected_off_vm_call,
                            off_vm_send: pending_selected_off_vm_send,
                            off_vm_eval: pending_selected_off_vm_eval,
                            retained_spawn_child: retained_spawn_child_request,
                            online_transitions: None,
                            migration_home: None,
                        }),
                        tracer_scheduler_id: selected_tracer_runtime.as_ref().map(|(_, id)| *id),
                        tracer_runtime: selected_tracer_runtime
                            .as_ref()
                            .map(|(context, _)| context.as_ref()),
                        dist_buf_busy_limit: Some(dist_buf_busy_limit),
                        query_router: query_router.as_ref(),
                        beam_birth_routes: beam_birth_routes.as_ref(),
                        beam_birth_cursor,
                        online_transitions: online_transitions.as_ref(),
                        migration_home: migration_home.as_deref_mut(),

                        classic_datagram_home: Some(classic_datagram_home),
                        monitor_ingress_active: Some(external_ingress_active),
                        host_op_router: host_op_router.as_ref(),
                        query_sender: query_tx,

                        query_wake: external_ingress_notify,
                        context,
                        slot_requests,
                        store_roots,
                        services,
                        hosts: host_attachments,
                        fibers,

                        vm_registries: vm_registries.as_deref(),

                        persistent_term_table: persistent_term_table.as_deref(),
                        code_server: code_server.as_deref(),
                        terminal: &mut terminal,
                    },
                })
            })
        }));
        let driven = match retire_selected_send_values(arrival_retirement.take()) {
            None => driven,
            Some(incident) => match driven {
                Err(first) => {
                    crate::host_attachment::retire_panic_contained(incident);
                    Err(first)
                }
                Ok(_) => Err(incident),
            },
        };
        let value = match driven {
            Ok(Ok(value)) => value,
            Ok(Err(kind)) => {
                panic!(
                    "only active BEAM residents may enter Store run lanes: {:?} is {kind:?}",
                    lease.process().pid
                )
            }
            Err(first_panic) => {
                match terminal {
                    Some(PreparedBeamTerminal::Selected(selected)) => {
                        park_selected_owner_exit_on_lease(lease, selected, false, None, 0, 0);
                    }
                    Some(PreparedBeamTerminal::Halt(mut halt)) => {
                        // Physical halt close runs after restoration even if the
                        // active scope unwound. Keep the original incident first.
                        let mut first = Some(first_panic);
                        retain_first_panic(
                            halt.record.holder_drop_panic.take().map_or(Ok(()), Err),
                            &mut first,
                        );
                        halt.record.holder_drop_panic = first;
                        halt.record.absorb_holder_drop_panic = false;
                        lease.finish_parked();
                        self.finish_beam_halt_after_lease(halt, halt_cleanup);
                        unreachable!("halt close resumes its retained first incident")
                    }
                    None => drop(lease),
                }
                std::panic::resume_unwind(first_panic);
            }
        };

        if restore_origin.get() {
            assert!(
                terminal.is_none(),
                "cleanup cannot bypass a selected terminal"
            );
            lease.restore_origin()?;
            return Ok(Some(DrivenBeam {
                value,
                prepared_terminal: None,
                owner_exit_retry_delay_ms: None,
            }));
        }
        let terminal = match terminal {
            Some(PreparedBeamTerminal::Halt(halt)) => {
                lease.finish_parked();
                self.finish_beam_halt_after_lease(halt, halt_cleanup);
                return Ok(Some(DrivenBeam {
                    value,
                    prepared_terminal: None,
                    owner_exit_retry_delay_ms: None,
                }));
            }
            other => other,
        };
        if let Some(PreparedBeamTerminal::Selected(mut selected)) = terminal {
            if !selected.prepared.selected_prefix_drained {
                let attempt = 1;
                let delay = selected_owner_exit_retry_delay_ms(attempt);
                park_selected_owner_exit_on_lease(
                    lease,
                    selected,
                    false,
                    None,
                    attempt,
                    dreamvm_timer::now_ms().saturating_add(delay),
                );
                return Ok(Some(DrivenBeam {
                    value,
                    prepared_terminal: None,
                    owner_exit_retry_delay_ms: Some(delay),
                }));
            }
            let retry = selected
                .retry
                .take()
                .expect("an active selected exit retains its reserved retry index");
            let mut claim = PendingSelectedOwnerExitClaim {
                lease: Some(lease),
                pending: None,
                reason: None,
                work: Some(ClaimedSelectedOwnerExitWork::Prepare {
                    selected: Some(selected),
                    containment: false,
                    pending_work_overflow: None,
                    attempt: 0,
                    retry_not_before_ms: 0,
                }),
                retry: Some(retry),
                post_close: None,
                post_prepared: None,
                detach_retirement: None,
                #[cfg(feature = "beam")]
                native_apply_ack: None,
            };
            let mut advance = advance_claimed_selected_owner_exit(
                state,
                host_attachments,
                fibers,
                &mut claim,
                false,
            );
            if matches!(
                advance,
                ClaimedSelectedOwnerExitAdvance::Rejected(
                    SelectedOwnerExitPrepareDisposition::Capacity
                        | SelectedOwnerExitPrepareDisposition::Invariant
                )
            ) {
                let ClaimedSelectedOwnerExitAdvance::Rejected(disposition) = &advance else {
                    unreachable!("the selected exit was rejected")
                };
                if arm_claimed_owner_exit_containment_retry(&mut claim, *disposition) {
                    advance = advance_claimed_selected_owner_exit(
                        state,
                        host_attachments,
                        fibers,
                        &mut claim,
                        true,
                    );
                }
            }
            return match advance {
                ClaimedSelectedOwnerExitAdvance::Prepared
                | ClaimedSelectedOwnerExitAdvance::Contained => Ok(Some(DrivenBeam {
                    value,
                    prepared_terminal: Some(claim.commit_prepared()),
                    owner_exit_retry_delay_ms: None,
                })),
                ClaimedSelectedOwnerExitAdvance::Deferred => {
                    claim.commit_deferred();
                    Ok(Some(DrivenBeam {
                        value,
                        prepared_terminal: None,
                        owner_exit_retry_delay_ms: None,
                    }))
                }
                ClaimedSelectedOwnerExitAdvance::Rejected(_) => {
                    let attempt = 1;
                    let delay = selected_owner_exit_retry_delay_ms(attempt);
                    claim.repark_selected(attempt, dreamvm_timer::now_ms().saturating_add(delay));
                    drop(claim);
                    Ok(Some(DrivenBeam {
                        value,
                        prepared_terminal: None,
                        owner_exit_retry_delay_ms: Some(delay),
                    }))
                }
            };
        }
        match lease.process().status {
            ProcessStatus::Runnable | ProcessStatus::Running => {
                assert!(
                    lease.finish_queued(false),
                    "only an active BEAM resident reaches the interpreter disposition"
                );
            }
            ProcessStatus::Waiting
            | ProcessStatus::TrapWaiting
            | ProcessStatus::Hibernated
            | ProcessStatus::Suspended
            | ProcessStatus::Exiting(_) => lease.finish_parked(),
            ProcessStatus::Created => {
                panic!("a private Created resident cannot enter a production run lane")
            }
            ProcessStatus::Exited => {
                panic!("an Exited BEAM resident must carry its prepared terminal")
            }
        }
        Ok(Some(DrivenBeam {
            value,

            prepared_terminal: None,

            owner_exit_retry_delay_ms: None,
        }))
    }

    /// Split state and Store from lifetime-bound native-owner absence evidence.
    ///
    /// The exhaustive kernel projection is a compile-time tripwire: adding a
    /// new execution-owner registry requires deciding whether it blocks GC
    /// before either taskless or interpreter-task authority can be minted.
    #[cfg(feature = "beam")]
    pub(crate) fn split_resident_gc_owner(
        &mut self,
        pid: &DreamPid,
    ) -> Result<
        (
            &mut ProcessState,
            &mut ResidentStore,
            NativeOwnerAbsence<'_>,
        ),
        TasklessGcBlock,
    > {
        self.split_resident_gc_owner_with_scratch(pid)
            .map(|(state, residents, absence, _scratch)| (state, residents, absence))
    }

    #[cfg(feature = "beam")]
    pub(crate) fn split_resident_gc_owner_with_scratch(
        &mut self,
        pid: &DreamPid,
    ) -> Result<
        (
            &mut ProcessState,
            &mut ResidentStore,
            NativeOwnerAbsence<'_>,
            &mut dreamvm_gc::ProcessGcScratch,
        ),
        TasklessGcBlock,
    > {
        let Self {
            state,
            residents,
            shutdown_authority: _,
            services: _services,
            atom_table: _atom_table,
            host_op_tx: _host_op_tx,
            host_op_rx: _host_op_rx,
            peeked_trusted_host_op: _,
            host_op_router: _host_op_router,
            bounded_tx: _bounded_tx,
            bounded_rx: _bounded_rx,
            external_ingress_active: _external_ingress_active,
            quiescence_wake: _quiescence_wake,
            pending_quiescence_acks: _pending_quiescence_acks,

            pending_selected_timer_delivery: _pending_selected_timer_delivery,
            scratch_build_heap: _,
            gc_scratch,
            #[cfg(feature = "beam")]
                pending_selected_off_vm_call: _pending_selected_off_vm_call,
            #[cfg(feature = "beam")]
                pending_selected_off_vm_send: _pending_selected_off_vm_send,
            pending_selected_host_relationship: _,
            #[cfg(feature = "beam")]
                prepared_selected_native_timers: _prepared_selected_native_timers,
            #[cfg(feature = "beam")]
                selected_native_timer_owners: _selected_native_timer_owners,
            #[cfg(feature = "beam")]
                pending_selected_off_vm_eval: _pending_selected_off_vm_eval,
            #[cfg(feature = "beam")]
                pending_selected_receive_traces: _pending_selected_receive_traces,
            query_tx: _query_tx,
            query_rx: _query_rx,
            query_router: _query_router,
            spawn_child_tx: _spawn_child_tx,
            spawn_child_rx: _spawn_child_rx,
            host_attachments,
            file_device_service: _file_device_service,
            fibers,
            #[cfg(all(test, feature = "beam"))]
            native_gc_owner_proof_checks,
            eval_pending: _eval_pending,
            live_node: _live_node,
            external_ingress_notify: _external_ingress_notify,
            scheduler_doorbell: _,
            reply_scope: _reply_scope,
            resource_owner_registry: _resource_owner_registry,
            gc_accounting: _gc_accounting,

            vm_registries: _vm_registries,

            persistent_term_table: _persistent_term_table,
            #[cfg(feature = "beam")]
                code_server: _,

            exclusive_trace_probe: _,
            selected_tracer_runtime: _,
            selected_ingress_gate: _,
            #[cfg(feature = "beam")]
                beam_birth_routes: _,
            beam_birth_cursor: _,
            #[cfg(feature = "beam")]
                online_transitions: _,
            #[cfg(feature = "beam")]
                migration_home: _,
            #[cfg(feature = "beam")]
                dist_outbox_publisher: _,
            #[cfg(feature = "beam")]
                retained_spawn_child_request: _,
            literal_release_queue: _,
        } = self;
        #[cfg(all(test, feature = "beam"))]
        {
            *native_gc_owner_proof_checks = native_gc_owner_proof_checks.saturating_add(1);
        }
        let _: fn(&mut NativeFiberRegistry) = NativeFiberRegistry::assert_gc_field_contract;
        if fibers.contains(pid) {
            return Err(TasklessGcBlock::NativeFiber);
        }
        if host_attachments.contains(pid) {
            return Err(TasklessGcBlock::RustHost);
        }
        Ok((
            state,
            residents,
            NativeOwnerAbsence {
                host_attachments,
                fibers,
            },
            gc_scratch,
        ))
    }

    #[cfg(feature = "beam")]
    pub(crate) fn schedule_retry_is_live(
        &self,
        pid: &DreamPid,
        generation: Option<dreamvm_process::DirectoryGeneration>,
        operation: dreamvm_trace::registry::SelectedScheduleTraceOperation,
    ) -> bool {
        let Some(generation) = generation else {
            return true;
        };
        if operation == dreamvm_trace::registry::SelectedScheduleTraceOperation::InExiting {
            return self
                .residents
                .pending_owner_exit_schedule_state(pid)
                .is_some_and(|(actual, _, complete)| actual == generation && !complete);
        }
        self.state.pid_directory_handle().directory_generation(pid) == Some(generation)
            && self.with_beam_task(pid, |_| ()).is_some()
            && self
                .with_resident(pid, |process| {
                    matches!(
                        process.status,
                        dreamvm_process::ProcessStatus::Runnable
                            | dreamvm_process::ProcessStatus::Running
                    )
                })
                .unwrap_or(false)
    }

    /// Record the published in edge only on its exact still-admitted task.
    #[cfg(feature = "beam")]
    pub(crate) fn finish_schedule_in_retry(&mut self, event: &PendingSelectedScheduleTrace) {
        let Some(generation) = event.resume_generation else {
            return;
        };
        if event.operation == dreamvm_trace::registry::SelectedScheduleTraceOperation::InExiting {
            self.residents
                .set_pending_owner_exit_schedule_entry(&event.tracee, generation, true);
            return;
        }
        if self
            .state
            .pid_directory_handle()
            .directory_generation(&event.tracee)
            != Some(generation)
        {
            return;
        }
        self.with_beam_task_mut(&event.tracee, |task| {
            task.pending_schedule_in = Some(generation);
        });
    }

    #[cfg(all(feature = "beam", feature = "fault-inject"))]
    pub(crate) fn set_nif_init_cursor_reservation_fault(&self) {
        TEST_NIF_INIT_CURSOR_RESERVATION_REFUSAL.with(|pending| pending.set(true));
    }

    /// Nearest scheduler-owned deadline across process timers and owner-exit
    /// retries.
    ///
    /// The retry holder is resident-store state rather than a process timer,
    /// but idle parking and virtual-clock compression must observe both through
    /// one scalar authority or a short owner-exit retry can hide behind a much
    /// later receive timer.
    pub(crate) fn next_scheduler_deadline(&mut self) -> Option<u64> {
        let process = self.state.next_timer_deadline();
        let owner_exit = self.residents.pending_owner_exit_earliest_deadline();
        let service = self.residents.pending_service_earliest_deadline();
        let fired_head = self
            .pending_selected_timer_delivery
            .is_some()
            .then(dreamvm_timer::now_ms);
        process
            .into_iter()
            .chain(owner_exit)
            .chain(service)
            .chain(fired_head)
            .min()
    }

    #[cfg(feature = "beam")]
    pub(crate) fn pending_work_limited_rust_host_pids(&self) -> Vec<DreamPid> {
        self.pending_work_limited_pids()
            .into_iter()
            .filter_map(|pid| {
                (self.host_attachments.contains(&pid)
                    && self
                        .residents
                        .resident_pid_if_alive(&pid, false)
                        .ok()
                        .flatten()
                        .is_some())
                .then_some(pid)
            })
            .collect()
    }

    /// Drive one bounded pass of native process work.
    ///
    /// # Panics
    ///
    /// Panics if the resident Store is already claimed by another thread or a
    /// native owner invariant fails while the bounded pass is driven. It also
    /// propagates the first panic from contained native payload or
    /// [`FiberFuture`] destruction during composite cancellation or close.
    #[cfg(not(feature = "beam"))]
    pub fn run_one(&mut self) -> RunResult {
        self.residents
            .claim_current_thread()
            .expect("native work runs only on its resident Store home");
        let mut progressed = self.expire_timers(dreamvm_timer::now_ms()) > 0;
        progressed |= self.drain_host_ops();
        progressed |= self.drain_queries();
        progressed |= self.drain_spawn_requests();
        progressed |= self.enforce_pending_limits();
        progressed |= self.drain_native_signals();
        #[cfg(not(feature = "beam"))]
        if let Some(pid) = self.residents.pending_action_front_pid() {
            match self
                .drain_native_selected_resident_staging(&pid, ResidentStagedDrainIntent::Service)
            {
                ResidentStagedDrainOutcome::Drained {
                    retirement_incident,
                }
                | ResidentStagedDrainOutcome::SignalBoundary {
                    retirement_incident,
                } => {
                    if retirement_incident {
                        tracing::error!(
                            target: "dreamvm_sched::native_action",
                            "selected arrival source retirement contained a panic"
                        );
                    }
                    progressed = true;
                    if self.host_attachments.contains(&pid) {
                        self.residents
                            .nominate_pending_service(&pid, 0, dreamvm_timer::now_ms())
                            .expect(
                                "a drained native arrival retains its original Service capacity",
                            );
                    }
                }
                ResidentStagedDrainOutcome::Fatal(mut fatal) => {
                    let incident = self.with_resident_owner(|owner| {
                        commit_contained_staged_failures(owner, &mut fatal)
                    });
                    match self
                        .select_resident_exit_with_mode(
                            &pid,
                            fatal.reason,
                            ResidentExitMode::Ordinary,
                            incident.err(),
                            None,
                        )
                        .expect("a failed native Action retains its exact resident")
                    {
                        ResidentTerminalStart::Ready(selected) => {
                            self.finish_selected_resident_terminal(selected)
                        }
                        ResidentTerminalStart::Prepared(prepared) => {
                            self.finish_prepared_selected_resident_terminal(prepared)
                        }
                        ResidentTerminalStart::Deferred | ResidentTerminalStart::Missing => {}
                    }
                    progressed = true;
                }
                ResidentStagedDrainOutcome::Parked
                | ResidentStagedDrainOutcome::PendingSpawn
                | ResidentStagedDrainOutcome::Missing => {}
            }
        }
        progressed |= self.drive_hosts();
        #[cfg(not(feature = "beam"))]
        if let Some(work) = self.drive_due_native_owner_exit(dreamvm_timer::now_ms()) {
            match work {
                PendingSelectedOwnerExitDrive::Prepared(prepared) => {
                    self.finish_prepared_selected_resident_terminal(prepared);
                }
                PendingSelectedOwnerExitDrive::Contained(prepared) => {
                    self.finish_contained_prepared_selected_resident_terminal(prepared);
                }
                PendingSelectedOwnerExitDrive::Deferred
                | PendingSelectedOwnerExitDrive::Reparked => {}
            }
            progressed = true;
        }
        #[cfg(not(feature = "beam"))]
        {
            progressed |= self.drive_fibers();
        }
        self.finish_quiescence_fences();
        if progressed {
            RunResult::Progress
        } else {
            RunResult::Drained
        }
    }

    /// Set the native-only per-process pending-message backstop. Zero disables
    /// the limit. A process at or above the limit exits through the ordinary
    /// cascade with `{message_queue_overflow, Limit}`.
    ///
    /// # Errors
    ///
    /// Returns [`dreamvm_process::PendingWorkLimitError`] when `cap` is
    /// nonzero and exceeds [`dreamvm_process::PendingWorkLimit::MAX`]
    /// (`i64::MAX`), the largest value the `{message_queue_overflow, N}` exit
    /// reason can carry. A `cap` of `0` always succeeds (it disables the
    /// limit and never reaches the range check).
    pub fn set_max_message_queue_len(
        &self,
        cap: u64,
    ) -> Result<(), dreamvm_process::PendingWorkLimitError> {
        let limit = if cap == 0 {
            None
        } else {
            Some(dreamvm_process::PendingWorkLimit::new(cap)?)
        };
        self.state()
            .pending_work_defaults()
            .set_limit(dreamvm_process::PendingWorkKind::PendingMessages, limit);
        Ok(())
    }

    /// Current native-only pending-message backstop.
    pub fn max_message_queue_len(&self) -> u64 {
        self.state()
            .pending_work_defaults()
            .get()
            .pending_messages()
            .map(dreamvm_process::PendingWorkLimit::get)
            .unwrap_or(0)
    }

    /// Set the native-only per-process pending-signal backstop. Zero disables
    /// the limit. A process at or above the limit exits through the ordinary
    /// cascade with `{signal_queue_overflow, Limit}`.
    ///
    /// # Errors
    ///
    /// Returns [`dreamvm_process::PendingWorkLimitError`] when `cap` is
    /// nonzero and exceeds [`dreamvm_process::PendingWorkLimit::MAX`]
    /// (`i64::MAX`), the largest value the `{signal_queue_overflow, N}` exit
    /// reason can carry. A `cap` of `0` always succeeds (it disables the
    /// limit and never reaches the range check).
    pub fn set_max_signal_queue_len(
        &self,
        cap: u64,
    ) -> Result<(), dreamvm_process::PendingWorkLimitError> {
        let limit = if cap == 0 {
            None
        } else {
            Some(dreamvm_process::PendingWorkLimit::new(cap)?)
        };
        self.state()
            .pending_work_defaults()
            .set_limit(dreamvm_process::PendingWorkKind::PendingSignals, limit);
        Ok(())
    }

    /// Current native-only pending-signal backstop.
    pub fn max_signal_queue_len(&self) -> u64 {
        self.state()
            .pending_work_defaults()
            .get()
            .pending_signals()
            .map(dreamvm_process::PendingWorkLimit::get)
            .unwrap_or(0)
    }

    #[cfg(not(feature = "beam"))]
    pub(in crate::process_kernel) fn enforce_pending_limits(&mut self) -> bool {
        let defaults = self.state().cached_pending_work_defaults();
        if defaults.is_empty() && !self.has_pending_work_limited_residents() {
            return false;
        }
        let overloaded = if defaults.is_empty() {
            Self::collect_queue_overloads(self, self.pending_work_limited_pids().into_iter())
        } else {
            Self::collect_queue_overloads(self, self.resident_pids().into_iter())
        };
        for (pid, kind, cap) in &overloaded {
            {
                self.terminate_native_selected_pending_overflow(
                    pid,
                    PendingWorkOverflowReason {
                        kind: *kind,
                        limit: *cap,
                    },
                );
            }
        }
        !overloaded.is_empty()
    }

    #[cfg(not(feature = "beam"))]
    fn collect_queue_overloads(
        kernel: &Self,
        pids: impl Iterator<Item = DreamPid>,
    ) -> Vec<(
        DreamPid,
        dreamvm_process::PendingWorkKind,
        dreamvm_process::PendingWorkLimit,
    )> {
        pids.filter_map(|pid| {
            kernel
                .with_resident(&pid, |process| {
                    if matches!(
                        process.status,
                        ProcessStatus::Exiting(_) | ProcessStatus::Exited
                    ) {
                        return None;
                    }
                    let limits = kernel
                        .state()
                        .cached_pending_work_defaults()
                        .tightened_with(process.pending_work_limits());
                    limits
                        .pending_signals()
                        .filter(|limit| process.pending_signal_len() as u64 >= limit.get())
                        .map(|limit| {
                            (
                                process.pid.clone(),
                                dreamvm_process::PendingWorkKind::PendingSignals,
                                limit,
                            )
                        })
                        .or_else(|| {
                            limits
                                .pending_messages()
                                .filter(|limit| process.pending_message_len() as u64 >= limit.get())
                                .map(|limit| {
                                    (
                                        process.pid.clone(),
                                        dreamvm_process::PendingWorkKind::PendingMessages,
                                        limit,
                                    )
                                })
                        })
                })
                .flatten()
        })
        .collect()
    }

    /// Park briefly while waiting for local ingress.
    pub fn park_for_io_public(&mut self, max_wait_ms: u64) {
        let now_ms = dreamvm_timer::now_ms();
        let max_wait_ms = self
            .next_scheduler_deadline()
            .map(|deadline| max_wait_ms.min(deadline.saturating_sub(now_ms)))
            .unwrap_or(max_wait_ms);
        let wait = Duration::from_millis(max_wait_ms);
        #[cfg(not(feature = "beam"))]
        let wait = self
            .fibers
            .next_wake_delay(now_ms, Instant::now())
            .map(|delay| wait.min(delay))
            .unwrap_or(wait);
        // Child lifecycle publication shares this wake without activating
        // host ingress. Always arm it so the first publication can wake park.
        if let Ok(handle) = tokio::runtime::Handle::try_current()
            && handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread
        {
            let ingress = &self.external_ingress_notify;
            tokio::task::block_in_place(|| {
                handle.block_on(async move {
                    tokio::select! {
                        () = ingress.notified() => {}
                        () = tokio::time::sleep(wait) => {}
                    }
                });
            });
        } else {
            std::thread::sleep(wait);
        }
    }

    /// Whether original native call or receive custody needs another turn.
    ///
    /// The ordered HostOp holder retains its FIFO cutoff. The resident Service
    /// index owns callback, receive-detach and trace-settlement retries, with
    /// their original deadlines. This does not assert that a process can
    /// execute or that a reservation refusal has already cleared.
    #[cfg(not(feature = "beam"))]
    #[doc(hidden)]
    #[must_use]
    pub fn has_retained_native_work(&self) -> bool {
        self.selected_host_op_cutoff_active()
            || self.residents.pending_len(PendingResidentKind::Service) != 0
    }

    /// The residents carrying explicit pending-work constraints.
    ///
    /// Collected rather than iterated: the store reaches its residents through
    /// a borrow that cannot be held across the caller's own resident work, and
    /// every caller of this candidate set immediately visits each resident.
    pub(crate) fn pending_work_limited_pids(&self) -> Vec<DreamPid> {
        self.residents
            .pending_work_limited_pids()
            .expect("an idle resident owner has coherent limited membership")
    }

    // -----------------------------------------------------------------------
    // Scheduler-owned pending-work publication
    //
    // The store already carries this as `PendingResidentKind`, but its
    // publication key is a generation-checked resident address rather than an
    // exact pid: a retired slot can no longer be handed back at all, while a
    // resident that left the work between publication and drain still can. The
    // drains keep their own validation either way.
    // -----------------------------------------------------------------------

    /// Park one resident on an async BIF trap and publish it for the next poll.
    ///
    /// A scheduling write plus a publication rather than one call: under the
    /// store the status flip names the resident's new run-lane membership and
    /// the publication is a separate `Trap` marking.
    /// Drain the published trap candidates.
    ///
    /// The drain validates every candidate, so a stale publication is
    /// harmless; see [`Self::with_resident_ops`]'s `publish_pending_trap` for
    /// the opposite obligation.
    #[cfg(feature = "beam")]
    pub(crate) fn pids_with_pending_traps(&mut self) -> Vec<DreamPid> {
        self.with_resident_owner(|owner| ResidentOwner::pids_with_pending_traps(owner))
    }

    /// Observe the exact selected spawn FIFO front without moving its owned
    /// operand roles.
    #[cfg(feature = "beam")]
    pub(crate) fn pending_beam_intent_front(
        &self,
    ) -> Option<(DreamPid, crate::resident_store::PendingBeamIntentHeader)> {
        self.residents.pending_beam_intent_front()
    }

    /// Hand the exact selected spawn FIFO front to the asynchronous module
    /// loader while the resident retains its move-only intent.
    #[cfg(feature = "beam")]
    pub(crate) fn defer_pending_beam_intent_front(&mut self, pid: &DreamPid) -> bool {
        self.residents
            .defer_pending_beam_intent_front(pid)
            .unwrap_or(false)
    }

    // -----------------------------------------------------------------------
    // Pending-work limits
    // -----------------------------------------------------------------------

    /// Whether any resident carries explicit pending-work constraints.
    ///
    /// The store owes a membership-emptiness predicate here: the obvious
    /// substitute collects a pid vector on a path both owners deliberately
    /// keep allocation-free.
    pub(crate) fn has_pending_work_limited_residents(&self) -> bool {
        self.residents.has_pending_work_limited_residents()
    }

    /// The pending-work limit in force for one resident.
    ///
    /// Reads the cached VM defaults and answers from them before reaching any
    /// resident, so the common inherit-only path costs no lookup.
    #[cfg(feature = "beam")]
    pub(crate) fn effective_pending_work_limit(
        &self,
        pid: &DreamPid,
        kind: dreamvm_process::PendingWorkKind,
    ) -> Option<dreamvm_process::PendingWorkLimit> {
        let defaults = self.state.cached_pending_work_defaults();
        let default = match kind {
            dreamvm_process::PendingWorkKind::PendingMessages => defaults.pending_messages(),
            dreamvm_process::PendingWorkKind::PendingSignals => defaults.pending_signals(),
        };
        if default.is_none() && !self.residents.has_pending_work_limited_residents() {
            return None;
        }
        self.residents
            .with_resident(pid, |process| {
                let limits = self
                    .state
                    .cached_pending_work_defaults()
                    .tightened_with(process.pending_work_limits());
                match kind {
                    dreamvm_process::PendingWorkKind::PendingMessages => limits.pending_messages(),
                    dreamvm_process::PendingWorkKind::PendingSignals => limits.pending_signals(),
                }
            })
            .ok()
            .flatten()
            // A live resident can legitimately have an unbounded result after
            // defaults relax. Only a missing or unreadable resident falls back.
            .unwrap_or(default)
    }

    #[cfg(all(test, not(feature = "beam")))]
    pub(crate) fn set_max_processes(&self, limit: u32) {
        self.state.set_max_processes(limit);
    }

    /// Reinstall one typed native-completion retry without consuming it on
    /// transient pending-seat refusal.
    #[cfg(feature = "beam")]
    pub(crate) fn restore_pending_trap_retry(
        &mut self,
        pid: &DreamPid,
        future: dreamvm_process::TrapFuture,
    ) -> Result<(), dreamvm_process::TrapFuture> {
        self.with_resident_owner(|owner| owner.install_pending_trap_recovering(pid, future))
    }

    /// Whether any resident holds a published trap awaiting a scheduler poll.
    ///
    /// A shared read needs no lease, so this is an owner read rather than a
    /// `ResidentOps` binding: the drive loops ask it from `&self` contexts to
    /// decide between parking and interleaving reductions with the reactor.
    #[cfg(feature = "beam")]
    pub(crate) fn has_pending_trap_candidates(&self) -> bool {
        self.residents.has_pending(PendingResidentKind::Trap)
    }
}
