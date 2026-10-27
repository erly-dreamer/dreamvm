//! Exclusive trace, trace-change probes and rootless trace.

use crate::process_kernel::*;

impl ProcessKernel {
    #[cfg(feature = "beam")]
    #[allow(
        clippy::too_many_arguments,
        reason = "original runtime owner and slot lenders stay separate"
    )]
    pub(crate) fn drive_trace_lifecycle_beam_slot_in_runtime<R>(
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
            true,
            restore_origin,
            dist_buf_busy_limit,
            native_executor,
            run,
            halt_cleanup,
        )
    }

    /// Prepare and advance the complete trace cohort for one visible message.
    /// No destination observes a prefix while a matcher, copy, encoder, or
    /// destination reservation still needs work.
    #[cfg(feature = "beam")]
    pub(crate) fn service_selected_receive_trace(
        &mut self,
        target: &DreamPid,
        port_table: Option<&mut dreamvm_port::PortTable>,
        context: Option<&crate::selected_tracer_event::SelectedTracerEventContext>,
        scheduler_id: Option<u32>,
    ) -> SelectedReceiveTraceService {
        let pending_batch = self.pending_selected_receive_traces.contains_key(target);
        if !pending_batch
            && !self
                .with_resident(
                    target,
                    dreamvm_process::Process::has_selected_receive_trace_holder,
                )
                .unwrap_or(false)
        {
            return SelectedReceiveTraceService::None;
        }

        let runtime = if context.is_none() || scheduler_id.is_none() {
            self.selected_tracer_runtime()
        } else {
            None
        };
        let context = context.or_else(|| runtime.as_ref().map(|(context, _)| context.as_ref()));
        let scheduler_id = scheduler_id.or_else(|| runtime.as_ref().map(|(_, id)| *id));
        let filtering = self
            .pending_selected_receive_traces
            .get(target)
            .is_some_and(|batch| batch.filters.is_some());
        if filtering && context.is_none() {
            return SelectedReceiveTraceService::Pending;
        }
        if !pending_batch || filtering {
            if filtering
                && !self
                    .with_resident(
                        target,
                        dreamvm_process::Process::has_selected_receive_trace_holder,
                    )
                    .unwrap_or(false)
            {
                return self.advance_selected_receive_trace_batch(target, port_table, context);
            }
            if self.pending_selected_receive_traces.try_reserve(1).is_err() {
                return SelectedReceiveTraceService::Pending;
            }
            let mut captured = filtering.then(|| {
                self.pending_selected_receive_traces
                    .remove(target)
                    .expect("the original filter batch remains installed")
            });
            let mut detach_retirement = None;
            let prepared = (|| -> Result<SelectedReceiveTracePreparation, ()> {
                match self.resident_execution_kind(target) {
                    Some(
                        kind @ (ResidentExecutionKind::Beam | ResidentExecutionKind::Taskless),
                    ) => {
                        let (state, residents, absence) =
                            self.split_resident_gc_owner(target).map_err(|_| ())?;
                        let mut lease = residents.lease_pid(target).map_err(|_| ())?.ok_or(())?;
                        let term_lease = state.term_domain_lease();
                        let prepared = match kind {
                            ResidentExecutionKind::Beam => lease
                                .with_active_beam(|scope| {
                                    let (task, mut heap, mut store, mut resident) =
                                        scope.into_parts();
                                    let Some(filters) =
                                        captured.as_mut().and_then(|batch| batch.filters.as_mut())
                                    else {
                                        return prepare_selected_receive_trace_batch(
                                            state,
                                            resident.process_mut(),
                                            &mut heap,
                                            term_lease,
                                            port_table.as_deref(),
                                            scheduler_id,
                                            None,
                                            &mut detach_retirement,
                                        );
                                    };
                                    let (prepared, work, _allocation_retry) =
                                        service_selected_receive_filters_in_scope(
                                            state,
                                            resident.process_mut(),
                                            &mut heap,
                                            term_lease,
                                            context.expect(
                                                "the captured filter has its original runtime",
                                            ),
                                            filters,
                                            port_table.as_deref(),
                                            scheduler_id,
                                            &mut detach_retirement,
                                            |process, heap, operation| {
                                                let (x, y) =
                                                    task.interp.suspended_execution_root_extents();
                                                let plan = RootCountPlan::running(
                                                    process,
                                                    &task.interp,
                                                    x,
                                                    y,
                                                    task.parked_apply_task(),
                                                );
                                                let mut task_roots = task.split_gc_roots();
                                                let scope = RootScope::split_running(
                                                    process,
                                                    &mut task_roots,
                                                    TaskNativeOwnerAuthority {
                                                        absence: absence.reborrow(),
                                                    },
                                                    x,
                                                    y,
                                                    BeamResidentRootAuthorities {
                                                        state: state.gc_root_authorities(),
                                                        store: store.reborrow(),
                                                    },
                                                );
                                                operation.install(
                                                    heap,
                                                    term_lease,
                                                    state.atom_table(),
                                                    RunningRootInventory::new(scope, plan),
                                                )
                                            },
                                        );
                                    task.charge_published_reductions(
                                        u32::try_from(work).unwrap_or(u32::MAX),
                                    );
                                    prepared
                                })
                                .map_err(|_| ()),
                            ResidentExecutionKind::Taskless => lease
                                .with_taskless_gc_scope(|process, mut heap, store| {
                                    let Some(filters) =
                                        captured.as_mut().and_then(|batch| batch.filters.as_mut())
                                    else {
                                        return prepare_selected_receive_trace_batch(
                                            state,
                                            process,
                                            &mut heap,
                                            term_lease,
                                            port_table.as_deref(),
                                            scheduler_id,
                                            None,
                                            &mut detach_retirement,
                                        );
                                    };
                                    service_selected_receive_filters_in_scope(
                                        state,
                                        process,
                                        &mut heap,
                                        term_lease,
                                        context
                                            .expect("the captured filter has its original runtime"),
                                        filters,
                                        port_table.as_deref(),
                                        scheduler_id,
                                        &mut detach_retirement,
                                        |process, heap, operation| {
                                            let plan = RootCountPlan::taskless(process);
                                            let scope = RootScope::split_taskless(
                                                process,
                                                TasklessResidentRootAuthorities {
                                                    state: state.gc_root_authorities(),
                                                    store,
                                                },
                                                TasklessNativeOwnerAuthority {
                                                    absence: absence.reborrow(),
                                                },
                                            );
                                            operation.install(
                                                heap,
                                                term_lease,
                                                state.atom_table(),
                                                RunningRootInventory::new(scope, plan),
                                            )
                                        },
                                    )
                                    .0
                                })
                                .map_err(|_| ()),
                            _ => unreachable!("the selected rooted receive kind was classified"),
                        };
                        // Work and storage retry both revisit this same original
                        // service authority after releasing the lexical owner.
                        if filtering
                            && matches!(&prepared, Ok(SelectedReceiveTracePreparation::Pending))
                        {
                            lease.retain_immediate_general_service();
                        }
                        lease
                            .restore_origin()
                            .expect("one receive service restores its exact origin");
                        prepared
                    }
                    Some(ResidentExecutionKind::RustHost) => {
                        let (directory, key) =
                            self.host_attachments.active_identity(target).ok_or(())?;
                        let (state, residents, native_owner) = self
                            .split_rust_host_gc_owner(
                                target,
                                directory,
                                RustHostEffectPurpose::Live,
                            )
                            .map_err(|_| ())?;
                        let mut lease = residents.lease_pid(target).map_err(|_| ())?.ok_or(())?;
                        let term_lease = state.term_domain_lease();
                        let prepared = lease
                            .with_rust_host_gc_scope(key, |process, mut heap, store| {
                                let Some(filters) =
                                    captured.as_mut().and_then(|batch| batch.filters.as_mut())
                                else {
                                    return prepare_selected_receive_trace_batch(
                                        state,
                                        process,
                                        &mut heap,
                                        term_lease,
                                        port_table.as_deref(),
                                        scheduler_id,
                                        None,
                                        &mut detach_retirement,
                                    );
                                };
                                service_selected_receive_filters_in_scope(
                                    state,
                                    process,
                                    &mut heap,
                                    term_lease,
                                    context.expect("the captured filter has its original runtime"),
                                    filters,
                                    port_table.as_deref(),
                                    scheduler_id,
                                    &mut detach_retirement,
                                    |process, heap, operation| {
                                        let plan = RootCountPlan::rust_host(process);
                                        let scope = RootScope::split_rust_host(
                                            process,
                                            RustHostResidentRootAuthorities {
                                                state: state.gc_root_authorities(),
                                                store,
                                            },
                                            native_owner,
                                        );
                                        operation.install(
                                            heap,
                                            term_lease,
                                            state.atom_table(),
                                            RunningRootInventory::new(scope, plan),
                                        )
                                    },
                                )
                                .0
                            })
                            .map_err(|_| ());
                        if filtering
                            && matches!(&prepared, Ok(SelectedReceiveTracePreparation::Pending))
                        {
                            lease.retain_immediate_general_service();
                        }
                        lease
                            .restore_origin()
                            .expect("one receive service restores its exact origin");
                        prepared
                    }
                    _ => Err(()),
                }
            })();
            if let Some(cancellation) = detach_retirement
                && let Err(payload) = cancellation.retire()
            {
                crate::host_attachment::retire_panic_contained(payload);
                return SelectedReceiveTraceService::Fatal(contain_unstaged_resident_failure());
            }
            let batch = match prepared {
                Ok(SelectedReceiveTracePreparation::Ready(batch)) => batch,
                Ok(SelectedReceiveTracePreparation::Pending) | Err(_) => {
                    if let Some(batch) = captured {
                        assert!(
                            self.pending_selected_receive_traces
                                .insert(target.clone(), batch)
                                .is_none()
                        );
                    }
                    return SelectedReceiveTraceService::Pending;
                }
                Ok(SelectedReceiveTracePreparation::Fatal) => {
                    let mut fatal = contain_unstaged_resident_failure();
                    if let Some(batch) = captured {
                        fatal.preclose_panic = batch.retire().err();
                    }
                    return SelectedReceiveTraceService::Fatal(fatal);
                }
            };
            if let Some(original) = captured
                && let Err(payload) = original.retire()
            {
                let mut fatal = contain_unstaged_resident_failure();
                fatal.preclose_panic = Some(payload);
                let _ = batch.retire();
                return SelectedReceiveTraceService::Fatal(fatal);
            }
            assert!(
                self.pending_selected_receive_traces
                    .insert(target.clone(), batch)
                    .is_none()
            );
        }
        self.advance_selected_receive_trace_batch(target, port_table, context)
    }

    /// Advance one bounded IP encoding window, then admit every port frame
    /// before the first ordered Process or Port route becomes visible.
    #[cfg(feature = "beam")]
    fn advance_selected_receive_trace_batch(
        &mut self,
        target: &DreamPid,
        mut port_table: Option<&mut dreamvm_port::PortTable>,
        context: Option<&crate::selected_tracer_event::SelectedTracerEventContext>,
    ) -> SelectedReceiveTraceService {
        use crate::task::SelectedPortTraceAdvance;

        let Some(bookmark) = self
            .pending_selected_receive_traces
            .get(target)
            .map(|batch| batch.bookmark)
        else {
            return SelectedReceiveTraceService::None;
        };
        let still_owned = self
            .with_resident(target, |process| {
                process
                    .selected_receive_trace_holder()
                    .is_some_and(|holder| holder.bookmark == bookmark)
            })
            .unwrap_or(false);
        if !still_owned {
            if let Some(batch) = self.pending_selected_receive_traces.remove(target)
                && let Err(incident) = batch.retire()
            {
                let mut fatal = contain_unstaged_resident_failure();
                fatal.preclose_panic = Some(incident);
                return SelectedReceiveTraceService::Fatal(fatal);
            }
            return SelectedReceiveTraceService::Completed;
        }

        if self
            .pending_selected_receive_traces
            .get(target)
            .is_some_and(|batch| batch.filters.is_some())
        {
            return SelectedReceiveTraceService::Pending;
        }

        let batch = self
            .pending_selected_receive_traces
            .get_mut(target)
            .expect("one observed receive batch remains indexed");
        if batch.port_batch.is_none() {
            let mut encode_failure = None;
            for route in batch.routes.iter_mut().flatten() {
                let PendingSelectedReceiveTraceRoute::Port(event) = route else {
                    continue;
                };
                if event.ready.is_some() {
                    continue;
                }
                match event.advance(4_096) {
                    SelectedPortTraceAdvance::Pending { .. }
                    | SelectedPortTraceAdvance::Ready { .. } => {
                        return SelectedReceiveTraceService::Pending;
                    }
                    SelectedPortTraceAdvance::Fatal { error, .. } => {
                        encode_failure = Some(error);
                        break;
                    }
                }
            }
            if let Some(error) = encode_failure {
                tracing::error!(?error, "selected receive IP trace encoding rejected");
                let first = self
                    .pending_selected_receive_traces
                    .remove(target)
                    .and_then(|batch| batch.retire().err());
                let mut fatal = contain_unstaged_resident_failure();
                fatal.preclose_panic = first;
                return SelectedReceiveTraceService::Fatal(fatal);
            }
        }

        if let Some(table) = port_table.as_deref() {
            for route in batch.routes.iter_mut() {
                if matches!(route, Some(PendingSelectedReceiveTraceRoute::Port(event)) if table.selected_port_home(&event.port).ok().flatten().is_some_and(|home| home != table.original_home()))
                {
                    let Some(PendingSelectedReceiveTraceRoute::Port(event)) = route.take() else {
                        unreachable!("same original event");
                    };
                    *route = Some(
                        match prepare_routed_port_trace(table, self.host_op_router.as_ref(), event)
                        {
                            Ok(routed) => PendingSelectedReceiveTraceRoute::RoutedPort(routed),
                            Err(event) => {
                                *route = Some(PendingSelectedReceiveTraceRoute::Port(event));
                                return SelectedReceiveTraceService::Pending;
                            }
                        },
                    );
                }
            }
        }
        let port_count = batch
            .routes
            .iter()
            .filter(|route| matches!(route, Some(PendingSelectedReceiveTraceRoute::Port(_))))
            .count();
        if port_count != 0 && batch.port_batch.is_none() {
            let Some(table) = port_table.as_deref_mut() else {
                return SelectedReceiveTraceService::Pending;
            };
            let mut payloads = Vec::new();
            if payloads.try_reserve_exact(port_count).is_err() {
                return SelectedReceiveTraceService::Pending;
            }
            for route in batch.routes.iter_mut().flatten() {
                if let PendingSelectedReceiveTraceRoute::Port(event) = route {
                    payloads.push((
                        event.port.clone(),
                        event.ready.take().expect("all port frames are ready"),
                    ));
                }
            }
            match table.prepare_selected_trace_port_batch(payloads) {
                Ok(admission) => batch.port_batch = Some(admission),
                Err((error, payloads)) => {
                    let mut restored = payloads.into_iter();
                    for route in batch.routes.iter_mut().flatten() {
                        if let PendingSelectedReceiveTraceRoute::Port(event) = route {
                            let (port, payload) =
                                restored.next().expect("one restored port frame per route");
                            debug_assert_eq!(port, event.port);
                            event.ready = Some(payload);
                        }
                    }
                    debug_assert!(restored.next().is_none());
                    return if matches!(error, dreamvm_port::SelectedTracePortBatchError::Storage) {
                        SelectedReceiveTraceService::Pending
                    } else {
                        tracing::error!(?error, "selected receive IP trace admission rejected");
                        let first = self
                            .pending_selected_receive_traces
                            .remove(target)
                            .and_then(|batch| batch.retire().err());
                        let mut fatal = contain_unstaged_resident_failure();
                        fatal.preclose_panic = first;
                        SelectedReceiveTraceService::Fatal(fatal)
                    };
                }
            }
        }

        if port_count != 0 && port_table.is_none() {
            return SelectedReceiveTraceService::Pending;
        }
        let mut custom_failure = None;
        for route in batch.routes.iter_mut().flatten() {
            let PendingSelectedReceiveTraceRoute::Custom(event) = route else {
                continue;
            };
            match event.prepare(4_096) {
                Ok(crate::selected_tracer_event::SelectedTracerEventProgress::Complete {
                    ..
                }) => {}
                Ok(crate::selected_tracer_event::SelectedTracerEventProgress::Pending {
                    ..
                }) => return SelectedReceiveTraceService::Pending,
                Err(failure) => {
                    custom_failure = Some(failure);
                    break;
                }
            }
        }
        if let Some(failure) = custom_failure {
            tracing::error!(?failure, "selected receive callback arguments rejected");
            let first = self
                .pending_selected_receive_traces
                .remove(target)
                .and_then(|batch| batch.retire().err());
            let mut fatal = contain_unstaged_resident_failure();
            fatal.preclose_panic = first;
            return SelectedReceiveTraceService::Fatal(fatal);
        }
        let mut batch = self
            .pending_selected_receive_traces
            .remove(target)
            .expect("one admitted receive batch remains indexed");
        while batch.next_route < batch.routes.len() {
            if let Some(PendingSelectedReceiveTraceRoute::Custom(event)) =
                batch.routes[batch.next_route].as_mut()
            {
                let Some(context) = context else {
                    assert!(
                        self.pending_selected_receive_traces
                            .insert(target.clone(), batch)
                            .is_none()
                    );
                    return SelectedReceiveTraceService::Pending;
                };
                let mut environment = crate::SchedulerResourceCallbackEnv {
                    kernel: self,
                    _scope: std::marker::PhantomData,
                };
                match event.advance(context, &mut environment, 4_096) {
                    Ok(Ok(
                        crate::selected_tracer_event::SelectedTracerEventProgress::Complete {
                            ..
                        },
                    )) => {}
                    Ok(Ok(
                        crate::selected_tracer_event::SelectedTracerEventProgress::Pending {
                            ..
                        },
                    )) => {
                        assert!(
                            self.pending_selected_receive_traces
                                .insert(target.clone(), batch)
                                .is_none()
                        );
                        return SelectedReceiveTraceService::Pending;
                    }
                    outcome => {
                        let mut first = outcome.err();
                        retain_first_panic(batch.retire(), &mut first);
                        let mut fatal = contain_unstaged_resident_failure();
                        fatal.preclose_panic = first;
                        return SelectedReceiveTraceService::Fatal(fatal);
                    }
                }
            }
            let route = batch.routes[batch.next_route]
                .take()
                .expect("one unconsumed ordered receive route");
            batch.next_route += 1;
            let result = match route {
                PendingSelectedReceiveTraceRoute::Process(delivery) => {
                    self.with_resident_owner(|owner| {
                        dreamvm_process::commit_prepared_resident_signal_delivery(owner, delivery)
                    })
                }
                PendingSelectedReceiveTraceRoute::Custom(event) => event.retire().map(|()| true),
                PendingSelectedReceiveTraceRoute::RoutedPort(mut routed) => {
                    if !routed.advance(port_table.as_deref().expect("original port table")) {
                        batch.next_route -= 1;
                        batch.routes[batch.next_route] =
                            Some(PendingSelectedReceiveTraceRoute::RoutedPort(routed));
                        assert!(
                            self.pending_selected_receive_traces
                                .insert(target.clone(), batch)
                                .is_none()
                        );
                        return SelectedReceiveTraceService::Pending;
                    }
                    Ok(true)
                }
                PendingSelectedReceiveTraceRoute::Port(event) => {
                    let delivered = batch
                        .port_batch
                        .as_mut()
                        .expect("all port frames were admitted")
                        .commit_next(
                            port_table
                                .as_deref_mut()
                                .expect("one admitted port batch has its table"),
                        )
                        .expect("one admitted frame per port route");
                    if delivered {
                        event.finish_after_port_commit().map(|()| true)
                    } else {
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(event)))
                            .map(|()| true)
                    }
                }
            };
            if let Err(incident) = result {
                let mut first = Some(incident);
                retain_first_panic(batch.retire(), &mut first);
                let mut fatal = contain_unstaged_resident_failure();
                fatal.preclose_panic = first;
                return SelectedReceiveTraceService::Fatal(fatal);
            }
        }
        let cleared = self.residents.with_resident_mut(target, |process| {
            process.take_selected_receive_trace_holder()
        });
        match cleared {
            Ok(Some(Some(holder))) if holder.bookmark == batch.bookmark => {
                if let Err(incident) =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(holder)))
                {
                    let mut first = Some(incident);
                    retain_first_panic(batch.retire(), &mut first);
                    let mut fatal = contain_unstaged_resident_failure();
                    fatal.preclose_panic = first;
                    return SelectedReceiveTraceService::Fatal(fatal);
                }
            }
            Ok(Some(Some(holder))) => {
                self.with_resident_mut(target, |process| {
                    process.restore_selected_receive_trace_holder(holder)
                });
                let mut fatal = contain_unstaged_resident_failure();
                fatal.preclose_panic = batch.retire().err();
                return SelectedReceiveTraceService::Fatal(fatal);
            }
            Ok(Some(None)) | Ok(None) => {
                if let Err(incident) = batch.retire() {
                    crate::host_attachment::retire_panic_contained(incident);
                    return SelectedReceiveTraceService::Fatal(contain_unstaged_resident_failure());
                }
                return SelectedReceiveTraceService::Completed;
            }
            Err(_) => {
                assert!(
                    self.pending_selected_receive_traces
                        .insert(target.clone(), batch)
                        .is_none()
                );
                return SelectedReceiveTraceService::Pending;
            }
        }
        if let Err(incident) = batch.retire() {
            let mut fatal = contain_unstaged_resident_failure();
            fatal.preclose_panic = Some(incident);
            return SelectedReceiveTraceService::Fatal(fatal);
        }
        SelectedReceiveTraceService::Completed
    }

    #[cfg(feature = "beam")]
    pub(crate) fn drain_selected_resident_staging_with_tracer_context(
        &mut self,
        target: &DreamPid,
        port_table: Option<&mut dreamvm_port::PortTable>,
        context: &crate::selected_tracer_event::SelectedTracerEventContext,
        scheduler_id: u32,
    ) -> ResidentStagedDrainOutcome {
        self.drain_selected_resident_staging_with_intent(
            target,
            port_table,
            ResidentStagedDrainIntent::Service,
            Some(context),
            Some(scheduler_id),
        )
    }

    /// Retry the frozen source-free system FIFO without re-leasing its source.
    #[cfg(feature = "beam")]
    pub(crate) fn publish_schedule_trace(
        &mut self,
        port_table: &mut dreamvm_port::PortTable,
        event: &mut PendingSelectedScheduleTrace,
    ) -> Result<(usize, std::thread::Result<()>), ()> {
        #[cfg(all(test, feature = "fault-inject"))]
        if TEST_SCHEDULE_TRACE_PREPUBLICATION_REFUSAL.replace(false) {
            return Err(());
        }
        if event.prepared.is_none() {
            let scheduler_id = self.selected_tracer_runtime.as_ref().map(|(_, id)| *id);
            event.prepared = Some(
                event.prepare(
                    &mut self.state,
                    port_table,
                    scheduler_id,
                    self.host_op_router
                        .as_ref()
                        .map(|router| router.senders.as_slice()),
                )?,
            );
        }
        self.advance_rootless_trace_postlease(
            port_table,
            event
                .prepared
                .as_mut()
                .expect("a frozen edge retains its prepared cohort"),
        )
    }

    /// Publish the immutable end snapshot without reacquiring the collected source.
    #[cfg(feature = "beam")]
    pub(crate) fn publish_gc_trace(
        &mut self,
        port_table: &mut dreamvm_port::PortTable,
        event: &mut PendingSelectedGcTrace,
    ) -> Result<(usize, std::thread::Result<()>), ()> {
        if event.prepared.is_none() {
            let scheduler_id = self.selected_tracer_runtime.as_ref().map(|(_, id)| *id);
            event.prepared = Some(
                event.prepare(
                    &mut self.state,
                    port_table,
                    scheduler_id,
                    self.host_op_router
                        .as_ref()
                        .map(|router| router.senders.as_slice()),
                )?,
            );
        }
        let prepared = event
            .prepared
            .as_mut()
            .expect("a frozen edge retains its prepared cohort");
        let (work, publication) = self.advance_rootless_trace_postlease(port_table, prepared)?;
        let mut first = publication.err();
        // Routed senders and admitted port seats may own the final external
        // source. Retire them after restoration, before an in-loan phase change
        // drops this edge's empty accepted header.
        retain_first_panic(prepared.retire_completed_sources(), &mut first);
        Ok((work, first.map_or(Ok(()), Err)))
    }

    /// Advance only the exact task's retained source-free trace cohort.
    #[cfg(feature = "beam")]
    pub(crate) fn advance_selected_rootless_trace(
        &mut self,
        pid: &DreamPid,
        port_table: &mut dreamvm_port::PortTable,
    ) -> Option<std::thread::Result<bool>> {
        use crate::task::PendingResidentMaterialization as Materialization;
        let mut pending = self.with_beam_task_mut(pid, |task| {
            if !matches!(
                task.pending_resident_materialization.as_ref(),
                Some(Materialization::RootlessTrace(_))
            ) {
                return None;
            }
            match task.pending_resident_materialization.take() {
                Some(Materialization::RootlessTrace(pending)) => Some(pending),
                _ => unreachable!("one task retains its exact rootless purpose"),
            }
        })??;
        if matches!(
            pending.port_trace_phase,
            SelectedPortBirthTracePhase::AwaitStartOut { .. }
        ) || pending.port_trace_phase == SelectedPortBirthTracePhase::StartComplete
        {
            let complete = pending.port_trace_phase == SelectedPortBirthTracePhase::StartComplete;
            self.with_beam_task_mut(pid, |task| {
                assert!(task.pending_resident_materialization.is_none());
                task.pending_resident_materialization
                    .set(Some(Materialization::RootlessTrace(pending)));
            })
            .expect("original rootless owner remains installed");
            return Some(Ok(complete));
        }
        if pending.port_trace_phase == SelectedPortBirthTracePhase::StartFinalizing {
            let mut first = pending.terminal_incident.take();
            if let Some(start) = pending.port_start.take() {
                retain_first_panic(start.retire(), &mut first);
            }
            if let Some(birth) = pending.port_birth.take() {
                retain_first_panic(birth.retire(), &mut first);
            }
            for cohort in &mut pending.cohorts {
                if let Some(cohort) = cohort.take() {
                    retain_first_panic(cohort.retire(), &mut first);
                }
            }
            pending.retired = true;
            self.with_beam_task_mut(pid, |task| {
                assert!(task.pending_resident_materialization.is_none());
                task.pending_resident_materialization
                    .set(Some(Materialization::RootlessTrace(pending)));
            })
            .expect("original completed start owner remains installed");
            if let Some(incident) = first {
                // The original accepted reply is already published. Preserve
                // existing birth-head containment without replacing it.
                crate::host_attachment::retire_panic_contained(incident);
            }
            return Some(Ok(true));
        }
        let mut first = pending.terminal_incident.take();
        if pending.port_trace_phase == SelectedPortBirthTracePhase::Unpublished {
            for cohort in &mut pending.cohorts {
                if let Some(cohort) = cohort.take() {
                    retain_first_panic(cohort.retire(), &mut first);
                }
            }
        }
        let mut total_work = 0usize;
        use crate::selected_tracer_event::SelectedTracerEventProgress as Progress;
        let mut arguments_ready = first.is_none();
        // Sequence output must not precede admission of a later module event.
        // Keep one preparation budget across the fixed ordered cohort set.
        'prepare: for cohort in pending.cohorts.iter_mut().flatten() {
            for event in &mut cohort.events {
                let PreparedSelectedRelationshipTraceEvent::Module(event) = event else {
                    continue;
                };
                if total_work >= 64 {
                    arguments_ready = false;
                    break 'prepare;
                }
                match event.prepare(64 - total_work) {
                    Ok(Progress::Pending { work }) => {
                        total_work = total_work.saturating_add(work);
                        arguments_ready = false;
                        break 'prepare;
                    }
                    Ok(Progress::Complete { work }) => total_work = total_work.saturating_add(work),
                    Err(failure) => {
                        retain_first_panic(Err(Box::new(failure)), &mut first);
                        arguments_ready = false;
                        break 'prepare;
                    }
                }
            }
        }
        while arguments_ready && first.is_none() && pending.next < pending.cohorts.len() {
            let Some(cohort) = pending.cohorts[pending.next].as_mut() else {
                pending.next += 1;
                continue;
            };
            match self.advance_rootless_trace_postlease(port_table, cohort) {
                Err(()) => {
                    total_work =
                        total_work.saturating_add(std::mem::take(&mut cohort.work_charged));
                    break;
                }
                Ok((work, incident)) => {
                    total_work = total_work.saturating_add(work);
                    retain_first_panic(incident, &mut first);
                    let cohort = pending.cohorts[pending.next]
                        .take()
                        .expect("the completed cohort remains owned");
                    retain_first_panic(cohort.retire(), &mut first);
                    pending.next += 1;
                }
            }
        }
        pending.complete = pending.next == pending.cohorts.len();
        if pending.complete
            && (pending.relationship_settled || pending.relationship_revoked)
            && !pending.retired
        {
            retain_first_panic(
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    drop(pending.relationship.take());
                })),
                &mut first,
            );
        }
        if pending.complete && pending.relationship.is_none() && !pending.retired {
            if let Some(start) = pending.port_start.take() {
                retain_first_panic(start.retire(), &mut first);
            }
            if let Some(birth) = pending.port_birth.take() {
                retain_first_panic(birth.retire(), &mut first);
            }
            for route in std::mem::take(&mut pending.route_sources) {
                retain_first_panic(
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        drop(route.destination)
                    })),
                    &mut first,
                );
            }
            pending.retired = true;
        }
        if pending.complete && pending.relationship.is_none() && pending.retired {
            // The original birth has no trace publication or source retirement
            // left. Releasing here needs no ordinary slot while Gathering.
            drop(pending.lifecycle.take());
        }
        let complete = pending.complete;
        let restored = self.with_beam_task_mut(pid, |task| {
            assert!(task.pending_resident_materialization.is_none());
            task.charge_published_reductions(u32::try_from(total_work).unwrap_or(u32::MAX));
            task.pending_resident_materialization
                .set(Some(Materialization::RootlessTrace(pending)));
        });
        assert!(
            restored.is_some(),
            "callbacks cannot withdraw their owning task"
        );
        let spent = u64::try_from(total_work).unwrap_or(u64::MAX);
        let _ = self.with_resident_mut(pid, |process| {
            process.reductions = process.reductions.saturating_add(spent);
        });
        if let Some(vm) = &self.vm_registries {
            vm.runtime_metrics.add_reductions(spent);
        }
        Some(first.map_or(Ok(complete), Err))
    }

    /// Qualify a GC start snapshot under the current resident's real roots.
    #[cfg(feature = "beam")]
    fn qualify_pending_gc_start_info(
        &mut self,
        pid: &DreamPid,
    ) -> Option<dreamvm_process::inbox::ResidentGcTraceInfo> {
        use crate::run_loop::{PendingGc, PendingPostDispatchGcState};
        let (generation, x_extent, y_extent, need, literal_release) =
            self.with_gc_seat(pid, |seat| {
                let pending = seat.as_ref()?.first()?.as_ref()?;
                let generation = pending.generation();
                match pending {
                    PendingGc::PostDispatch(pending) => {
                        let PendingPostDispatchGcState::BeforeCollection {
                            x_extent,
                            y_extent,
                            heap_capacity_request,
                            ..
                        } = pending.state.as_ref()?;
                        Some((
                            generation,
                            *x_extent,
                            *y_extent,
                            heap_capacity_request.map_or(0, |request| request.additional_words()),
                            false,
                        ))
                    }
                    PendingGc::SystemTask(pending) => Some((
                        generation,
                        pending.x_extent,
                        pending.y_extent,
                        0,
                        matches!(
                            pending.purpose,
                            crate::run_loop::PendingSystemTaskGcPurpose::NativeLiteralRelease
                        ),
                    )),
                }
            })??;
        let kind = self.resident_execution_kind(pid)?;
        let observation = match kind {
            ResidentExecutionKind::Beam => {
                let (state, residents, absence) = self.split_resident_gc_owner(pid).ok()?;
                let mut lease = residents.lease_pid(pid).ok()??;
                if lease.address().directory_generation() != generation {
                    let _ = lease.restore_origin();
                    return None;
                }
                let term_lease = state.term_domain_lease();
                let result = lease
                    .with_active_beam(|scope| {
                        let (task, mut heap, store, mut resident) = scope.into_parts();
                        let off_heap = resident.process().flags.message_queue_data_off_heap;
                        let plan = RootCountPlan::running(
                            resident.process(),
                            &task.interp,
                            x_extent,
                            y_extent,
                            task.parked_apply_task(),
                        );
                        let stack = task.interp.stack_words;
                        let mut task_roots = task.split_gc_roots();
                        let scope = RootScope::split_running(
                            resident.process_mut(),
                            &mut task_roots,
                            TaskNativeOwnerAuthority {
                                absence: absence.reborrow(),
                            },
                            x_extent,
                            y_extent,
                            BeamResidentRootAuthorities {
                                state: state.gc_root_authorities(),
                                store,
                            },
                        );
                        let inventory = RunningRootInventory::new(scope, plan);
                        let mut zero = None;
                        let observed =
                            heap.observe_heap_with_root_inventory(term_lease, |admission| {
                                let inventory = inventory.admit(admission)?;
                                let excluded =
                                    Some((inventory.selected_mailbox_root_range(), off_heap));
                                let (roots, retained, post) =
                                    inventory.into_process_region_collection_parts();
                                zero = Some(retained);
                                Ok::<_, crate::root_inventory::RootInventoryAdmissionError>((
                                    roots, post, excluded,
                                ))
                            });
                        drop(zero);
                        observed.ok().map(|heap| (heap, stack))
                    })
                    .ok()
                    .flatten();
                lease.restore_origin().ok()?;
                result?
            }
            ResidentExecutionKind::Taskless => {
                let (state, residents, absence) = self.split_resident_gc_owner(pid).ok()?;
                let mut lease = residents.lease_pid(pid).ok()??;
                if lease.address().directory_generation() != generation {
                    let _ = lease.restore_origin();
                    return None;
                }
                let term_lease = state.term_domain_lease();
                let observe = crate::resident_store::taskless_gc_callback(
                    |process: &mut dreamvm_process::Process,
                     mut heap: dreamvm_gc::ProcessTermScope<'_>,
                     store| {
                        let off_heap = process.flags.message_queue_data_off_heap;
                        let plan = RootCountPlan::taskless(process);
                        let scope = RootScope::split_taskless(
                            process,
                            TasklessResidentRootAuthorities {
                                state: state.gc_root_authorities(),
                                store,
                            },
                            TasklessNativeOwnerAuthority {
                                absence: absence.reborrow(),
                            },
                        );
                        let inventory = RunningRootInventory::new(scope, plan);
                        let mut zero = None;
                        let observed =
                            heap.observe_heap_with_root_inventory(term_lease, |admission| {
                                let inventory = inventory.admit(admission)?;
                                let excluded =
                                    Some((inventory.selected_mailbox_root_range(), off_heap));
                                let (roots, retained, post) =
                                    inventory.into_process_region_collection_parts();
                                zero = Some(retained);
                                Ok::<_, crate::root_inventory::RootInventoryAdmissionError>((
                                    roots, post, excluded,
                                ))
                            });
                        drop(zero);
                        observed.ok().map(|heap| (heap, 0))
                    },
                );
                let result = if literal_release {
                    lease.with_taskless_literal_release_scope(observe)
                } else {
                    lease.with_taskless_gc_scope(observe)
                }
                .ok()
                .flatten();
                lease.restore_origin().ok()?;
                result?
            }
            ResidentExecutionKind::RustHost => {
                let (directory, key) = self.host_attachments.active_identity(pid)?;
                if directory != generation {
                    return None;
                }
                let (state, residents, native_owner) = self
                    .split_rust_host_gc_owner(
                        pid,
                        directory,
                        crate::host_attachment::RustHostEffectPurpose::Live,
                    )
                    .ok()?;
                let mut lease = residents.lease_pid(pid).ok()??;
                let term_lease = state.term_domain_lease();
                let observe = crate::resident_store::rust_host_gc_callback(
                    |process: &mut dreamvm_process::Process,
                     mut heap: dreamvm_gc::ProcessTermScope<'_>,
                     store| {
                        let off_heap = process.flags.message_queue_data_off_heap;
                        let plan = RootCountPlan::rust_host(process);
                        let scope = RootScope::split_rust_host(
                            process,
                            RustHostResidentRootAuthorities {
                                state: state.gc_root_authorities(),
                                store,
                            },
                            native_owner.reborrow(),
                        );
                        let inventory = RustHostRootInventory::new(scope, plan);
                        let mut zero = None;
                        let observed =
                            heap.observe_heap_with_root_inventory(term_lease, |admission| {
                                let inventory = inventory.admit(admission)?;
                                let excluded =
                                    Some((inventory.selected_mailbox_root_range(), off_heap));
                                let (roots, retained, post) =
                                    inventory.into_process_region_collection_parts();
                                zero = Some(retained);
                                Ok::<_, crate::root_inventory::RootInventoryAdmissionError>((
                                    roots, post, excluded,
                                ))
                            });
                        drop(zero);
                        observed.ok().map(|heap| (heap, 0))
                    },
                );
                let result = if literal_release {
                    lease.with_rust_host_literal_release_scope(key, observe)
                } else {
                    lease.with_rust_host_gc_scope(key, observe)
                }
                .ok()
                .flatten();
                lease.restore_origin().ok()?;
                result?
            }
            _ => return None,
        };
        Some(crate::run_loop::selected_gc_trace_info(
            observation.0,
            observation.1,
            need,
        ))
    }

    /// Advance the current edge retained by the exact collection task purpose.
    /// Only the trace field leaves the task, and it returns before another slot.
    #[cfg(feature = "beam")]
    pub(crate) fn advance_pending_gc_start_trace(
        &mut self,
        pid: &DreamPid,
        port_table: &mut dreamvm_port::PortTable,
    ) -> Option<Result<(usize, std::thread::Result<()>), ()>> {
        let capture = self
            .with_gc_seat(pid, |seat| {
                let pending = seat.as_ref()?[0].as_ref()?;
                pending
                    .trace_capture()
                    .map(|(request, info)| (pending.generation(), request, info))
            })
            .flatten();
        if let Some((generation, request, info)) = capture {
            let info = match info {
                Some(info) => info,
                None => {
                    let Some(info) = self.qualify_pending_gc_start_info(pid) else {
                        return Some(Err(()));
                    };
                    let installed = self
                        .with_gc_seat_mut(pid, |seat| {
                            let pending = seat.as_mut()?.first_mut()?.as_mut()?;
                            if pending.generation() != generation {
                                return None;
                            }
                            *pending.trace_start_info_mut()? = Some(info);
                            Some(())
                        })
                        .flatten();
                    if installed.is_none() {
                        return Some(Err(()));
                    }
                    info
                }
            };
            // Capture may retain final user State, so it shares the existing
            // postlease publication owner instead of the collecting heap loan.
            let major = request.kind != dreamvm_term::RegionSetCollectionKind::Minor
                && !request.max_heap.check_minor_before_full;
            let trace = match PendingSelectedGcTrace::capture(
                self.vm_registries
                    .as_ref()
                    .expect("a traced collection retains its runtime"),
                pid.clone(),
                major,
                info,
            ) {
                Ok(trace) => trace,
                Err(()) => {
                    self.with_gc_seat_mut(pid, |seat| {
                        if let Some(pending) = seat.as_mut().and_then(|seat| seat[0].as_mut())
                            && pending.generation() == generation
                            && let Some(info) = pending.trace_start_info_mut()
                        {
                            *info = None;
                        }
                    });
                    return Some(Err(()));
                }
            };
            self.with_gc_seat_mut(pid, |seat| {
                let pending = seat
                    .as_mut()
                    .and_then(|seat| seat[0].as_mut())
                    .expect("original trace capture retains its GC purpose");
                assert_eq!(pending.generation(), generation);
                let phase = pending
                    .collection_phase_mut()
                    .expect("a capturing collection retains its phase");
                assert!(matches!(
                    phase,
                    Some(crate::run_loop::PendingSelectedGcPhase::CaptureStart(_))
                ));
                *phase = Some(crate::run_loop::PendingSelectedGcPhase::Start(request));
                let original = pending
                    .trace_mut()
                    .expect("original collection retains its trace field");
                assert!(original.is_none());
                *original = Some(trace);
            })
            .expect("original trace capture returns to its exact task");
        }
        let (generation, mut event) = self.with_gc_seat_mut(pid, |seat| {
            let pending = seat.as_mut()?[0].as_mut()?;
            let generation = pending.generation();
            Some((generation, pending.trace_mut()?.take()?))
        })??;
        let outcome = self.publish_gc_trace(port_table, &mut event);
        let restored = self.with_gc_seat_mut(pid, |seat| {
            let pending = seat
                .as_mut()
                .and_then(|seat| seat[0].as_mut())
                .expect("postlease callbacks retain the precollection task purpose");
            assert_eq!(
                pending.generation(),
                generation,
                "the start edge returns to its exact generation"
            );
            let trace = pending
                .trace_mut()
                .expect("the original collection phase retains its trace");
            assert!(trace.is_none());
            *trace = Some(event);
        });
        assert!(
            restored.is_some(),
            "a postlease start callback cannot withdraw its owning task"
        );
        Some(outcome)
    }

    /// Advance the existing frozen profile cohort after source lease restoration.
    #[cfg(feature = "beam")]
    pub(crate) fn advance_rootless_trace_postlease(
        &mut self,
        port_table: &mut dreamvm_port::PortTable,
        prepared: &mut PreparedSelectedRelationshipTrace,
    ) -> Result<(usize, std::thread::Result<()>), ()> {
        use crate::selected_tracer_event::SelectedTracerEventProgress as Progress;
        let prepared = &mut **prepared;
        // Every builtin route is already admitted. Prepare every module's
        // arguments before the first route, preserving the original route order.
        let mut terminal_failure = None;
        for event in &mut prepared.events {
            if let PreparedSelectedRelationshipTraceEvent::Module(event) = event {
                match event.prepare(64) {
                    Err(failure) => {
                        terminal_failure = Some(failure);
                        break;
                    }
                    Ok(Progress::Pending { work }) => {
                        prepared.work_charged = prepared.work_charged.saturating_add(work);
                        return Err(());
                    }
                    Ok(Progress::Complete { work }) => {
                        prepared.work_charged = prepared.work_charged.saturating_add(work);
                    }
                }
            }
        }
        let mut first = None;
        while terminal_failure.is_none()
            && first.is_none()
            && prepared.cursor < prepared.events.len()
        {
            let index = prepared.cursor;
            let clock_mode = prepared.clock_modes.get(index).copied().unwrap_or(0);
            if clock_mode != 0 {
                // Default enabled/3 precedes its clock. This is observation of
                // the same admitted endpoint, not another destination credit.
                let live = match &prepared.events[index] {
                    PreparedSelectedRelationshipTraceEvent::Process(delivery) => self
                        .state
                        .pid_directory_handle()
                        .resolve_route(delivery.destination_pid())
                        .is_ok(),
                    PreparedSelectedRelationshipTraceEvent::Port(event) => port_table
                        .selected_port_home(&event.port)
                        .map_err(|_| ())?
                        .is_some(),
                    PreparedSelectedRelationshipTraceEvent::RoutedPort { frame, .. } => port_table
                        .selected_port_home(&frame.as_ref().expect("original frame").port)
                        .map_err(|_| ())?
                        .is_some(),
                    _ => unreachable!("an admitted default clock retains its exact endpoint"),
                };
                prepared.clock_modes[index] = 0;
                if !live {
                    let event = std::mem::replace(
                        &mut prepared.events[index],
                        PreparedSelectedRelationshipTraceEvent::Complete,
                    );
                    prepared.cursor += 1;
                    if matches!(&event, PreparedSelectedRelationshipTraceEvent::Port(_)) {
                        let outcome = prepared
                            .ports
                            .as_mut()
                            .expect("original Port batch")
                            .discard_next_trace();
                        retain_first_panic(outcome.retire(), &mut first);
                    }
                    retain_first_panic(
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(event))),
                        &mut first,
                    );
                    continue;
                }
                let timestamp = dreamvm_trace::message::snapshot_timestamp(clock_mode);
                let (suffix, length) = encode_port_trace_clock(timestamp);
                let original_length = port_trace_clock_admission_length(clock_mode);
                let mut refused = None;
                match &mut prepared.events[index] {
                    PreparedSelectedRelationshipTraceEvent::Process(delivery) => {
                        delivery.select_call_trace_timestamp(timestamp);
                    }
                    PreparedSelectedRelationshipTraceEvent::Port(event) => {
                        event.parts.select_port_timestamp(timestamp);
                        if let Err(outcome) = prepared
                            .ports
                            .as_mut()
                            .expect("original admitted Port batch")
                            .complete_next_trace_suffix(original_length, &suffix[..length])
                        {
                            refused = Some(outcome);
                        }
                    }
                    PreparedSelectedRelationshipTraceEvent::RoutedPort { frame, .. } => {
                        let frame = frame.as_mut().expect("original unpublished frame");
                        frame
                            .parts
                            .as_mut()
                            .expect("original Port parts")
                            .select_port_timestamp(timestamp);
                        let payload = frame.payload.as_mut().expect("original encoded payload");
                        let prefix = payload.len() - original_length;
                        assert!(
                            prefix + length <= payload.capacity(),
                            "clock capacity precedes the effect"
                        );
                        payload.truncate(prefix);
                        payload.extend_from_slice(&suffix[..length]);
                    }
                    _ => unreachable!("only original builtin Port events complete a clock"),
                }
                if let Some(outcome) = refused {
                    // OTP's default trace callback ignores actual port_command
                    // failure. The accepted original effect is never replayed.
                    let event = std::mem::replace(
                        &mut prepared.events[index],
                        PreparedSelectedRelationshipTraceEvent::Complete,
                    );
                    prepared.cursor += 1;
                    retain_first_panic(outcome.retire(), &mut first);
                    retain_first_panic(
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(event))),
                        &mut first,
                    );
                    continue;
                }
            }
            if let PreparedSelectedRelationshipTraceEvent::Module(event) =
                &mut prepared.events[index]
            {
                let Some((context, _)) = self.selected_tracer_runtime() else {
                    terminal_failure =
                        Some(crate::selected_tracer_event::SelectedTracerEventFailure::Closed);
                    break;
                };
                let advanced = {
                    let mut environment = crate::SchedulerResourceCallbackEnv::new(self);
                    event.advance(&context, &mut environment, 64)
                };
                match advanced {
                    Ok(Ok(Progress::Pending { work })) => {
                        prepared.work_charged = prepared.work_charged.saturating_add(work);
                        return Err(());
                    }
                    Ok(Ok(Progress::Complete { work })) => {
                        prepared.work_charged = prepared.work_charged.saturating_add(work);
                    }
                    Ok(Err(failure)) => {
                        terminal_failure = Some(failure);
                        break;
                    }
                    Err(incident) => retain_first_panic(Err(incident), &mut first),
                }
            }
            if let PreparedSelectedRelationshipTraceEvent::RoutedPort { sender, frame } =
                &mut prepared.events[index]
            {
                let operation = HostOp::SelectedPortTraceFrame(
                    frame.take().expect("one original encoded frame"),
                );
                let queued = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    sender.send_recovering(operation)
                }));
                match queued {
                    Ok(Ok(())) => {
                        prepared.cursor += 1;
                        continue;
                    }
                    Ok(Err(rejected)) => {
                        let HostOp::SelectedPortTraceFrame(source) = rejected.into_op() else {
                            unreachable!("same original trace frame refused");
                        };
                        if port_table
                            .selected_port_home(&source.port)
                            .ok()
                            .flatten()
                            .is_none()
                        {
                            retain_first_panic(source.retire(false), &mut first);
                            prepared.cursor += 1;
                            continue;
                        }
                        *frame = Some(source);
                        return Err(());
                    }
                    Err(incident) => {
                        // A queue notification can panic after enqueue. The
                        // transferred source is never reconstructed or replayed.
                        retain_first_panic(Err(incident), &mut first);
                        prepared.cursor += 1;
                        continue;
                    }
                }
            }
            let event = std::mem::replace(
                &mut prepared.events[index],
                PreparedSelectedRelationshipTraceEvent::Complete,
            );
            prepared.cursor += 1;
            let settled = match event {
                PreparedSelectedRelationshipTraceEvent::Complete => Ok(()),
                PreparedSelectedRelationshipTraceEvent::RoutedPort { .. } => {
                    unreachable!("routed frames settle before cursor withdrawal")
                }
                PreparedSelectedRelationshipTraceEvent::Module(event) => event.retire(),
                PreparedSelectedRelationshipTraceEvent::Process(delivery) => self
                    .with_resident_owner(|owner| {
                        dreamvm_process::commit_prepared_resident_signal_delivery(owner, delivery)
                    })
                    .map(|_| ()),
                PreparedSelectedRelationshipTraceEvent::Port(event) => {
                    let outcome = prepared
                        .ports
                        .as_mut()
                        .expect("admitted port cohort remains owned")
                        .commit_next_contained(port_table)
                        .expect("admitted profile frame owns its port seat");
                    let delivered = outcome.delivered;
                    let mut first = outcome.retire().err();
                    let source_retirement = if delivered {
                        event.finish_after_port_commit()
                    } else {
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(event)))
                    };
                    retain_first_panic(source_retirement, &mut first);
                    first.map_or(Ok(()), Err)
                }
            };
            retain_first_panic(settled, &mut first);
        }
        if let Some(failure) = terminal_failure {
            retain_first_panic(Err(Box::new(failure)), &mut first);
        }
        if first.is_some() {
            // A typed terminal rejection settles this cohort without publishing
            // later routes. Sources and admitted seats retire outside guards.
            for event in prepared.events.drain(..) {
                let retired = match event {
                    PreparedSelectedRelationshipTraceEvent::Module(event) => event.retire(),
                    other => std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(other))),
                };
                retain_first_panic(retired, &mut first);
            }
            prepared.cursor = 0;
            let ports = prepared.ports.take();
            retain_first_panic(
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(ports))),
                &mut first,
            );
        }
        Ok((
            std::mem::take(&mut prepared.work_charged),
            first.map_or(Ok(()), Err),
        ))
    }

    #[cfg(feature = "beam")]
    pub(crate) fn install_parked_trace_admission_ready(
        &mut self,
        pid: &DreamPid,
    ) -> Result<(), dreamvm_error::ResumeFailure> {
        use dreamvm_error::{ResumeFailure, ResumeFailureKind};
        let mut lease = self
            .residents
            .lease_pid(pid)
            .map_err(|_| ResumeFailure::new(ResumeFailureKind::DestinationUnavailable, false))?
            .ok_or_else(|| ResumeFailure::new(ResumeFailureKind::DestinationUnavailable, false))?;
        let result = lease.with_active_beam(|scope| {
            let (task, _, _, resident) = scope.into_parts();
            if resident.process().status != ProcessStatus::TrapWaiting
                || resident.process().pending_trap.is_some()
                || task.interp.has_resident_exception()
            {
                return Err(ResumeFailure::new(ResumeFailureKind::Install, false));
            }
            task.interp
                .restore_parked_trace_admission()
                .map_err(|_| ResumeFailure::new(ResumeFailureKind::Install, false))
        });
        lease
            .restore_origin()
            .expect("trace admission restores its exact parked owner");
        result.map_err(|_| ResumeFailure::new(ResumeFailureKind::DestinationUnavailable, false))?
    }

    #[cfg(feature = "beam")]
    #[allow(
        clippy::result_large_err,
        reason = "refusal returns the original event for contained retirement outside the resident lease without allocating"
    )]
    pub(crate) fn take_selected_send_trace_event(
        &mut self,
        pid: &DreamPid,
        scheduler_id: u32,
    ) -> IndexedSelectedTraceEventLoan {
        self.residents
            .claim_current_thread()
            .map_err(|error| (error, None))?;
        let Some(mut lease) = self
            .residents
            .lease_pid(pid)
            .map_err(|error| (error, None))?
        else {
            return Ok(None);
        };
        let event = lease
            .with_active_beam(|scope| {
                let (task, _heap, _roots, _resident) = scope.into_parts();
                let Some(crate::task::PendingResidentMaterialization::Send(pending)) =
                    task.pending_resident_materialization.as_mut()
                else {
                    return None;
                };
                let crate::task::PendingResidentSend::Prepared { ordinary, .. } = pending else {
                    return None;
                };
                let index = ordinary.iter().position(|entry| {
                    matches!(
                        entry,
                        crate::task::PendingResidentOrdinarySendTrace::CustomRecipe { .. }
                            | crate::task::PendingResidentOrdinarySendTrace::ModuleEvent(_)
                            | crate::task::PendingResidentOrdinarySendTrace::CallbackReady(_)
                    )
                })?;
                let callback = matches!(
                    ordinary[index],
                    crate::task::PendingResidentOrdinarySendTrace::CallbackReady(_)
                );
                pending
                    .take_custom_trace_event_at(index, scheduler_id)
                    .map(|event| (index, callback, event))
            })
            .ok()
            .flatten();
        match lease.restore_origin() {
            Ok(()) => Ok(event),
            Err(error) => Err((error, event.map(|(_, _, event)| event))),
        }
    }

    #[cfg(feature = "beam")]
    #[allow(
        clippy::result_large_err,
        reason = "refusal returns the original event for contained retirement outside the resident lease without allocating"
    )]
    pub(crate) fn restore_selected_send_trace_event(
        &mut self,
        pid: &DreamPid,
        event: crate::selected_tracer_event::SelectedTracerEvent,
        disposition: crate::task::SelectedSendTraceEventDisposition,
    ) -> SelectedTraceEventLoan {
        let crate::task::SelectedSendTraceEventDisposition {
            index,
            callback,
            complete,
            work,
        } = disposition;
        let metrics = self
            .vm_registries
            .as_ref()
            .map(|vm| Arc::clone(&vm.runtime_metrics));
        let mut event = Some(event);
        if let Err(error) = self.residents.claim_current_thread() {
            return Err((error, event));
        }
        let mut lease = match self.residents.lease_pid(pid) {
            Ok(Some(lease)) => lease,
            Ok(None) => return Ok(event),
            Err(error) => return Err((error, event)),
        };
        let _ = lease.with_active_beam(|scope| {
            let (task, _heap, _roots, mut resident) = scope.into_parts();
            if let Some(crate::task::PendingResidentMaterialization::Send(pending)) =
                task.pending_resident_materialization.as_mut()
            {
                use crate::task::PendingResidentOrdinarySendTrace as Trace;
                let before = task.interp.current_slot_reductions();
                task.interp
                    .charge_reductions(u32::try_from(work).unwrap_or(u32::MAX));
                task.reduction_accounting
                    .acknowledge_published_charge(before, task.interp.current_slot_reductions());
                let spent = u64::try_from(work).unwrap_or(u64::MAX);
                let process = resident.process_mut();
                process.reductions = process.reductions.saturating_add(spent);
                if let Some(metrics) = &metrics {
                    metrics.add_reductions(spent);
                }

                let state = if callback && complete {
                    Trace::Dropped
                } else if callback {
                    Trace::CallbackReady(event.take().expect("one send event"))
                } else if complete {
                    Trace::PreparedModuleEvent(event.take().expect("one send event"))
                } else {
                    Trace::ModuleEvent(event.take().expect("one send event"))
                };
                pending.restore_custom_trace_event(index, state);
            }
        });
        match lease.restore_origin() {
            Ok(()) => Ok(event),
            Err(error) => Err((error, event)),
        }
    }

    /// Advance the same name cohort after restoring the original caller.
    #[cfg(feature = "beam")]
    pub(crate) fn advance_selected_name_trace(
        &mut self,
        pid: &DreamPid,
        table: &mut dreamvm_port::PortTable,
    ) -> Option<std::thread::Result<Result<SelectedTracerEventProgress, SelectedTracerEventFailure>>>
    {
        use crate::task::PendingResidentMaterialization as Purpose;
        let mut pending = self.with_beam_task_mut(pid, |task| {
            let Some(Purpose::NameRegistry(pending)) =
                task.pending_resident_materialization.as_ref()
            else {
                return None;
            };
            if pending.port_home.is_some() {
                return None;
            }
            match task.pending_resident_materialization.take() {
                Some(Purpose::NameRegistry(pending)) => Some(pending),
                _ => unreachable!("one original name cohort"),
            }
        })??;
        let outcome = self.advance_selected_name_trace_prefix(table, &mut pending);
        let work = match &outcome {
            Ok(Ok(
                SelectedTracerEventProgress::Pending { work }
                | SelectedTracerEventProgress::Complete { work },
            )) => *work,
            _ => 0,
        };
        if !matches!(outcome, Ok(Ok(_))) {
            pending.failure =
                Some(dreamvm_process::name_registry::SelectedNameRegistryRejection::Resource);
        }
        self.with_beam_task_mut(pid, |task| {
            assert!(task.pending_resident_materialization.is_none());
            task.charge_published_reductions(u32::try_from(work).unwrap_or(u32::MAX));
            task.pending_resident_materialization
                .set(Some(Purpose::NameRegistry(pending)));
        })
        .expect("postlease callbacks cannot withdraw the original name caller");
        let spent = u64::try_from(work).unwrap_or(u64::MAX);
        self.with_resident_mut(pid, |process| {
            process.reductions = process.reductions.saturating_add(spent);
        });
        if let Some(vm) = &self.vm_registries {
            vm.runtime_metrics.add_reductions(spent);
        }
        Some(outcome)
    }

    /// Prepare arguments before mutation, then publish the accepted prefix.
    /// Both the live caller and its terminal retirement retain this cursor.
    #[cfg(feature = "beam")]
    pub(crate) fn advance_selected_name_trace_prefix(
        &mut self,
        table: &mut dreamvm_port::PortTable,
        pending: &mut crate::task::PendingResidentNameRegistry,
    ) -> std::thread::Result<Result<SelectedTracerEventProgress, SelectedTracerEventFailure>> {
        use crate::task::PendingResidentNameRegistryTrace as Event;
        use SelectedTracerEventProgress as Progress;
        let mut work = 0usize;
        if pending.operation.is_some() {
            if pending.expected_target.is_none() {
                return Ok(Ok(Progress::Complete { work }));
            }
            for index in 0..pending.events.len() {
                if !matches!(
                    pending.events[index],
                    Some(Event::CustomRecipe { .. } | Event::ModuleEvent(_))
                ) {
                    continue;
                }
                let Some((_, scheduler_id)) = self.selected_tracer_runtime() else {
                    return Ok(Err(SelectedTracerEventFailure::Closed));
                };
                let mut event = pending
                    .take_custom_trace_event_at(index, scheduler_id)
                    .expect("one original argument preparation");
                let outcome = event.prepare(256);
                let complete = matches!(outcome, Ok(Progress::Complete { .. }));
                pending.events[index] = Some(if complete {
                    Event::PreparedModuleEvent(event)
                } else {
                    Event::ModuleEvent(event)
                });
                match outcome {
                    Ok(Progress::Complete { work: charged }) => work = work.saturating_add(charged),
                    Ok(Progress::Pending { work: charged }) => {
                        return Ok(Ok(Progress::Pending {
                            work: work.saturating_add(charged),
                        }));
                    }
                    Err(failure) => return Ok(Err(failure)),
                }
            }
            pending.documents_ready = true;
            return Ok(Ok(Progress::Complete { work }));
        }
        while pending.next < pending.events.len() {
            let index = pending.next;
            if matches!(
                pending.events[index],
                Some(Event::ModuleEvent(_) | Event::PreparedModuleEvent(_))
            ) {
                let Some((context, scheduler_id)) = self.selected_tracer_runtime() else {
                    return Ok(Err(SelectedTracerEventFailure::Closed));
                };
                let mut event = pending
                    .take_custom_trace_event_at(index, scheduler_id)
                    .expect("one accepted original name callback");
                let outcome = {
                    let mut environment = crate::SchedulerResourceCallbackEnv::new(self);
                    event.advance(&context, &mut environment, 256)
                };
                match outcome {
                    Ok(Ok(Progress::Complete { work: charged })) => {
                        work = work.saturating_add(charged);
                        pending.events[index] = Some(Event::Completed);
                        pending.next += 1;
                        event.retire()?;
                    }
                    Ok(Ok(Progress::Pending { work: charged })) => {
                        pending.events[index] = Some(Event::ModuleEvent(event));
                        return Ok(Ok(Progress::Pending {
                            work: work.saturating_add(charged),
                        }));
                    }
                    Ok(Err(failure)) => {
                        pending.events[index] = Some(Event::ModuleEvent(event));
                        return Ok(Err(failure));
                    }
                    Err(incident) => {
                        pending.events[index] = Some(Event::ModuleEvent(event));
                        return Err(incident);
                    }
                }
                continue;
            }
            let event = pending.events[index]
                .take()
                .expect("one original name trace route");
            pending.events[index] = Some(Event::Completed);
            match event {
                Event::Completed => pending.next += 1,
                Event::Process(delivery) => {
                    pending.next += 1;
                    self.with_resident_owner(|owner| {
                        dreamvm_process::commit_prepared_resident_signal_delivery(owner, delivery)
                    })?;
                }
                Event::Port(event) => {
                    let outcome = pending
                        .port_batch
                        .as_mut()
                        .expect("original admitted Port batch")
                        .commit_next_contained(table)
                        .expect("one admitted name frame");
                    pending.next += 1;
                    let delivered = outcome.delivered;
                    let mut incident = outcome.retire().err();
                    let retired = if delivered {
                        event.finish_after_port_commit()
                    } else {
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(event)))
                    };
                    retain_first_panic(retired, &mut incident);
                    if let Some(incident) = incident {
                        return Err(incident);
                    }
                }
                Event::RoutedPort(mut routed) => {
                    if !routed.advance(table) {
                        pending.events[index] = Some(Event::RoutedPort(routed));
                        return Ok(Ok(Progress::Pending { work }));
                    }
                    pending.next += 1;
                }
                Event::CustomRecipe { .. }
                | Event::ModuleEvent(_)
                | Event::PreparedModuleEvent(_)
                | Event::CallbackInFlight => {
                    unreachable!("all accepted callback arguments are prepared before mutation")
                }
            }
        }
        Ok(Ok(Progress::Complete { work }))
    }

    #[cfg(feature = "beam")]
    pub(crate) fn retire_stale_selected_name_traces(
        &mut self,
        pid: &DreamPid,
    ) -> std::thread::Result<bool> {
        self.residents
            .claim_current_thread()
            .expect("name cleanup stays on its home");
        let Some(mut lease) = self
            .residents
            .lease_pid(pid)
            .expect("name cleanup membership")
        else {
            return Ok(false);
        };
        let mut retired = None;
        let _ = lease.with_active_beam(|scope| {
            let (task, _, _, _) = scope.into_parts();
            if let Some(crate::task::PendingResidentMaterialization::NameRegistry(pending)) =
                task.pending_resident_materialization.as_mut()
            {
                let stale = pending.operation.is_some() && pending.expected_target.is_none();
                if !pending.retired_routes.is_empty() || (stale && !pending.events.is_empty()) {
                    retired = Some((
                        if stale {
                            std::mem::take(&mut pending.events)
                        } else {
                            Vec::new()
                        },
                        if stale {
                            pending.port_batch.take()
                        } else {
                            None
                        },
                        std::mem::take(&mut pending.retired_routes),
                        stale,
                    ));
                }
            }
        });
        let restored = lease.restore_origin();
        let Some((events, port_batch, routes, stale)) = retired else {
            restored.expect("name cleanup restores membership");
            return Ok(false);
        };
        let mut first = None;
        for event in events {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                use crate::task::PendingResidentNameRegistryTrace as Trace;
                match event {
                    Some(Trace::ModuleEvent(event) | Trace::PreparedModuleEvent(event)) => {
                        event.retire()
                    }
                    other => {
                        drop(other);
                        Ok(())
                    }
                }
            }))
            .unwrap_or_else(Err);
            retain_first_panic(result, &mut first);
        }
        retain_first_panic(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(port_batch))),
            &mut first,
        );
        retain_first_panic(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(routes))),
            &mut first,
        );
        if restored.is_err() && first.is_none() {
            first = Some(Box::new("name cleanup membership restoration failed"));
        }
        first.map_or(Ok(stale), Err)
    }

    /// Extract one event while preserving the exact resident queue membership.
    /// The returned event is advanced only after this scoped lease is restored.
    #[cfg(feature = "beam")]
    #[allow(
        clippy::result_large_err,
        reason = "refusal returns the original event for contained retirement outside the resident lease without allocating"
    )]
    pub(crate) fn take_selected_call_trace_event(
        &mut self,
        pid: &DreamPid,
        scheduler_id: u32,
    ) -> SelectedCallTraceCallbackLoan {
        self.residents
            .claim_current_thread()
            .map_err(|error| (error, None))?;
        let Some(mut lease) = self
            .residents
            .lease_pid(pid)
            .map_err(|error| (error, None))?
        else {
            return Ok(None);
        };
        let event = lease
            .with_active_beam(|scope| {
                let (task, _heap, _roots, _resident) = scope.into_parts();
                match task.pending_resident_materialization.as_mut() {
                    Some(crate::task::PendingResidentMaterialization::CallTrace(pending)) => {
                        pending.take_custom_trace_event(scheduler_id)
                    }
                    Some(crate::task::PendingResidentMaterialization::ExceptionFrom(pending)) => {
                        pending
                            .take_custom_trace_event(scheduler_id)
                            .map(crate::task::SelectedCallTraceCallback::Event)
                    }
                    _ => None,
                }
            })
            .ok()
            .flatten();
        match lease.restore_origin() {
            Ok(()) => Ok(event),
            Err(error) => Err((error, event)),
        }
    }

    /// Restore the exact event or return its retirement owner after the lease.
    #[cfg(feature = "beam")]
    #[allow(
        clippy::result_large_err,
        reason = "refusal returns the original event for contained retirement outside the resident lease without allocating"
    )]
    pub(crate) fn restore_selected_call_trace_event(
        &mut self,
        pid: &DreamPid,
        event: crate::task::SelectedCallTraceCallback,
        complete: bool,
        work: usize,
    ) -> SelectedCallTraceCallbackLoan {
        let vm = self.vm_registries.as_ref().map(Arc::clone);
        let metrics = self
            .vm_registries
            .as_ref()
            .map(|vm| Arc::clone(&vm.runtime_metrics));
        let mut event = Some(event);
        if let Err(error) = self.residents.claim_current_thread() {
            return Err((error, event));
        }
        let mut lease = match self.residents.lease_pid(pid) {
            Ok(Some(lease)) => lease,
            Ok(None) => return Ok(event),
            Err(error) => return Err((error, event)),
        };
        let _ = lease.with_active_beam(|scope| {
            let (task, _heap, _roots, mut resident) = scope.into_parts();
            if !matches!(
                task.pending_resident_materialization.as_ref(),
                Some(
                    crate::task::PendingResidentMaterialization::CallTrace(_)
                        | crate::task::PendingResidentMaterialization::ExceptionFrom(_)
                )
            ) {
                return;
            }
            // Publish callback work directly while retaining its debit in
            // the original logical allowance. The next fold owes no duplicate.
            task.charge_published_reductions(u32::try_from(work).unwrap_or(u32::MAX));
            let spent = u64::try_from(work).unwrap_or(u64::MAX);
            let process = resident.process_mut();
            process.reductions = process.reductions.saturating_add(spent);
            if let Some(metrics) = &metrics {
                metrics.add_reductions(spent);
            }
            match task.pending_resident_materialization.as_mut() {
                Some(crate::task::PendingResidentMaterialization::CallTrace(pending)) => {
                    if complete {
                        if event.as_ref().is_some_and(|event| matches!(
                            event.meta_probe_decision(),
                            Some(crate::selected_tracer_event::SelectedMetaTraceProbeDecision::Accepted)
                        )) {
                            let owner = event.take().expect("accepted probe retains its callback owner").into_meta_owner();
                            match task.interp.accept_selected_meta_trace_probe(&pending.request, owner) {
                                Ok(()) => pending.complete_custom_trace_event(),
                                Err(owner) => {
                                    task.interp.retain_resident_code_mutation_retirement(
                                        dreamvm_interp::ResidentCodeMutationRetirement::MetaCallback(owner),
                                    );
                                    let _ = task.interp.abort_selected_call_trace_emission(&pending.request);
                                    pending.complete_custom_trace_event();
                                }
                            }
                        } else {
                            if event.as_ref().is_some_and(|event| matches!(event.meta_probe_decision(),
                                Some(crate::selected_tracer_event::SelectedMetaTraceProbeDecision::Remove)))
                                && task.interp.selected_meta_trace_removal_is_current(&pending.request)
                                && let Some((session_id, key, revision)) = pending.request.meta_removal()
                                && let Some(vm) = vm.as_ref()
                                && let Some((generation, retired)) = dreamvm_bif_erlang::trace::remove_selected_meta_pattern_if_generation(vm, revision, session_id, key)
                            {
                                task.interp.finish_selected_meta_trace_removal(&pending.request, generation, retired);
                                pending.provider_generation = Some(generation);
                            }
                            pending.complete_custom_trace_event();
                        }
                    } else {
                        pending.restore_custom_trace_event(event.take().expect("one callback event"));
                    }
                }
                Some(crate::task::PendingResidentMaterialization::ExceptionFrom(pending)) => {
                    if complete {
                        pending.complete_custom_trace_event();
                    } else {
                        pending
                            .restore_custom_trace_event(match event.take().expect("one callback event") {
                                crate::task::SelectedCallTraceCallback::Event(event) => event,
                                crate::task::SelectedCallTraceCallback::MetaEmission(_) => unreachable!("exception emission retains an ordinary callback"),
                            });
                    }
                }
                _ => {}
            }
        });
        match lease.restore_origin() {
            Ok(()) => Ok(event),
            Err(error) => Err((error, event)),
        }
    }

    /// Publish the selected exit trace while the tracee is still resident.
    /// Admit each local batch and routed frame before publishing ordered routes.
    /// A refusal retains the exact prepared terminal for a later bounded step.
    #[cfg(feature = "beam")]
    pub(crate) fn prepare_preclose_selected_exit_traces(
        &self,
        port_table: &mut dreamvm_port::PortTable,
        selected: &mut PreparedSelectedResidentTerminal,
        scheduler_id: u32,
    ) -> (bool, Option<crate::host_attachment::HostPanic>) {
        use crate::task::SelectedPortTraceAdvance;
        use dreamvm_process::SelectedPreparedExitTrace;

        if selected.exit_routes.is_none() {
            let mut routes = Vec::new();
            if routes
                .try_reserve_exact(selected.prepared.cleanup.owner_exit().exit_trace_count())
                .is_err()
            {
                return (false, None);
            }
            for route in selected.take_exit_traces() {
                routes.push(match route {
                    SelectedPreparedExitTrace::Module {
                        module,
                        state,
                        flags,
                        parts,
                    } => SelectedScheduledExitTrace::Module(
                        crate::selected_tracer_event::SelectedTracerEvent::new(
                            module,
                            state,
                            parts,
                            flags,
                            scheduler_id,
                        )
                        .with_session_id(dreamvm_trace::registry::SESSION_DEFAULT),
                    ),
                    SelectedPreparedExitTrace::Process(delivery) => {
                        SelectedScheduledExitTrace::Process(delivery)
                    }
                    SelectedPreparedExitTrace::Port { port, parts } => {
                        SelectedScheduledExitTrace::Port(
                            crate::task::PendingSelectedPortTrace::new(port, parts),
                        )
                    }
                });
            }
            selected.exit_routes = Some(routes);
        }
        let selected = &mut **selected;
        let routes = selected
            .exit_routes
            .as_mut()
            .expect("exit source conversion is admitted before preparation");
        let mut work = 0;
        while selected.exit_prepare_cursor < routes.len() && work < 64 {
            let route = &mut routes[selected.exit_prepare_cursor];
            match route {
                SelectedScheduledExitTrace::Module(event) => match event.prepare(64) {
                    Ok(crate::selected_tracer_event::SelectedTracerEventProgress::Pending {
                        ..
                    }) => return (false, None),
                    Ok(crate::selected_tracer_event::SelectedTracerEventProgress::Complete {
                        ..
                    }) => {}
                    Err(failure) => {
                        let failed = std::mem::replace(route, SelectedScheduledExitTrace::Dropped);
                        if let SelectedScheduledExitTrace::Module(event) = failed
                            && let Err(incident) = event.retire()
                        {
                            crate::host_attachment::retire_panic_contained(incident);
                        }
                        selected.exit_prepare_cursor += 1;
                        return (false, Some(Box::new(failure)));
                    }
                },
                SelectedScheduledExitTrace::Process(_)
                | SelectedScheduledExitTrace::RoutedPort(_)
                | SelectedScheduledExitTrace::Dropped => {}
                SelectedScheduledExitTrace::Port(event) => match event.advance(4_096) {
                    SelectedPortTraceAdvance::Ready { .. } => {}
                    SelectedPortTraceAdvance::Pending { .. } => return (false, None),
                    SelectedPortTraceAdvance::Fatal { error, .. } => {
                        let discarded =
                            core::mem::replace(route, SelectedScheduledExitTrace::Dropped);
                        let retirement =
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                drop(discarded)
                            }));
                        if let Err(incident) = retirement {
                            crate::host_attachment::retire_panic_contained(incident);
                        }
                        selected.exit_prepare_cursor += 1;
                        return (false, Some(Box::new(error)));
                    }
                },
            }
            selected.exit_prepare_cursor += 1;
            work += 1;
        }
        if selected.exit_prepare_cursor < routes.len() {
            return (false, None);
        }
        // Qualify the original committed Home, not this scheduler's backing.
        // One closed route must not suppress another session's live tracer.
        for route in routes.iter_mut() {
            let SelectedScheduledExitTrace::Port(event) = route else {
                continue;
            };
            let home = port_table.selected_port_home(&event.port).ok().flatten();
            if home.is_some_and(|home| home != port_table.original_home()) {
                let original = core::mem::replace(route, SelectedScheduledExitTrace::Dropped);
                let SelectedScheduledExitTrace::Port(event) = original else {
                    unreachable!("same original encoded exit route");
                };
                match prepare_routed_port_trace(port_table, self.host_op_router.as_ref(), event) {
                    Ok(routed) => *route = SelectedScheduledExitTrace::RoutedPort(routed),
                    Err(event) => {
                        *route = SelectedScheduledExitTrace::Port(event);
                        return (false, None);
                    }
                }
            } else if home.is_none() || !port_table.is_port_open(&event.port).unwrap_or(false) {
                let discarded = core::mem::replace(route, SelectedScheduledExitTrace::Dropped);
                let retirement =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(discarded)));
                if let Err(incident) = retirement {
                    crate::host_attachment::retire_panic_contained(incident);
                }
            }
        }
        if selected.exit_port_batch.is_some() {
            return (true, None);
        }
        let port_count = routes
            .iter()
            .filter(|route| matches!(route, SelectedScheduledExitTrace::Port(_)))
            .count();
        if port_count == 0 {
            return (true, None);
        }
        let mut payloads = Vec::new();
        if payloads.try_reserve_exact(port_count).is_err() {
            return (false, None);
        }
        for route in routes.iter_mut() {
            if let SelectedScheduledExitTrace::Port(event) = route {
                payloads.push((
                    event.port.clone(),
                    event
                        .ready
                        .take()
                        .expect("each port exit event encoded before admission"),
                ));
            }
        }
        match port_table.prepare_selected_trace_port_batch(payloads) {
            Ok(batch) => {
                selected.exit_port_batch = Some(batch);
                (true, None)
            }
            Err((error, payloads)) => {
                let mut payloads = payloads.into_iter();
                for route in routes.iter_mut() {
                    if let SelectedScheduledExitTrace::Port(event) = route {
                        let (_, bytes) = payloads
                            .next()
                            .expect("each rejected port route returns one encoded frame");
                        event.ready = Some(bytes);
                    }
                }
                assert!(payloads.next().is_none());
                if error == dreamvm_port::SelectedTracePortBatchError::Storage {
                    (false, None)
                } else {
                    for route in routes.iter_mut() {
                        if matches!(route, SelectedScheduledExitTrace::Port(_)) {
                            let discarded =
                                core::mem::replace(route, SelectedScheduledExitTrace::Dropped);
                            let retirement =
                                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                    drop(discarded)
                                }));
                            if let Err(incident) = retirement {
                                crate::host_attachment::retire_panic_contained(incident);
                            }
                        }
                    }
                    (
                        true,
                        Some(Box::new("selected port exit trace route is invalid")),
                    )
                }
            }
        }
    }

    /// Publish the selected exit trace while the tracee is still resident.
    #[cfg(feature = "beam")]
    pub(crate) fn commit_prepared_selected_exit_trace(
        &mut self,
        port_table: &mut dreamvm_port::PortTable,
        selected: &mut PreparedSelectedResidentTerminal,
    ) -> (bool, std::thread::Result<()>) {
        use crate::selected_tracer_event::SelectedTracerEventProgress as Progress;
        let mut first = None;
        let selected = &mut **selected;
        let Some(routes) = selected.exit_routes.as_mut() else {
            return (true, Ok(()));
        };
        while selected.exit_publish_cursor < routes.len() {
            let index = selected.exit_publish_cursor;
            if let SelectedScheduledExitTrace::Module(event) = &mut routes[index] {
                let advanced = match self.selected_tracer_runtime() {
                    Some((context, _)) => {
                        let mut environment = crate::SchedulerResourceCallbackEnv::new(self);
                        event.advance(&context, &mut environment, 64)
                    }
                    None => Ok(Err(
                        crate::selected_tracer_event::SelectedTracerEventFailure::Closed,
                    )),
                };
                match advanced {
                    Ok(Ok(Progress::Pending { .. })) => return (false, first.map_or(Ok(()), Err)),
                    Ok(Ok(Progress::Complete { .. })) => {}
                    Ok(Err(failure)) => retain_first_panic(Err(Box::new(failure)), &mut first),
                    Err(incident) => retain_first_panic(Err(incident), &mut first),
                }
            }
            if let SelectedScheduledExitTrace::RoutedPort(routed) = &mut routes[index]
                && !routed.advance(port_table)
            {
                // The same terminal retains its source or accepted frame receipt.
                // Link and monitor publication must not pass this exit event.
                return (false, first.map_or(Ok(()), Err));
            }
            // Withdraw the accepted route before any effect or resource cleanup.
            // Pending above leaves its exact position and source intact.
            let route = std::mem::replace(&mut routes[index], SelectedScheduledExitTrace::Dropped);
            selected.exit_publish_cursor += 1;
            let settled = match route {
                SelectedScheduledExitTrace::Module(event) => event.retire(),
                SelectedScheduledExitTrace::Process(delivery) => self
                    .with_resident_owner(|owner| {
                        dreamvm_process::commit_prepared_resident_signal_delivery(owner, delivery)
                    })
                    .map(|_| ()),
                SelectedScheduledExitTrace::Port(event) => {
                    let published = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        selected
                            .exit_port_batch
                            .as_mut()
                            .and_then(|batch| batch.commit_next(port_table))
                            .expect("each port exit has one admitted frame")
                    }));
                    match published {
                        Ok(true) => event.finish_after_port_commit(),
                        Ok(false) => {
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(event)))
                        }
                        Err(incident) => {
                            retain_first_panic(
                                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                    drop(event)
                                })),
                                &mut first,
                            );
                            Err(incident)
                        }
                    }
                }
                SelectedScheduledExitTrace::RoutedPort(_) | SelectedScheduledExitTrace::Dropped => {
                    Ok(())
                }
            };
            retain_first_panic(settled, &mut first);
        }
        // Only exhausted seats remain; release their storage outside any lease.
        let retired = (selected.exit_routes.take(), selected.exit_port_batch.take());
        retain_first_panic(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(retired))),
            &mut first,
        );
        (true, first.map_or(Ok(()), Err))
    }

    /// Retain the accepted driver close behind its original published notice.
    #[cfg(feature = "beam")]
    pub(crate) fn retain_selected_driver_close_trace(
        &mut self,
        mut trace: PreparedSelectedPortCloseTrace,
        incident: Option<Box<dyn std::any::Any + Send>>,
        receipt: Option<dreamvm_resources::socket_delivery::ClosedSocketNoticeReceipt>,
    ) {
        assert!(self.pending_selected_host_relationship.is_none());
        trace.storage[0].completion =
            Some(SelectedPortCloseTraceCompletion::Driver { incident, receipt });
        self.pending_selected_host_relationship = Some(PendingSelectedHostRelationship(
            None,
            Some(trace),
            Vec::new(),
        ));
    }

    #[cfg(feature = "beam")]
    pub(crate) fn trace_delivered_source_prefix_pending(&self) -> bool {
        !self.pending_selected_receive_traces.is_empty()
            || self.residents.has_pending_process_trace_prefix()
    }

    #[cfg(feature = "beam")]
    pub(crate) fn prepare_read_output_trace(
        &mut self,
        table: &mut dreamvm_port::PortTable,
        original: &dreamvm_port::SelectedPortDelivery,
        scheduler_id: u32,
        arrival_out: &mut Option<dreamvm_process::PreparedResidentSignalDelivery>,
    ) -> Result<Option<PreparedSelectedPortCloseTrace>, Option<PreparedSelectedPortCloseTrace>>
    {
        let front = original;
        let (port, receiver, binary_mode, _, message) = front.parts();
        use dreamvm_port::PortMessage;
        let read_output = match message {
            PortMessage::Data(_) | PortMessage::LineData { .. } | PortMessage::RamReply { .. } => {
                true
            }
            PortMessage::Eof | PortMessage::ExitStatus(_) => false,
            // Accepted close/connect heads already authored their exact SEND event.
            PortMessage::Closed
            | PortMessage::Connected
            | PortMessage::DriverExit(_)
            | PortMessage::Exit
            | PortMessage::ReadEpisode(_)
            | PortMessage::ReadProgress => return Ok(None),
        };
        let Some(vm) = self.vm_registries.as_ref().map(Arc::clone) else {
            return Ok(None);
        };
        let domain = table.identity_domain().clone();
        let Some(identity) =
            dreamvm_trace::registry::SelectedPortTraceIdentity::qualify(port, &domain)
        else {
            return Ok(None);
        };
        let routes = {
            let sessions = vm
                .trace
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            sessions
                .selected_port_trace_routes(
                    &identity,
                    &domain,
                    dreamvm_trace::registry::SelectedPortTraceClass::Send,
                )
                .map_err(|_| None)?
        };
        if routes.routes().is_empty() {
            if let Err(incident) = routes.retire() {
                crate::host_attachment::retire_panic_contained(incident);
            }
            return Ok(None);
        }
        let mut storage = Vec::new();
        if storage.try_reserve_exact(1).is_err() {
            if let Err(incident) = routes.retire() {
                crate::host_attachment::retire_panic_contained(incident);
            }
            return Err(None);
        }
        storage.push(SelectedPortCloseTraceState {
            incident: None,
            send_closed: None,
            send_routes: None,
            connect_receive: None,
            connect_receive_routes: None,
            event: None,
            routes: Some(routes),
            retirement: None,
            unregister: None,
            unregister_event: None,
            closing_name_route: None,
            links: Vec::new(),
            downs: None,
            closed_delivery: None,
            connected_delivery: None,
            control_send: None,
            completion: None,
            output_delivery: None,
            close_sources: None,
            connect: None,
            input: None,
            control_schedule: None,
        });
        let mut trace = PreparedSelectedPortCloseTrace { storage };
        let route = match self.state.prepare_resident_delivery_route(receiver) {
            Ok(route) => route,
            Err(_) => return Err(Some(trace)),
        };
        let recipient_exists = route.is_some();
        if read_output && !recipient_exists {
            if let Err(incident) = trace.retire() {
                crate::host_attachment::retire_panic_contained(incident);
            }
            return Ok(None);
        }
        let (_, _, _, _, message) = original.parts();
        let plan =
            match dreamvm_port::prepare_selected_port_message_plan(port, message, binary_mode) {
                Ok(plan) => plan,
                Err(_) => {
                    if let Some(incident) = retire_selected_send_values(route) {
                        retain_first_panic(Err(incident), &mut trace.storage[0].incident);
                    }
                    return Err(Some(trace));
                }
            };
        let (payload, build_incident) = match dreamvm_gc::ProcessHeap::build_off_vm_owned_plan(
            self.state.term_domain_lease(),
            plan,
            |atom: erly_symbols::Atom| self.atom_table.intern(atom.as_str()),
        ) {
            Ok(result) => result,
            Err(_) => {
                if let Some(incident) = retire_selected_send_values(route) {
                    retain_first_panic(Err(incident), &mut trace.storage[0].incident);
                }
                return Err(Some(trace));
            }
        };
        if build_incident {
            tracing::error!(target: "dreamvm_sched::port_send", "output build retirement contained an incident");
        }
        // Both the notification and the arrival borrow one canonical graph.
        let arrival = if let Some(route) = route {
            let staged =
                match dreamvm_process::ResidentStagedMessage::try_from_selected_system_payload(
                    payload.clone(),
                    dreamvm_resources::SelectedMessageFrom::Port(port.clone()),
                ) {
                    Ok(staged) => staged,
                    Err(refused) => {
                        for incident in [
                            retire_selected_send_values(refused),
                            retire_selected_send_values(route),
                            retire_selected_send_values(payload),
                        ]
                        .into_iter()
                        .flatten()
                        {
                            retain_first_panic(Err(incident), &mut trace.storage[0].incident);
                        }
                        return Err(Some(trace));
                    }
                };
            match route.prepare_user_message_recover(staged) {
                Ok(arrival) => Some(arrival),
                Err((route, staged)) => {
                    for incident in [
                        retire_selected_send_values(route),
                        retire_selected_send_values(staged),
                        retire_selected_send_values(payload),
                    ]
                    .into_iter()
                    .flatten()
                    {
                        retain_first_panic(Err(incident), &mut trace.storage[0].incident);
                    }
                    return Err(Some(trace));
                }
            }
        } else {
            None
        };
        let event = prepare_selected_port_lifecycle_trace(
            &mut self.state,
            table,
            port,
            trace.storage[0]
                .routes
                .as_ref()
                .expect("original output routes")
                .routes(),
            SelectedPortLifecycleTrace::SendMessage {
                receiver,
                message: &payload,
                recipient_exists,
            },
            Some(scheduler_id),
            self.host_op_router
                .as_ref()
                .map(|router| router.senders.as_slice()),
        );
        if let Some(incident) = retire_selected_send_values(payload) {
            retain_first_panic(Err(incident), &mut trace.storage[0].incident);
        }
        match event {
            Ok(event) => trace.storage[0].event = Some(event),
            Err(()) => {
                if let Some(incident) = retire_selected_send_values(arrival) {
                    retain_first_panic(Err(incident), &mut trace.storage[0].incident);
                }
                return Err(Some(trace));
            }
        }
        *arrival_out = arrival;
        Ok(Some(trace))
    }

    /// Finish the process domain at its original restored issuer seat. All
    /// default-source retirement precedes release of the original exclusion.
    #[cfg(feature = "beam")]
    fn complete_exclusive_trace_process_domain(
        &mut self,
        pid: &DreamPid,
        count: usize,
        live_ports: usize,
        port_table: Option<&dreamvm_port::PortTable>,
    ) -> Result<std::thread::Result<bool>, dreamvm_error::SelectedTraceChangeOutcome> {
        let operation = self
            .with_beam_task(pid, |task| {
                task.interp.resident_trace_process_domain_operation()
            })
            .flatten();
        let mut first = None;
        let port_matches = if let Some(op) = operation.as_ref() {
            self.collect_port_trace_matches(port_table, op, &mut first)?
        } else {
            0
        };
        let total_count =
            if let Some(op) = operation.as_ref() {
                match op.request.target {
                    dreamvm_error::YieldingTraceTarget::Ports { .. } => port_matches,
                    dreamvm_error::YieldingTraceTarget::All { .. } => count
                        .checked_add(port_matches)
                        .ok_or(dreamvm_error::SelectedTraceChangeOutcome::Retired)?,
                    _ => count,
                }
            } else {
                count
            };
        let result = self.publish_exclusive_trace_process_domain(
            pid,
            total_count,
            live_ports,
            operation.as_ref(),
        );
        let retirement = operation.map_or(Ok(()), |operation| operation.retire());
        retain_first_panic(retirement, &mut first);
        match result {
            Ok(Err(incident)) => {
                retain_first_panic(Err(incident), &mut first);
                Ok(Err(first.expect("original default-publication incident")))
            }
            result => match first {
                None => result,
                Some(incident) => Ok(Err(incident)),
            },
        }
    }

    #[cfg(feature = "beam")]
    fn publish_exclusive_trace_process_domain(
        &mut self,
        pid: &DreamPid,
        count: usize,
        live_ports: usize,
        operation: Option<&Arc<dreamvm_resources::trace_lifecycle::TraceLifecycleProcessOperation>>,
    ) -> Result<std::thread::Result<bool>, dreamvm_error::SelectedTraceChangeOutcome> {
        use dreamvm_error::SelectedTraceChangeOutcome as Outcome;
        use dreamvm_trace::registry::{
            SelectedTraceePublication, SelectedTraceePublicationRejection as Rejection,
        };
        let Some(Some(Some((session_id, mask)))) = self.with_beam_task(pid, |task| {
            task.interp
                .with_resident_trace_process_domain_exclusive(|exclusive| {
                    exclusive.disable_all_spec()
                })
        }) else {
            return Ok(Ok(false));
        };
        // The global canonical Live index excludes every private reservation.
        // Port tracer destinations remain ordinary process associations.
        let includes_ports = self.with_beam_task(pid, |task| {
            task.interp.resident_trace_process_domain_includes_ports()
        }) == Some(true);
        let count = if operation.is_none() && includes_ports {
            count.checked_add(live_ports).ok_or(Outcome::Retired)?
        } else {
            count
        };
        let include_future_processes = operation.as_ref().is_none_or(|operation| {
            matches!(
                operation.request.target,
                dreamvm_error::YieldingTraceTarget::Processes {
                    include_future: true
                } | dreamvm_error::YieldingTraceTarget::All {
                    include_future: true
                }
            )
        });
        let include_future_ports = operation.as_ref().is_some_and(|operation| {
            matches!(
                operation.request.target,
                dreamvm_error::YieldingTraceTarget::Ports {
                    include_future: true
                } | dreamvm_error::YieldingTraceTarget::All {
                    include_future: true
                }
            )
        });
        let publish_process = include_future_processes
            && (operation.is_none() || mask & dreamvm_trace::flags::PROCESS_TRACEE_FLAGS != 0);
        let publish_port =
            include_future_ports && mask & dreamvm_trace::flags::PORT_TRACEE_FLAGS != 0;

        if !publish_process && !publish_port {
            let exclusive = self.with_beam_task_mut(pid, |task| {
                task.interp.complete_resident_trace_process_domain(count)
            });
            drop(exclusive);
            return Ok(Ok(true));
        }
        let vm = self.vm_registries.as_deref().ok_or(Outcome::Retired)?;
        let reservation;
        let mut publication_processes = None;
        let mut publication_ports = None;
        let mut displaced = None;
        let mut displaced_ports = None;
        let mut port_retirement = None;
        let committed = {
            let mut sessions = vm
                .trace
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            reservation = Some(if operation.is_none() && includes_ports {
                match sessions.prepare_selected_port_trace_disable_all(session_id) {
                    Ok(reservation) => reservation,
                    Err(Rejection::Allocation) => return Ok(Ok(false)),
                    Err(Rejection::MissingSession) => return Err(Outcome::MissingSession),
                    Err(Rejection::IdentityExhausted) => return Err(Outcome::Retired),
                }
            } else {
                match sessions.reserve_selected_tracee(session_id, 0) {
                    Ok(reservation) => reservation,
                    Err(Rejection::Allocation) => return Ok(Ok(false)),
                    Err(Rejection::MissingSession) => return Err(Outcome::MissingSession),
                    Err(Rejection::IdentityExhausted) => return Err(Outcome::Retired),
                }
            });
            if let Some(operation) = &operation {
                use dreamvm_error::YieldingTraceDestination;
                use dreamvm_trace::registry::{
                    SelectedTraceDestination as Destination,
                    SelectedTraceeAssociation as Association,
                };
                let association = match &operation.request.destination {
                    Some(YieldingTraceDestination::Process(pid)) => {
                        Some(Association::Direct(Destination::Process(pid.clone())))
                    }
                    Some(YieldingTraceDestination::Port(port)) => {
                        Some(Association::Direct(Destination::Port(port.clone())))
                    }
                    Some(YieldingTraceDestination::Module { module, state }) => {
                        Some(Association::Direct(Destination::Module {
                            module: module.clone(),
                            state: state.clone(),
                        }))
                    }
                    None if operation.request.enable => operation
                        .session
                        .as_ref()
                        .map(|session| Association::Session(Arc::downgrade(session))),
                    None => None,
                };
                if publish_process {
                    let mask = operation.request.flags & dreamvm_trace::flags::PROCESS_TRACEE_FLAGS;
                    let old = sessions
                        .selected_new_process_trace(session_id)
                        .map_or(0, |(flags, _)| *flags);
                    let flags = if operation.request.enable {
                        old | mask
                    } else {
                        old & !mask
                    };
                    publication_processes = match association.as_ref() {
                        Some(association) if flags != 0 => Some(SelectedTraceePublication::Set {
                            flags,
                            association: association.clone(),
                        }),
                        _ => Some(SelectedTraceePublication::Remove),
                    };
                }
                if publish_port {
                    let mask = operation.request.flags & dreamvm_trace::flags::PORT_TRACEE_FLAGS;
                    let old = sessions
                        .selected_new_port_trace(session_id)
                        .map_or(0, |(flags, _)| *flags);
                    let flags = if operation.request.enable {
                        old | mask
                    } else {
                        old & !mask
                    };
                    publication_ports = match association.as_ref() {
                        Some(association) if flags != 0 => Some(SelectedTraceePublication::Set {
                            flags,
                            association: association.clone(),
                        }),
                        _ => Some(SelectedTraceePublication::Remove),
                    };
                }
            } else {
                publication_processes = match sessions.selected_new_process_trace(session_id) {
                    Some((flags, association)) if flags & !mask != 0 => {
                        Some(SelectedTraceePublication::Set {
                            flags: flags & !mask,
                            association: association.clone(),
                        })
                    }
                    _ => Some(SelectedTraceePublication::Remove),
                };
            }
            let mut publish = || {
                self.with_beam_task(pid, |task| {
                    task.interp
                        .with_resident_trace_process_domain_exclusive(|exclusive| {
                            exclusive.with_current(|| {
                                if let Some(pub_proc) = publication_processes.take() {
                                    displaced = sessions
                                        .publish_selected_new_process_trace(
                                            reservation.as_ref().expect("same prepared session"),
                                            pub_proc,
                                        )
                                        .expect("same guard retains the prepared session");
                                }
                                if let Some(pub_port) = publication_ports.take() {
                                    displaced_ports = sessions
                                        .publish_selected_new_port_trace(
                                            reservation.as_ref().expect("same prepared session"),
                                            pub_port,
                                        )
                                        .expect("same guard retains the prepared session");
                                }
                                if operation.is_none() && includes_ports {
                                    port_retirement =
                                        Some(sessions.commit_selected_port_trace_disable_all(
                                            reservation.as_ref().expect("same prepared session"),
                                        ));
                                }
                            })
                        })
                })
                .flatten()
                .flatten()
                .is_some()
            };
            if let Some(operation) = &operation {
                let domain = self.state.identity_domain().clone();
                let mut committed = false;
                match operation
                    .admission
                    .with_publication_permission(&domain, &mut || {
                        committed = publish();
                    }) {
                    Ok(Ok(())) => committed,
                    Ok(Err(_)) => return Err(Outcome::Retired),
                    Err(incident) => return Ok(Err(incident)),
                }
            } else {
                publish()
            }
        };
        let mut first = None;
        retain_first_panic(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(reservation))),
            &mut first,
        );
        retain_first_panic(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(publication_processes))),
            &mut first,
        );
        retain_first_panic(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(publication_ports))),
            &mut first,
        );
        retain_first_panic(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(displaced))),
            &mut first,
        );
        retain_first_panic(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(displaced_ports))),
            &mut first,
        );
        if let Some(port_retirement) = port_retirement {
            retain_first_panic(port_retirement.retire(), &mut first);
        }
        if let Some(incident) = first {
            let controls = self
                .with_beam_task_mut(pid, |task| task.interp.fail_resident_trace_process_domain());
            drop(controls);
            return Ok(Err(incident));
        }
        if !committed {
            return Ok(Ok(false));
        }
        let exclusive = self.with_beam_task_mut(pid, |task| {
            task.interp.complete_resident_trace_process_domain(count)
        });
        drop(exclusive);
        Ok(Ok(true))
    }

    /// Retire obsolete operation scratch only after restoring the prior owner.
    /// The grant owns the cursor; a probe never grants visitation on its own.
    #[cfg(feature = "beam")]
    pub(crate) fn retire_stale_exclusive_trace_probe(
        &mut self,
        current: Option<&dreamvm_resources::trace_lifecycle::TraceLifecycleRequest>,
    ) -> std::thread::Result<()> {
        let keep = self.exclusive_trace_probe.as_ref().is_some_and(|probe| {
            current.is_some_and(|request| {
                request.same_operation(&probe.request) && request.is_exclusive()
            })
        });
        if !keep && let Some(probe) = self.exclusive_trace_probe.take() {
            probe.probe.retire()?;
        }
        Ok(())
    }

    #[cfg(feature = "beam")]
    fn collect_port_trace_matches(
        &mut self,
        port_table: Option<&dreamvm_port::PortTable>,
        operation: &dreamvm_resources::trace_lifecycle::TraceLifecycleProcessOperation,
        first: &mut Option<crate::host_attachment::HostPanic>,
    ) -> Result<usize, dreamvm_error::SelectedTraceChangeOutcome> {
        use dreamvm_error::SelectedTraceChangeOutcome as Outcome;
        let Some(port_table) = port_table else {
            return Ok(0);
        };
        if !matches!(
            operation.request.target,
            dreamvm_error::YieldingTraceTarget::Ports { .. }
                | dreamvm_error::YieldingTraceTarget::All { .. }
        ) {
            return Ok(0);
        }
        let port_flags = operation.request.flags & dreamvm_trace::flags::PORT_TRACEE_FLAGS;
        if port_flags == 0 {
            return Ok(0);
        }
        let ports = match port_table.selected_ports_plan() {
            Ok(dreamvm_port::ResidentPortBuildPlan::Ports(ports)) => ports,
            _ => return Ok(0),
        };
        let mut port_matches = 0;
        let mut port_req = operation.request.clone();
        port_req.flags = port_flags;
        for port in ports {
            port_req.target = dreamvm_error::YieldingTraceTarget::Port(port.clone());
            let settlement = self.settle_selected_port_trace_change(
                &port,
                &port_req,
                Some(&operation.admission),
                None,
            );
            if let Some((outcome, incident)) = settlement {
                if let Some(inc) = incident {
                    retain_first_panic(Err(inc), first);
                }
                match outcome {
                    Outcome::Applied { .. } => {
                        port_matches += 1;
                    }
                    Outcome::Badarg | Outcome::TargetGone => {
                        // Conflicting tracer on port, or dead/closing port; skip per OTP semantics
                    }
                    other => return Err(other),
                }
            }
        }
        Ok(port_matches)
    }

    /// Visit canonical process seats while ordinary opcodes and arrivals pause.
    /// The original global operation owns reservation and result; this home owns
    /// only its installed grant and scalar position. Every displaced association
    /// leaves both registry and coordinator loans before retirement.
    #[cfg(feature = "beam")]
    pub(crate) fn advance_exclusive_trace_process_visits(
        &mut self,
        owner: &mut dreamvm_resources::trace_lifecycle::TraceLifecycleOwnerGrant,
        request: &dreamvm_resources::trace_lifecycle::TraceLifecycleRequest,
        budget: usize,
        live_ports: usize,
        port_table: Option<&dreamvm_port::PortTable>,
    ) -> Result<std::thread::Result<bool>, dreamvm_error::SelectedTraceChangeOutcome> {
        use dreamvm_error::SelectedTraceChangeOutcome as Outcome;
        use dreamvm_trace::registry::{
            SelectedTraceePrepareRejection as Prepare,
            SelectedTraceePublicationRejection as Rejection,
        };
        // Poll only the original issuer purpose under its ordinary task loan.
        // The installed home scans physical seats, never a second PID cohort.
        let issuer_extent = self.residents.shutdown_resident_seat_count();
        for _ in 0..budget {
            let Some(seat) = owner.next_issuer_seat(request, issuer_extent) else {
                break;
            };
            if let Some(pid) = self
                .residents
                .live_resident_pid_at_seat(seat)
                .map_err(|_| Outcome::Retired)?
            {
                match self.with_beam_task_mut(&pid, |task| {
                    task.interp
                        .poll_resident_yielding_trace_process_domain(request)
                }) {
                    Some(Ok(Some(count))) => {
                        match self.complete_exclusive_trace_process_domain(
                            &pid, count, live_ports, port_table,
                        ) {
                            Ok(Ok(true)) => return Ok(Ok(true)),
                            Ok(Ok(false)) => {}
                            Ok(Err(incident)) => return Ok(Err(incident)),
                            Err(error) => {
                                let controls = self.with_beam_task_mut(&pid, |task| {
                                    task.interp.fail_resident_trace_process_domain()
                                });
                                drop(controls);
                                return Err(error);
                            }
                        }
                    }
                    Some(Err(_)) => {
                        let _ = owner.fail_process_visit(request);
                        let controls = self.with_beam_task_mut(&pid, |task| {
                            task.interp.fail_resident_trace_process_domain()
                        });
                        drop(controls);
                        return Err(Outcome::Retired);
                    }
                    _ => {}
                }
            }
        }
        let vm = self
            .vm_registries
            .as_ref()
            .map(Arc::clone)
            .ok_or(Outcome::Retired)?;
        let extent = self.residents.shutdown_resident_seat_count();
        let mut first = None;
        for _ in 0..budget {
            let Some(visit) = owner.process_visit(request, extent) else {
                return Ok(Ok(false));
            };
            if visit.next == visit.extent {
                return Ok(first.map_or(Ok(true), Err));
            }
            let pid = self
                .residents
                .live_resident_pid_at_seat(visit.next)
                .map_err(|_| Outcome::Retired)?;
            let Some(pid) = pid else {
                let op = visit.operation.as_ref().and_then(|w| w.upgrade());
                let mut incident = None;
                retain_first_panic(op.map_or(Ok(()), |op| op.retire()), &mut incident);
                if let Some(inc) = incident {
                    retain_first_panic(Err(inc), &mut first);
                }
                if owner
                    .commit_process_visit(request, visit.next, 0, || ())
                    .map_err(|_| Outcome::Retired)?
                    .is_none()
                {
                    return Ok(first.map_or(Ok(false), Err));
                }
                continue;
            };
            if let Some(operation) = &visit.operation {
                // Upgrade outside the coordinator, registry and resident loans.
                // The original issuer retains this source until revocation or
                // release, so a current exclusive visit cannot lose it.
                let Some(operation) = operation.upgrade() else {
                    assert!(
                        !request.is_exclusive(),
                        "current exclusive process operation retains its issuer source"
                    );
                    return Ok(Ok(false));
                };
                let target_affects_processes = matches!(
                    operation.request.target,
                    dreamvm_error::YieldingTraceTarget::Processes { .. }
                        | dreamvm_error::YieldingTraceTarget::All { .. }
                );
                let progress = (|| {
                    if !target_affects_processes
                        || operation.request.flags & dreamvm_trace::flags::PROCESS_TRACEE_FLAGS == 0
                    {
                        if owner
                            .commit_process_visit(request, visit.next, 0, || ())
                            .map_err(|_| Outcome::Retired)?
                            .is_none()
                        {
                            return Ok(Ok(false));
                        }
                        return Ok(Ok(true));
                    }
                    let mut proc_req = operation.request.clone();
                    proc_req.flags &= dreamvm_trace::flags::PROCESS_TRACEE_FLAGS;
                    let matching = self.exclusive_trace_probe.as_ref().is_some_and(|probe| {
                        probe.request.same_operation(request)
                            && probe.seat == visit.next
                            && probe.pid == pid
                    });
                    if !matching {
                        if let Some(probe) = self.exclusive_trace_probe.take()
                            && let Err(incident) = probe.probe.retire()
                        {
                            return Ok(Err(incident));
                        }
                        let Some(probe) =
                            self.prepare_selected_trace_change_probe(&pid, &proc_req)?
                        else {
                            return Ok(Ok(false));
                        };
                        self.exclusive_trace_probe = Some(ExclusiveTraceProcessProbe {
                            request: request.clone(),
                            seat: visit.next,
                            pid: pid.clone(),
                            probe,
                        });
                    }
                    let mut retained = self
                        .exclusive_trace_probe
                        .take()
                        .expect("the current physical seat retains its original probe");
                    let step = self.advance_selected_trace_change_probe(
                        &pid,
                        &proc_req,
                        &operation.admission,
                        &mut retained.probe,
                    );
                    let settlement = match step {
                        Ok(Ok(SelectedTraceProbeStep::Advanced)) => {
                            self.exclusive_trace_probe = Some(retained);
                            return Ok(Ok(true));
                        }
                        Ok(Ok(SelectedTraceProbeStep::Retry)) => {
                            self.exclusive_trace_probe = Some(retained);
                            return Ok(Ok(false));
                        }
                        Ok(Ok(SelectedTraceProbeStep::Ready)) => self
                            .settle_selected_owner_trace_change(
                                &pid,
                                &proc_req,
                                port_table,
                                Some(&operation.admission),
                                Some(&retained.probe),
                                Some((owner, request, visit.next)),
                            ),
                        Ok(Err(outcome)) => Some((outcome, None)),
                        Err(incident) => Some((Outcome::Retired, Some(incident))),
                    };
                    let Some((outcome, mut incident)) = settlement else {
                        self.exclusive_trace_probe = Some(retained);
                        return Ok(Ok(false));
                    };
                    retain_first_panic(retained.probe.retire(), &mut incident);
                    if let Some(incident) = incident {
                        return Ok(Err(incident));
                    }
                    match outcome {
                        Outcome::Applied { .. } => {}
                        // OTP start_trace skips an existing active unequal tracer.
                        // It is neither an error nor an affected process.
                        Outcome::Badarg => {
                            if owner
                                .commit_process_visit(request, visit.next, 0, || ())
                                .map_err(|_| Outcome::Retired)?
                                .is_none()
                            {
                                return Ok(Ok(false));
                            }
                        }
                        other => return Err(other),
                    }
                    Ok(Ok(true))
                })();
                let mut incident = None;
                let progress = match progress {
                    Ok(Err(original)) => {
                        incident = Some(original);
                        Ok(Ok(false))
                    }
                    other => other,
                };
                retain_first_panic(operation.retire(), &mut incident);
                if let Some(incident) = incident {
                    return Ok(Err(incident));
                }
                match progress? {
                    Ok(true) => continue,
                    other => return Ok(other),
                }
            }
            let mut prepared;
            let reservation;
            let mut displaced = None;
            let mut publication_pid = Some(pid.clone());
            let applied = {
                let mut sessions = vm
                    .trace
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                reservation = Some(
                    match sessions.reserve_selected_tracee(visit.session_id, 0) {
                        Ok(reservation) => reservation,
                        Err(Rejection::Allocation) => return Ok(first.map_or(Ok(false), Err)),
                        Err(Rejection::MissingSession) => return Err(Outcome::MissingSession),
                        Err(Rejection::IdentityExhausted) => return Err(Outcome::Retired),
                    },
                );
                prepared = Some(
                    match sessions.prepare_selected_tracee_change::<()>(
                        visit.session_id,
                        &pid,
                        false,
                        visit.mask,
                        None,
                        |_, _| Ok(false),
                        |_, _| Ok(false),
                    ) {
                        Ok(prepared) => prepared,
                        Err(Prepare::MissingSession) => return Err(Outcome::MissingSession),
                        Err(_) => return Err(Outcome::Retired),
                    },
                );
                let aggregate = prepared
                    .as_ref()
                    .expect("prepared current row")
                    .aggregate_process_flags;
                owner
                    .commit_process_visit(request, visit.next, 1, || {
                        self.with_resident_ops(|ops| {
                            ops.with_selected_tracee_aggregate(&pid, aggregate, || {
                                displaced = sessions
                                    .publish_selected_tracee(
                                        reservation.as_ref().expect("preadmitted session"),
                                        publication_pid.take().expect("preadmitted exact PID"),
                                        prepared.take().expect("one prepared row").publication,
                                    )
                                    .expect("the same registry guard keeps the exact row");
                            })
                        })
                    })
                    .map_err(|_| Outcome::Retired)?
            };
            let trace_route_published = applied.flatten().is_some() && displaced.is_some();
            if trace_route_published && let Some(barrier) = self.state.trace_code_barrier() {
                barrier();
            }
            // These owners are declared before both guards. Even refusal or
            // takeover retires unchanged preparation only after those guards end.
            retain_first_panic(
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(reservation))),
                &mut first,
            );
            retain_first_panic(
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(prepared))),
                &mut first,
            );
            retain_first_panic(
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(displaced))),
                &mut first,
            );
            if let Some(incident) = first.take() {
                return Ok(Err(incident));
            }
            if applied.is_none() {
                return Ok(Ok(false));
            }
            assert!(
                applied.flatten().is_some(),
                "exclusive published seat remains this owner's live row"
            );
        }
        Ok(first.map_or(Ok(false), Err))
    }

    #[cfg(feature = "beam")]
    pub(crate) fn prepare_selected_trace_change_probe(
        &mut self,
        target: &DreamPid,
        request: &dreamvm_error::YieldingTrace4Request,
    ) -> Result<
        Option<Box<dreamvm_process::SelectedTraceChangeProbe>>,
        dreamvm_error::SelectedTraceChangeOutcome,
    > {
        use dreamvm_error::{SelectedTraceChangeOutcome as Outcome, YieldingTrace4Purpose};
        use dreamvm_trace::registry::{
            SelectedTraceDestination as Destination, SelectedTraceeAssociation as Association,
            SelectedTraceePublicationRejection as Rejection,
        };
        let vm = self.vm_registries.as_ref().ok_or(Outcome::Retired)?;
        let mut session_pin = None;
        let mut sessions = vm
            .trace
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let port_identity = match &request.target {
            dreamvm_error::YieldingTraceTarget::Port(port) => Some(
                dreamvm_trace::registry::SelectedPortTraceIdentity::qualify(
                    port,
                    self.state.identity_domain(),
                )
                .ok_or(Outcome::Badarg)?,
            ),
            _ => None,
        };
        if let Some(identity) = &port_identity {
            match vm.system_profile_port_is_alive(identity.port()) {
                Some(true) => {}
                Some(false) => return Err(Outcome::TargetGone),
                None => return Err(Outcome::Retired),
            }
        }
        let reserved = if port_identity.is_some() {
            sessions.reserve_selected_port_tracee(request.session_id, 1)
        } else {
            sessions.reserve_selected_tracee(request.session_id, 1)
        };
        let reservation = match reserved {
            Ok(reservation) => reservation,
            Err(Rejection::Allocation) => return Ok(None),
            Err(Rejection::MissingSession) => return Err(Outcome::MissingSession),
            Err(Rejection::IdentityExhausted) => return Err(Outcome::Retired),
        };
        let proposed = if request.enable
            || (port_identity.is_some() && request.destination.is_some())
            || matches!(request.purpose, YieldingTrace4Purpose::MatchAction { .. })
        {
            match &request.destination {
                Some(dreamvm_error::YieldingTraceDestination::Process(pid)) => {
                    Some(Association::Direct(Destination::Process(pid.clone())))
                }
                Some(dreamvm_error::YieldingTraceDestination::Port(port)) => {
                    Some(Association::Direct(Destination::Port(port.clone())))
                }
                Some(dreamvm_error::YieldingTraceDestination::Module { module, state }) => {
                    Some(Association::Direct(Destination::Module {
                        module: module.clone(),
                        state: state.clone(),
                    }))
                }
                None if matches!(request.purpose, YieldingTrace4Purpose::MatchAction { .. }) => {
                    None
                }
                None => {
                    session_pin = sessions.selected_session_handle(request.session_id);
                    session_pin
                        .as_ref()
                        .map(|handle| Association::Session(Arc::downgrade(handle)))
                }
            }
        } else {
            None
        };
        let snapshot = match &port_identity {
            Some(identity) => sessions.snapshot_selected_port_tracee(
                reservation,
                identity,
                self.state.identity_domain(),
            ),
            None => sessions.snapshot_selected_tracee(reservation, target),
        };
        drop(sessions);
        drop(session_pin);
        let mut comparison = None;
        let mut associations_match = Some(false);
        if let (Some((flags, old)), Some(proposed)) = (snapshot.previous(), proposed.as_ref()) {
            let compare = match request.purpose {
                YieldingTrace4Purpose::Ordinary => {
                    request.enable && flags & dreamvm_trace::flags::TRACEE_FLAGS != 0
                }
                YieldingTrace4Purpose::MatchAction {
                    disable,
                    return_changed,
                    ..
                } => return_changed && ((flags & !disable) | request.flags) == flags,
            };
            if compare {
                if let (Association::Session(old), Association::Session(proposed)) = (old, proposed)
                    && std::sync::Weak::ptr_eq(old, proposed)
                {
                    associations_match = Some(true);
                } else {
                    match (old.destination(), proposed.destination()) {
                        (
                            Some(Destination::Module {
                                module: left,
                                state: left_state,
                            }),
                            Some(Destination::Module {
                                module: right,
                                state: right_state,
                            }),
                        ) if left == right && left.as_str() != "erl_tracer" => {
                            comparison =
                                Some(Box::new(dreamvm_term::OwnedTermExactCompareWorkspace::new(
                                    left_state,
                                    right_state,
                                    Default::default(),
                                    Default::default(),
                                )));
                            associations_match = None;
                        }
                        (Some(Destination::Module { module, .. }), _)
                        | (_, Some(Destination::Module { module, .. }))
                            if module.as_str() != "erl_tracer" =>
                        {
                            associations_match = Some(false)
                        }
                        _ => {
                            associations_match = Some(
                                selected_trace4_associations_match(old, proposed)
                                    .map_err(|_| Outcome::Retired)?,
                            )
                        }
                    }
                }
            }
        }
        Ok(Some(Box::new(dreamvm_process::SelectedTraceChangeProbe {
            snapshot,
            proposed,
            comparison,
            associations_match,
            callback: None,
        })))
    }

    // Advance one immutable source unit outside every code, trace and resident
    // guard. Callback completion is retained before publication can refuse.
    #[cfg(feature = "beam")]
    pub(crate) fn advance_selected_trace_change_probe(
        &mut self,
        target: &DreamPid,
        request: &dreamvm_error::YieldingTrace4Request,
        admission: &Arc<dyn dreamvm_bif_traits::SelectedTraceAdmissionCohort>,
        probe: &mut dreamvm_process::SelectedTraceChangeProbe,
    ) -> std::thread::Result<
        Result<SelectedTraceProbeStep, dreamvm_error::SelectedTraceChangeOutcome>,
    > {
        use dreamvm_bif_traits::{
            NifCallOutcome, NifCallTermDocument as Document,
            TermDocumentCapacityRequest as Capacity, TermDocumentProgress as Progress,
        };
        use dreamvm_error::{SelectedTraceChangeOutcome as Outcome, YieldingTrace4Purpose};
        use dreamvm_trace::registry::SelectedTraceDestination as Destination;
        let current = self
            .vm_registries
            .as_ref()
            .map_or(Err(Outcome::Retired), |vm| {
                let sessions = vm
                    .trace
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let matches = match &request.target {
                    dreamvm_error::YieldingTraceTarget::Port(port) => {
                        let identity = dreamvm_trace::registry::SelectedPortTraceIdentity::qualify(
                            port,
                            self.state.identity_domain(),
                        )
                        .ok_or(Outcome::Badarg)?;
                        match vm.system_profile_port_is_alive(port) {
                            Some(true) => {}
                            Some(false) => return Err(Outcome::TargetGone),
                            None => return Err(Outcome::Retired),
                        }
                        if sessions.get(request.session_id).is_none() {
                            return Err(Outcome::MissingSession);
                        }
                        sessions.selected_port_tracee_snapshot_matches(
                            &probe.snapshot,
                            &identity,
                            self.state.identity_domain(),
                        )
                    }
                    _ => sessions.selected_tracee_snapshot_matches(&probe.snapshot, target),
                };
                if matches {
                    Ok(())
                } else {
                    Err(Outcome::Retired)
                }
            });
        if let Err(outcome) = current {
            return Ok(Err(outcome));
        }
        if probe.associations_match.is_none()
            && let Some(comparison) = probe.comparison.as_mut()
        {
            match comparison.resume(1) {
                Ok(dreamvm_term::OwnedTermExactCompareProgress::Pending {
                    work_charged, ..
                }) => {
                    return Ok(Ok(if work_charged == 0 {
                        SelectedTraceProbeStep::Retry
                    } else {
                        SelectedTraceProbeStep::Advanced
                    }));
                }
                Ok(dreamvm_term::OwnedTermExactCompareProgress::Ready { ordering, .. }) => {
                    probe.associations_match = Some(ordering == std::cmp::Ordering::Equal);
                    // Keep the completed source workspace for post-guard retirement.
                }
                Err(failure) if failure.is_storage_refusal() => {
                    return Ok(Ok(SelectedTraceProbeStep::Retry));
                }
                Err(_) => return Ok(Err(Outcome::Retired)),
            }
        }
        let selected = match request.purpose {
            YieldingTrace4Purpose::Ordinary
                if request.enable && probe.associations_match == Some(false) =>
            {
                probe
                    .snapshot
                    .previous()
                    .filter(|(flags, _)| flags & dreamvm_trace::flags::TRACEE_FLAGS != 0)
                    .and_then(|(_, association)| association.destination())
            }
            YieldingTrace4Purpose::MatchAction {
                return_changed: true,
                ..
            } => probe
                .proposed
                .as_ref()
                .and_then(|association| association.destination()),
            _ => None,
        };
        let Some(Destination::Module { module, state }) = selected else {
            return Ok(Ok(SelectedTraceProbeStep::Ready));
        };
        if module.as_str() == "erl_tracer" {
            return Ok(Ok(SelectedTraceProbeStep::Ready));
        }
        if probe.callback.is_none() {
            let selected = match admission.qualify_old_module(&module) {
                Ok(selected) => selected,
                Err(_) => return Ok(Err(Outcome::Retired)),
            };
            let enabled = selected.is_none().then_some(false);
            probe.callback = Some(dreamvm_process::SelectedTraceAssociationProbe {
                admission: selected,
                state: enabled
                    .is_none()
                    .then(|| dreamvm_bif_traits::TermDocumentSession::new(state)),
                arguments: None,
                result: None,
                enabled,
            });
        }
        let callback = probe
            .callback
            .as_mut()
            .expect("one selected callback is retained");
        if callback.enabled.is_some() {
            return Ok(Ok(SelectedTraceProbeStep::Ready));
        }
        if let Some(session) = callback.state.take() {
            match session.resume(1) {
                Progress::Pending {
                    session,
                    work_charged,
                    ..
                } => {
                    callback.state = Some(session);
                    return Ok(Ok(if work_charged == 0 {
                        SelectedTraceProbeStep::Retry
                    } else {
                        SelectedTraceProbeStep::Advanced
                    }));
                }
                Progress::NeedCapacity {
                    session, request, ..
                } => {
                    let mut advanced = false;
                    callback.state = Some(match request {
                        Capacity::CursorWork(required) => {
                            match session.reserve_cursor_capacity(required) {
                                Ok(session) => {
                                    advanced = true;
                                    session
                                }
                                Err(failure) => failure.session,
                            }
                        }
                        Capacity::DocumentWork(_) => session,
                    });
                    return Ok(Ok(if advanced {
                        SelectedTraceProbeStep::Advanced
                    } else {
                        SelectedTraceProbeStep::Retry
                    }));
                }
                Progress::Failed { source, .. } => {
                    // The request still retains this exact State and its resource edges.
                    drop(source);
                    return Ok(Err(Outcome::Retired));
                }
                Progress::Ready {
                    source, document, ..
                } => {
                    let node = document.root();
                    let state = Arc::new(Document::Bounded {
                        document: Arc::new(document),
                        node,
                    });
                    drop(source);
                    let tag = match self.state.atom_table().intern("trace_status") {
                        Ok(tag) => tag.atom().clone(),
                        Err(_) => return Ok(Err(Outcome::Retired)),
                    };
                    callback.arguments = Some([
                        Arc::new(Document::Atom(tag)),
                        state,
                        Arc::new(match &request.target {
                            dreamvm_error::YieldingTraceTarget::Port(port) => {
                                Document::Port(port.clone())
                            }
                            _ => Document::Pid(target.clone()),
                        }),
                    ]);
                }
            }
        }
        let mut environment = crate::SchedulerResourceCallbackEnv {
            kernel: self,
            _scope: std::marker::PhantomData,
        };
        let outcome = callback
            .admission
            .as_ref()
            .expect("a loaded callback owns admission")
            .invoke(
                dreamvm_bif_traits::SelectedTracerCallbackOperation::Enabled,
                &mut environment,
                callback
                    .arguments
                    .as_ref()
                    .expect("arguments precede invocation"),
            )?;
        match outcome {
            Ok(outcome) => {
                callback.enabled = Some(match &outcome {
                    NifCallOutcome::Return(value) => {
                        value.atom().is_none_or(|atom| atom.as_str() != "remove")
                    }
                    // OTP converts a callback exception to THE_NON_VALUE;
                    // trace_status treats every non-remove result as enabled.
                    NifCallOutcome::Raise(_)
                    | NifCallOutcome::BadArg
                    | NifCallOutcome::Panicked => true,
                });
                callback.result = Some(outcome);
                Ok(Ok(SelectedTraceProbeStep::Ready))
            }
            Err(_) => Ok(Err(Outcome::Retired)),
        }
    }

    // Prepare and commit the exact target row while the request remains in its
    // arrival slot. Allocation refusal leaves that source available for retry.
    #[cfg(feature = "beam")]
    pub(crate) fn settle_selected_owner_trace_change(
        &mut self,
        target: &DreamPid,
        request: &dreamvm_error::YieldingTrace4Request,
        port_table: Option<&dreamvm_port::PortTable>,
        admission: Option<&Arc<dyn dreamvm_bif_traits::SelectedTraceAdmissionCohort>>,
        probe: Option<&dreamvm_process::SelectedTraceChangeProbe>,
        mut bulk: Option<(
            &mut dreamvm_resources::trace_lifecycle::TraceLifecycleOwnerGrant,
            &dreamvm_resources::trace_lifecycle::TraceLifecycleRequest,
            usize,
        )>,
    ) -> Option<(
        dreamvm_error::SelectedTraceChangeOutcome,
        Option<crate::host_attachment::HostPanic>,
    )> {
        assert!(
            !matches!(request.target, dreamvm_error::YieldingTraceTarget::Port(_)),
            "direct Port publication belongs to the original Home FIFO"
        );
        use dreamvm_error::{SelectedTraceChangeOutcome as Outcome, YieldingTrace4Purpose};
        use dreamvm_trace::registry::{
            SelectedTraceDestination as Destination, SelectedTraceeAssociation as Association,
            SelectedTraceePrepareRejection as PrepareError,
            SelectedTraceePublicationRejection as PublicationError,
        };

        let Some(vm) = self.vm_registries.as_ref().map(Arc::clone) else {
            return Some((Outcome::Retired, None));
        };
        // Every owned tracer handle is declared outside the registry guard.
        // Its last reference cannot retire while a registry or resident visit
        // is held, including preparation refusal and a disappearing target.
        let mut proposed = None;
        let mut session_pin = None;
        let mut prepared = None;
        let mut displaced = None;
        let mut trace_route_published = false;
        let domain = self.state.identity_domain().clone();
        let mut first = None;
        let outcome = {
            let mut transaction = || {
                let mut sessions = vm
                    .trace
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let reservation = match sessions.reserve_selected_tracee(request.session_id, 1) {
                    Ok(reservation) => reservation,
                    Err(PublicationError::MissingSession) => return Some(Outcome::MissingSession),
                    Err(PublicationError::Allocation) => return None,
                    Err(PublicationError::IdentityExhausted) => return Some(Outcome::Retired),
                };
                let outcome = (|| {
                    if let Some(probe) = probe
                        && !sessions.selected_tracee_snapshot_matches(&probe.snapshot, target)
                    {
                        return Outcome::Retired;
                    }
                    if let YieldingTrace4Purpose::MatchAction {
                        expected_generation,
                        ..
                    } = request.purpose
                        && dreamvm_bif_erlang::trace::selected_trace_pattern_generation(&vm)
                            != expected_generation
                    {
                        return Outcome::StaleGeneration;
                    }
                    if request.enable
                        || matches!(request.purpose, YieldingTrace4Purpose::MatchAction { .. })
                    {
                        proposed = match &request.destination {
                            Some(dreamvm_error::YieldingTraceDestination::Process(pid)) => {
                                Some(Association::Direct(Destination::Process(pid.clone())))
                            }
                            Some(dreamvm_error::YieldingTraceDestination::Port(port)) => {
                                Some(Association::Direct(Destination::Port(port.clone())))
                            }
                            Some(dreamvm_error::YieldingTraceDestination::Module {
                                module,
                                state,
                            }) => Some(Association::Direct(Destination::Module {
                                module: module.clone(),
                                state: state.clone(),
                            })),
                            None if matches!(
                                request.purpose,
                                YieldingTrace4Purpose::MatchAction { .. }
                            ) =>
                            {
                                None
                            }
                            None => {
                                let Some(handle) =
                                    sessions.selected_session_handle(request.session_id)
                                else {
                                    return Outcome::MissingSession;
                                };
                                let association = Association::Session(Arc::downgrade(&handle));
                                session_pin = Some(handle);
                                Some(association)
                            }
                        };
                    }
                    let change = self.with_resident_ops(|ops| {
                        let tracer_enabled = |old: &Association, _target: &DreamPid| match old
                            .destination()
                        {
                            None => Ok(false),
                            Some(Destination::Process(pid)) => Ok(ops.is_alive_observed(&pid)),
                            Some(Destination::Port(port)) if bulk.is_some() => {
                                vm.system_profile_port_is_alive(&port).ok_or(())
                            }
                            Some(Destination::Port(port)) => port_table
                                .map(|ports| ports.is_port_open(&port).unwrap_or(false))
                                .ok_or(()),
                            Some(Destination::Module { module, state }) => {
                                if module.as_str() != "erl_tracer" {
                                    return probe
                                        .and_then(|probe| probe.callback.as_ref())
                                        .and_then(|callback| callback.enabled)
                                        .ok_or(());
                                }
                                let (pid, port) = state.trace_state_endpoint().map_err(|_| ())?;
                                match (pid, port) {
                                    (Some(pid), None) => Ok(ops.is_alive_observed(&pid)),
                                    (None, Some(port)) if bulk.is_some() => {
                                        vm.system_profile_port_is_alive(&port).ok_or(())
                                    }
                                    (None, Some(port)) => port_table
                                        .map(|ports| ports.is_port_open(&port).unwrap_or(false))
                                        .ok_or(()),
                                    (None, None) => Ok(false),
                                    (Some(_), Some(_)) => Err(()),
                                }
                            }
                        };
                        match request.purpose {
                            YieldingTrace4Purpose::Ordinary => sessions
                                .prepare_selected_tracee_change(
                                    request.session_id,
                                    target,
                                    request.enable,
                                    request.flags,
                                    proposed.as_ref(),
                                    |left, right| {
                                        probe
                                            .and_then(|probe| probe.associations_match)
                                            .map(Ok)
                                            .unwrap_or_else(|| {
                                                selected_trace4_associations_match(left, right)
                                            })
                                    },
                                    tracer_enabled,
                                ),
                            YieldingTrace4Purpose::MatchAction {
                                disable,
                                return_changed,
                                ..
                            } => sessions.prepare_selected_tracee_delta(
                                request.session_id,
                                target,
                                disable,
                                request.flags,
                                return_changed,
                                proposed.as_ref(),
                                |left, right| {
                                    probe
                                        .and_then(|probe| probe.associations_match)
                                        .map(Ok)
                                        .unwrap_or_else(|| {
                                            selected_trace4_associations_match(left, right)
                                        })
                                },
                                tracer_enabled,
                            ),
                        }
                    });
                    prepared = match change {
                        Ok(change) => Some(change),
                        Err(PrepareError::MissingSession) => return Outcome::MissingSession,
                        Err(PrepareError::AlreadyTraced) => return Outcome::Badarg,
                        Err(PrepareError::MissingTracer | PrepareError::Probe(())) => {
                            return Outcome::Retired;
                        }
                    };
                    let change = prepared
                        .as_ref()
                        .expect("the prepared target change is retained");
                    let changed = change.changed;
                    let aggregate = change.aggregate_process_flags;
                    let effective_session_flags = change.effective_session_flags;
                    let mut publish = || {
                        self.with_resident_ops(|ops| {
                            ops.with_selected_tracee_aggregate(target, aggregate, || {
                                let change = prepared
                                    .take()
                                    .expect("one target publication consumes the change");
                                displaced = sessions
                                    .publish_selected_tracee(
                                        &reservation,
                                        target.clone(),
                                        change.publication,
                                    )
                                    .expect("the same guard retains the reserved session row");
                            })
                        })
                    };
                    let applied = match bulk.as_mut() {
                        Some((owner, request, seat)) => {
                            match owner.commit_process_visit(request, *seat, 1, publish) {
                                Ok(Some(applied)) => applied,
                                Ok(None) => return Outcome::Retired,
                                Err(_) => return Outcome::Retired,
                            }
                        }
                        None => publish(),
                    };
                    if applied.is_some() {
                        trace_route_published = effective_session_flags != 0 || displaced.is_some();
                        Outcome::Applied { changed }
                    } else {
                        Outcome::TargetGone
                    }
                })();
                drop(sessions);
                drop(reservation);
                Some(outcome)
            };
            match admission {
                Some(admission) => {
                    let mut outcome = None;
                    let permission = admission.with_publication_permission(&domain, &mut || {
                        outcome = transaction();
                    });
                    match permission {
                        Ok(Ok(())) => outcome,
                        Ok(Err(_)) => Some(Outcome::Retired),
                        Err(incident) => {
                            first = Some(incident);
                            Some(Outcome::Retired)
                        }
                    }
                }
                None => transaction(),
            }
        };
        if trace_route_published && let Some(barrier) = self.state.trace_code_barrier() {
            barrier();
        }
        retain_first_panic(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(prepared))),
            &mut first,
        );
        retain_first_panic(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(proposed))),
            &mut first,
        );
        retain_first_panic(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(session_pin))),
            &mut first,
        );
        retain_first_panic(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(displaced))),
            &mut first,
        );
        if first.is_some() {
            Some((Outcome::Retired, first))
        } else {
            outcome.map(|outcome| (outcome, None))
        }
    }

    /// Advance the arrival-positioned relationship source outside its resident lease.
    #[cfg(feature = "beam")]
    pub(crate) fn advance_target_relationship_trace(
        &mut self,
        pid: &DreamPid,
        port_table: Option<&mut dreamvm_port::PortTable>,
    ) -> Option<std::thread::Result<bool>> {
        let mut source = match self.residents.take_pending_relationship_trace(pid) {
            Ok(Some(source)) => Some(source),
            Ok(None) => return None,
            Err((error, source)) => {
                let mut first = Some(Box::new(error) as crate::host_attachment::HostPanic);
                if let Some(source) = source {
                    retain_first_panic(source.retire(), &mut first);
                }
                return Some(Err(first.expect("a withdrawal failure owns its incident")));
            }
        };
        let Some(port_table) = port_table else {
            self.residents
                .retain_pending_relationship_trace(pid, &mut source)
                .expect("a withdrawn source returns to its unchanged resident");
            return Some(Ok(false));
        };
        let prepared = source
            .as_mut()
            .expect("the exact Service source was withdrawn");
        let outcome = self.advance_rootless_trace_postlease(port_table, prepared);
        let (work, mut first, complete) = match outcome {
            Ok((work, incident)) => (work, incident.err(), true),
            Err(()) => (std::mem::take(&mut prepared.work_charged), None, false),
        };
        let spent = u64::try_from(work).unwrap_or(u64::MAX);
        self.with_resident_mut(pid, |process| {
            process.reductions = process.reductions.saturating_add(spent)
        });
        self.with_beam_task_mut(pid, |task| {
            task.charge_published_reductions(u32::try_from(work).unwrap_or(u32::MAX))
        });
        if let Some(vm) = &self.vm_registries {
            vm.runtime_metrics.add_reductions(spent);
        }
        if complete {
            retain_first_panic(
                source
                    .take()
                    .expect("completed source remains owned")
                    .retire(),
                &mut first,
            );
        } else if let Err(error) = self
            .residents
            .retain_pending_relationship_trace(pid, &mut source)
        {
            retain_first_panic(Err(Box::new(error)), &mut first);
            if let Some(source) = source.take() {
                retain_first_panic(source.retire(), &mut first);
            }
        }
        Some(first.map_or(Ok(complete), Err))
    }

    #[cfg(all(feature = "beam", feature = "test-observability"))]
    pub(crate) fn selected_exit_trace_observations(
        &mut self,
        pid: &DreamPid,
    ) -> Vec<crate::SelectedExitTraceObservation> {
        self.residents
            .selected_exit_trace_observations(pid)
            .unwrap_or_default()
    }
}
