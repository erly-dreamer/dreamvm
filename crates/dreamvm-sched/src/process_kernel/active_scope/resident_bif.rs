//! ETS, persistent_term and stateless resident BIF settlement on the active slot.

#![forbid(unsafe_code)]

use crate::process_kernel::*;

/// One lexical lifecycle notification. It lends no task or heap capability.
#[cfg(feature = "beam")]
struct RunningSocketRegistrySender<'borrow, 'scope> {
    context: &'borrow mut ResidentCallbackContext<'scope, 'scope>,
    from: dreamvm_term::Pid,
    prepared: Option<
        Option<
            dreamvm_process::PreparedResidentDeliveryCommit<
                crate::resident_store::PreparedPendingResident,
            >,
        >,
    >,
}

#[cfg(feature = "beam")]
impl dreamvm_bif_traits::NativeSocketRegistrySender for RunningSocketRegistrySender<'_, '_> {
    fn prepare(
        &mut self,
        add: bool,
        socket: dreamvm_term::Ref,
    ) -> Result<(), dreamvm_bif_traits::NativeCallBackendRejection> {
        use dreamvm_bif_traits::NativeCallBackendRejection as Rejection;
        if self.prepared.is_some() {
            return Err(Rejection::Invariant);
        }
        let name = AtomIndex::pack(erly_symbols::Atom::known("socket_registry"), 0, 0);
        let Some(dreamvm_process::RegName::Pid(target)) =
            self.context.state.process_services().whereis_name(&name)
        else {
            self.prepared = Some(None);
            return Ok(());
        };
        let Some(route) = self
            .context
            .state
            .prepare_resident_delivery_route(&target)
            .map_err(|_| Rejection::Allocation)?
        else {
            self.prepared = Some(None);
            return Ok(());
        };
        let message = dreamvm_process::ResidentStagedMessage::socket_registry(
            add,
            socket,
            dreamvm_resources::SelectedMessageFrom::Process(self.from.clone()),
        );
        let delivery = route
            .prepare_user_message(message)
            .map_err(|_| Rejection::Allocation)?;
        self.prepared = Some(
            delivery
                .prepare_source_free_message_commit(self.context)
                .map_err(|_| Rejection::Allocation)?,
        );
        Ok(())
    }

    fn commit(&mut self) -> std::thread::Result<()> {
        if let Some(delivery) = self
            .prepared
            .take()
            .expect("one prepared lifecycle message")
        {
            delivery.commit(self.context)?;
        }
        Ok(())
    }
}

#[cfg(feature = "beam")]
impl<'scope> ActiveBeamKernelResidentScope<'scope> {
    #[cfg(test)]
    pub(crate) fn observe_etf_cursor_return() {
        cursor_tests::observe_etf_return();
    }

    /// Grow both cursor buffers through the original complete running inventory.
    pub(crate) fn ensure_running_young_cursor_capacity(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        words: usize,
        cold: usize,
    ) -> Result<(), dreamvm_term::RegionSetTermBuildRejection> {
        use dreamvm_gc::ProcessRegionTermBuildPreparationFailure as Preparation;
        use dreamvm_term::RegionSetTermBuildRejection as Rejection;
        let amortize = self.process().flags.max_heap_size.is_none();
        let (x, y) = task.interp.suspended_execution_root_extents();
        let plan =
            RootCountPlan::running(self.process(), &task.interp, x, y, task.parked_apply_task());
        let incident = self
            .with_running_root_inventory(task, x, y, plan, |lease, inventory| {
                let mut zero = None;
                let result = heap_scope.ensure_young_cursor_capacity_with_inventory(
                    lease,
                    words,
                    cold,
                    amortize,
                    |admission| {
                        let inventory = inventory.admit(admission)?;
                        let (roots, zero_roots) = inventory.into_process_region_install_parts();
                        zero = Some(zero_roots);
                        Ok::<_, crate::root_inventory::RootInventoryAdmissionError>(roots)
                    },
                );
                drop(zero);
                result
            })
            .map_err(|_| Rejection::InvalidBuiltTerm)?
            .map_err(|failure| match failure {
                dreamvm_gc::ProcessRegionTermTailInventoryFailure::Build(rejection) => rejection,
                dreamvm_gc::ProcessRegionTermTailInventoryFailure::Preparation(failure) => {
                    match failure {
                        Preparation::EncodeFenced => Rejection::EncodeFenced,
                        Preparation::TermDomain(error) => Rejection::TermDomain(error),
                        Preparation::RootScratchAllocationFailure => Rejection::Allocation,
                        Preparation::Inventory(_) | Preparation::Plan(_) | Preparation::Pins(_) => {
                            Rejection::InvalidBuiltTerm
                        }
                    }
                }
            })?;
        report_running_resident_stateless_build_retirement(incident, "young cursor reserve");
        Ok(())
    }

    /// Reclaim occupied Young before reserving a source-free cursor result.
    /// Max-heap and traced collections keep the ordinary scheduler GC lane.
    pub(super) fn prepare_running_young_cursor(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        words: usize,
        cold: usize,
    ) -> Result<(), dreamvm_interp::ResidentStatelessBifFailure> {
        use dreamvm_interp::ResidentStatelessBifFailure as Failure;
        if self.process().flags.max_heap_size.is_some()
            || self.process().flags.gc_request.is_some()
            || self.process().has_pending_persistent_literal_release()
            || self.process().has_deferred_message_builders()
            || self.process().flags.effective_trace_flags() & dreamvm_trace::flags::TRACE_GC != 0
        {
            return Err(Failure::TerminalInstall);
        }
        let before = heap_scope.observation();
        let pressure = dreamvm_gc::young_alloc_pressure();
        if before.young_len > 0 && (!heap_scope.has_young_cursor_capacity(words) || pressure) {
            let kind = if !before.has_collected
                || before.minor_escalates
                || before.old_len.saturating_add(before.young_survivor_len) > before.old_limit
            {
                dreamvm_term::RegionSetCollectionKind::Full
            } else {
                dreamvm_term::RegionSetCollectionKind::Minor
            };
            let floor = self.process().flags.min_heap_size;
            let off_heap = self.process().message_queue_data_off_heap();
            let stack = task
                .interp
                .stack_words
                .saturating_add(dreamvm_gc::STACK_HEAP_RESERVED_WORDS);
            let capacity = dreamvm_gc::ProcessRegionCollectionCapacity::new(stack, stack, words);
            task.interp.seed_activated_dispatch_module(&task.module);
            let authority = task
                .interp
                .current_dispatch_literal_semantic_authority()
                .ok_or(Failure::TerminalInstall)?;
            let (x, y) = task.interp.suspended_execution_root_extents();
            let plan = RootCountPlan::running(
                self.process(),
                &task.interp,
                x,
                y,
                task.parked_apply_task(),
            );
            let commit = self
                .with_running_root_inventory(task, x, y, plan, |lease, inventory| {
                    let mut zero = None;
                    let result = authority.consume(|capability| {
                        heap_scope
                            .collect_with_region_root_inventory_and_max_heap_semantics_lexical(
                                lease,
                                &capability,
                                kind,
                                floor,
                                capacity,
                                |admission| {
                                    let inventory = inventory.admit(admission)?;
                                    let excluded =
                                        off_heap.then(|| inventory.selected_mailbox_root_range());
                                    let (roots, zero_roots, post) =
                                        inventory.into_process_region_collection_parts();
                                    zero = Some(zero_roots);
                                    Ok::<_, crate::root_inventory::RootInventoryAdmissionError>((
                                        roots, post, excluded,
                                    ))
                                },
                            )
                    });
                    drop(zero);
                    result
                })
                .map_err(|_| Failure::RootInventory)?
                .map_err(|_| Failure::TerminalInstall)?;
            #[cfg(test)]
            if pressure {
                cursor_tests::observe_pressure_collection();
            }
            task.interp
                .charge_reductions(u32::try_from(commit.reduction_cost).unwrap_or(u32::MAX));
            let (limit, occupied) = heap_scope.young_allocation_pressure_base();
            dreamvm_gc::arm_alloc_pressure_cap(limit, occupied);
            dreamvm_gc::set_stack_words(task.interp.stack_words);
            if let Some(vm) = self.vm_registries {
                vm.gc_accounting.record(commit.reclaimed_words);
            }
            let process = self.process_mut();
            process.inbox.collection_completed(off_heap);
            report_running_resident_stateless_build_retirement(
                commit.retirement_incident,
                "young cursor collection",
            );
        }
        // Collection may already have supplied the physical cursor tail.
        // Cold-seat reservation still needs the original inventory path.
        if cold != 0 || !heap_scope.has_young_cursor_capacity(words) {
            self.ensure_running_young_cursor_capacity(task, heap_scope, words, cold)
                .map_err(|_| Failure::TerminalInstall)?;
        }
        if before.young_len == 0 && dreamvm_gc::young_alloc_pressure() {
            let (limit, occupied) = heap_scope.young_allocation_pressure_base();
            if occupied < limit {
                dreamvm_gc::arm_alloc_pressure_cap(limit, occupied);
            }
        }
        Ok(())
    }

    /// Resume one selected CPU continuation while its process remains
    /// withdrawn under this exact active resident lease.
    pub(crate) fn resume_running_yielding_bif(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'scope>,
        environment: &crate::Environment,
    ) -> Result<RunningYieldingSlice, dreamvm_error::YieldingResumeFailure> {
        let mut continuation = task.interp.take_resident_yielding_continuation()?;
        let resumed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut destination = RunningYieldingResumeDestination {
                resident: self,
                task,
                heap_scope,
                environment,
            };
            #[cfg(test)]
            if getopts_snapshot_tests::targets_query(&destination) {
                getopts_snapshot_tests::resume_direct_refusal_law(
                    continuation.as_mut(),
                    &mut destination,
                )
            } else if prim_buffer_write_tests::targets_write(&destination) {
                prim_buffer_write_tests::resume_observing_refusal(
                    continuation.as_mut(),
                    &mut destination,
                )
            } else if subtract_root_tests::targets_subtract(&destination) {
                subtract_root_tests::resume_observing_roots(continuation.as_mut(), &mut destination)
            } else if yielding_slice_tests::targets_erlang_subtract(&destination) {
                yielding_slice_tests::resume_erlang_subtract(
                    continuation.as_mut(),
                    &mut destination,
                )
            } else if yielding_slice_tests::targets_map_from_list(&destination) {
                yielding_slice_tests::resume_reporting_no_work(
                    continuation.as_mut(),
                    &mut destination,
                )
            } else {
                #[cfg(feature = "test-observability")]
                if bitstring_window_tests::targets_window(&destination) {
                    bitstring_window_tests::resume_observing_refusal(
                        continuation.as_mut(),
                        &mut destination,
                    )
                } else if fenced_encode_tests::targets_encode(&destination) {
                    fenced_encode_tests::resume_observing_encode(
                        continuation.as_mut(),
                        &mut destination,
                    )
                } else {
                    let mut context = dreamvm_error::YieldingResumeContext::new(&mut destination);
                    let step = continuation.resume(&mut context);
                    (step, context.into_terminal())
                }
                #[cfg(not(feature = "test-observability"))]
                {
                    let mut context = dreamvm_error::YieldingResumeContext::new(&mut destination);
                    let step = continuation.resume(&mut context);
                    (step, context.into_terminal())
                }
            }
            #[cfg(not(test))]
            {
                let mut context = dreamvm_error::YieldingResumeContext::new(&mut destination);
                let step = continuation.resume(&mut context);
                (step, context.into_terminal())
            }
        }));
        let (step, terminal) = match resumed {
            Ok(result) => result,
            Err(incident) => {
                let retired = task.interp.retire_resident_yielding_body(
                    heap_scope,
                    self.context.state.term_domain_lease(),
                    continuation,
                );
                assert!(
                    retired.is_ok(),
                    "panic cleanup retains the original encode heap claim"
                );
                std::panic::resume_unwind(incident);
            }
        };
        if let (
            Ok(dreamvm_error::YieldingBifStep::BeamTailCall {
                request,
                reductions,
            }),
            dreamvm_error::YieldingResumeTerminal::Active,
        ) = (&step, terminal)
        {
            task.interp.charge_resident_yielding_reductions(*reductions);
            let prepared = task
                .interp
                .prepare_resident_yielding_beam_tail_call(*request);
            if matches!(
                &prepared,
                Err(dreamvm_error::YieldingResumeFailure::Allocation
                    | dreamvm_error::YieldingResumeFailure::Build
                    | dreamvm_error::YieldingResumeFailure::RootInventory)
            ) {
                task.interp
                    .restore_resident_yielding_continuation(continuation)?;
                return Ok(RunningYieldingSlice::Yielded);
            }
            task.interp.retire_resident_yielding_body(
                heap_scope,
                self.context.state.term_domain_lease(),
                continuation,
            )?;
            task.interp.retire_resident_yielding_bif();
            prepared?;
            return Ok(RunningYieldingSlice::BeamEntered);
        }
        let mut continuation = Some(continuation);
        if !matches!(
            (&step, &terminal),
            (
                Ok(dreamvm_error::YieldingBifStep::Yielded { .. }
                    | dreamvm_error::YieldingBifStep::BudgetExhausted { .. }),
                dreamvm_error::YieldingResumeTerminal::Active
            )
        ) {
            task.interp.retire_resident_yielding_body(
                heap_scope,
                self.context.state.term_domain_lease(),
                continuation.take().expect("one resumed yielding body"),
            )?;
        }
        let budget_exhausted = matches!(
            &step,
            Ok(dreamvm_error::YieldingBifStep::BudgetExhausted { .. })
        );
        match (step, terminal) {
            (
                Ok(
                    dreamvm_error::YieldingBifStep::Yielded { reductions }
                    | dreamvm_error::YieldingBifStep::BudgetExhausted { reductions },
                ),
                dreamvm_error::YieldingResumeTerminal::Active,
            ) => {
                task.interp.charge_resident_yielding_reductions(reductions);
                if budget_exhausted {
                    // Private slices may have refilled the physical slot while
                    // the consumer kept its original logical allowance.
                    task.interp.bump_leave_reductions(0);
                }
                task.interp.restore_resident_yielding_continuation(
                    continuation.take().expect("active yielding body"),
                )?;
                if let Some(retry) = task.interp.take_resident_yielding_trace_admission_retry() {
                    task.interp.park_resident_trace_admission()?;
                    let future: dreamvm_error::TrapFuture = Box::pin(async move {
                        retry.wait().await;
                        dreamvm_error::TrapCompletion::Resume(Box::new(TraceAdmissionReadyRecipe))
                    });
                    let pid = self.process().pid.clone();
                    if !ResidentOwner::install_pending_trap(&mut self.context, &pid, future) {
                        return Err(dreamvm_error::YieldingResumeFailure::RootInventory);
                    }
                    return Ok(RunningYieldingSlice::TrapInstalled);
                }
                Ok(RunningYieldingSlice::Yielded)
            }
            (
                Ok(dreamvm_error::YieldingBifStep::Complete { reductions }),
                terminal @ (dreamvm_error::YieldingResumeTerminal::Returned
                | dreamvm_error::YieldingResumeTerminal::Raised),
            ) => {
                task.interp.charge_resident_yielding_reductions(reductions);
                if matches!(terminal, dreamvm_error::YieldingResumeTerminal::Returned) {
                    task.interp.complete_selected_call_trace_yielding_result()?;
                    task.interp.complete_selected_match_spec_yielding_result()?;
                    task.interp.charge_resident_yielding_tail_return();
                    task.interp.complete_direct_yielding_tail_return();
                }
                task.interp.retire_resident_yielding_bif();
                let dist_spawn = task
                    .pending_selected_dist_spawn
                    .take()
                    .map(|boxed| boxed.into_inner().take_outcome());
                Ok(RunningYieldingSlice::Complete { dist_spawn })
            }
            (
                Ok(dreamvm_error::YieldingBifStep::Trap { future, reductions }),
                dreamvm_error::YieldingResumeTerminal::Active,
            ) => {
                if !task.interp.resident_yielding_trap_is_unguarded()
                    || task.pending_selected_dist_spawn.is_some()
                {
                    drop(future);
                    task.interp.retire_resident_yielding_bif();
                    drop(task.pending_selected_dist_spawn.take());
                    return Err(dreamvm_error::YieldingResumeFailure::BackendInvariant);
                }
                let pid = self.process().pid.clone();
                if !ResidentOwner::install_pending_trap(&mut self.context, &pid, future) {
                    task.interp.retire_resident_yielding_bif();
                    return Err(dreamvm_error::YieldingResumeFailure::RootInventory);
                }
                task.interp.charge_resident_yielding_reductions(reductions);
                task.interp.complete_direct_yielding_tail_return();
                task.interp.retire_resident_yielding_bif();
                Ok(RunningYieldingSlice::TrapInstalled)
            }
            (
                Ok(dreamvm_error::YieldingBifStep::RegexTrap { future, reductions }),
                dreamvm_error::YieldingResumeTerminal::Active,
            ) => {
                task.interp.charge_resident_yielding_reductions(reductions);
                if task.pending_selected_dist_spawn.is_some() {
                    drop(future);
                    task.interp.retire_resident_yielding_bif();
                    drop(task.pending_selected_dist_spawn.take());
                    return Err(dreamvm_error::YieldingResumeFailure::BackendInvariant);
                }
                if let Err(failure) = task.interp.park_resident_regex_trap() {
                    drop(future);
                    task.interp.retire_resident_yielding_bif();
                    return Err(failure);
                }
                let pid = self.process().pid.clone();
                if !ResidentOwner::install_pending_trap(&mut self.context, &pid, future) {
                    task.interp.retire_resident_yielding_bif();
                    return Err(dreamvm_error::YieldingResumeFailure::RootInventory);
                }
                // Tail return waits until the restored bounded builder publishes.
                Ok(RunningYieldingSlice::TrapInstalled)
            }
            (
                Ok(dreamvm_error::YieldingBifStep::DisplayStringTrap {
                    future,
                    reductions,
                    prepared_true,
                }),
                dreamvm_error::YieldingResumeTerminal::Active,
            ) => {
                // The future is still unpolled. Reserve its destination before
                // the existing pending-trap owner can start any host effect.
                task.interp.charge_resident_yielding_reductions(reductions);
                if task.pending_selected_dist_spawn.is_some() {
                    drop(future);
                    task.interp.retire_resident_yielding_bif();
                    drop(task.pending_selected_dist_spawn.take());
                    return Err(dreamvm_error::YieldingResumeFailure::BackendInvariant);
                }
                if let Err(failure) = task
                    .interp
                    .park_resident_display_string_trap(heap_scope, prepared_true)
                {
                    drop(future);
                    task.interp.retire_resident_yielding_bif();
                    return Err(failure);
                }
                let pid = self.process().pid.clone();
                if !ResidentOwner::install_pending_trap(&mut self.context, &pid, future) {
                    task.interp.retire_resident_yielding_bif();
                    return Err(dreamvm_error::YieldingResumeFailure::RootInventory);
                }
                // Keep this same holder in the canonical root inventory until
                // the parked terminal commits or the process exits. No body is
                // restored and no second source owner is introduced.
                Ok(RunningYieldingSlice::TrapInstalled)
            }
            (Err(error), dreamvm_error::YieldingResumeTerminal::Active)
            | (Err(error), dreamvm_error::YieldingResumeTerminal::Failed) => {
                task.interp.retire_resident_yielding_bif();
                drop(task.pending_selected_dist_spawn.take());
                Err(error)
            }
            _ => {
                task.interp.retire_resident_yielding_bif();
                drop(task.pending_selected_dist_spawn.take());
                Err(dreamvm_error::YieldingResumeFailure::BackendInvariant)
            }
        }
    }

    /// Settle one selected persistent-term call without exposing resident words.
    pub(crate) fn install_running_persistent_term_settlement(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        request: dreamvm_interp::ResidentPersistentTermRequest,
    ) -> RunningResidentMaterialization<
        dreamvm_interp::ResidentPersistentTermRequest,
        dreamvm_interp::ResidentPersistentTermFailure,
    > {
        use dreamvm_gc::ProcessRegionOwnedTermTermBuildPreparationFailure as PreparationFailure;
        use dreamvm_interp::{
            ResidentPersistentTermAction as Action, ResidentPersistentTermFailure as Failure,
            ResidentPersistentTermOperation as Operation, ResidentPersistentTermPointSources,
        };

        let action = match task
            .interp
            .start_or_resume_persistent_term_settlement(&request)
        {
            Ok(action) => action,
            Err(failure) => return RunningResidentMaterialization::Fatal(failure),
        };
        let abort = |task: &mut crate::Task, request, failure| match task
            .interp
            .abort_persistent_term_settlement(request)
        {
            Ok(()) => RunningResidentMaterialization::Fatal(failure),
            Err(abort_failure) => RunningResidentMaterialization::Fatal(abort_failure),
        };
        match action {
            Action::AdvanceDetach => {
                use crate::root_inventory::{
                    RunningResidentPersistentTermDetachFailure as DetachFailure,
                    RunningResidentPersistentTermDetachOutcome as DetachOutcome,
                };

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
                        inventory.advance_resident_persistent_term_detach(
                            heap_scope, term_lease, &request,
                        )
                    },
                );
                match progress {
                    Ok(Ok(DetachOutcome::Retry)) => RunningResidentMaterialization::Retry(request),
                    Ok(Ok(DetachOutcome::SourcesReady)) => {
                        RunningResidentMaterialization::Retry(request)
                    }
                    Ok(Err(DetachFailure::Request(failure))) => abort(task, request, failure),
                    Ok(Err(DetachFailure::Source {
                        failure,
                        retry_safe,
                    })) => {
                        if retry_safe {
                            RunningResidentMaterialization::Retry(request)
                        } else {
                            let _ = failure;
                            abort(task, request, Failure::Detach)
                        }
                    }
                    Err(_) => RunningResidentMaterialization::Retry(request),
                }
            }
            Action::Point => {
                let atom_table = self.context.state.atom_table();
                let scalar_atom = match request.operation() {
                    Operation::Put | Operation::PutNew => atom_table.intern("ok"),
                    Operation::Erase => atom_table.intern("false"),
                    _ => atom_table.intern("undefined"),
                };
                let scalar_atom = match scalar_atom {
                    Ok(atom) => atom,
                    Err(_) => return abort(task, request, Failure::HeapInstall),
                };
                let scalar = match heap_scope.atom(&scalar_atom) {
                    Ok(word) => word,
                    Err(_) => return abort(task, request, Failure::HeapInstall),
                };
                let erase_true = if request.operation() == Operation::Erase {
                    let true_atom = match atom_table.intern("true") {
                        Ok(atom) => atom,
                        Err(_) => return abort(task, request, Failure::HeapInstall),
                    };
                    match heap_scope.atom(&true_atom) {
                        Ok(word) => Some(word),
                        Err(_) => return abort(task, request, Failure::HeapInstall),
                    }
                } else {
                    None
                };
                let sources = match task.interp.take_persistent_term_point_sources(&request) {
                    Ok(sources) => sources,
                    Err(failure) => return abort(task, request, failure),
                };
                let Some(table) = self.persistent_term_table else {
                    return abort(task, request, Failure::StaleRequest);
                };
                match sources {
                    ResidentPersistentTermPointSources::Key { operation, key }
                        if matches!(operation, Operation::Get | Operation::GetDefault) =>
                    {
                        match table.lookup(key) {
                            Ok(Some(result)) => match task
                                .interp
                                .install_persistent_term_owned_result(&request, result)
                            {
                                Ok(()) => RunningResidentMaterialization::Retry(request),
                                Err((failure, result)) => {
                                    drop(result);
                                    abort(task, request, failure)
                                }
                            },
                            Ok(None) if operation == Operation::GetDefault => {
                                let result =
                                    match task.interp.persistent_term_default_word(&request) {
                                        Ok(result) => result,
                                        Err(failure) => return abort(task, request, failure),
                                    };
                                match task.interp.finish_persistent_term_result(&request, result) {
                                    Ok(()) => RunningResidentMaterialization::Installed,
                                    Err(failure) => abort(task, request, failure),
                                }
                            }
                            Ok(None) => match task.interp.finish_persistent_term_badarg(&request) {
                                Ok(()) => RunningResidentMaterialization::Installed,
                                Err(failure) => abort(task, request, failure),
                            },
                            Err(failure) => {
                                let (key, rejection) = failure.into_parts();
                                let sources =
                                    ResidentPersistentTermPointSources::Key { operation, key };
                                if rejection.is_allocation()
                                    && task
                                        .interp
                                        .restore_persistent_term_point_sources(&request, sources)
                                        .is_ok()
                                {
                                    RunningResidentMaterialization::Retry(request)
                                } else {
                                    abort(task, request, Failure::Table)
                                }
                            }
                        }
                    }
                    ResidentPersistentTermPointSources::Pair { operation, cohort }
                        if matches!(operation, Operation::Put | Operation::PutNew) =>
                    {
                        let target =
                            match task.interp.prepare_persistent_term_point_target(&request) {
                                Ok(target) => target,
                                Err(failure) => return abort(task, request, failure),
                            };
                        let outcome = if operation == Operation::Put {
                            table.put_cohort(cohort).map(|()| true)
                        } else {
                            table.put_new_cohort(cohort).map(|outcome| {
                                !matches!(
                                    outcome,
                                    dreamvm_persistent_term::ResidentPutNewOutcome::AlreadyPresentDifferent
                                )
                            })
                        };
                        match outcome {
                            Ok(true) => {
                                task.interp
                                    .publish_persistent_term_point_result(target, scalar);
                                RunningResidentMaterialization::Installed
                            }
                            Ok(false) => {
                                task.interp.publish_persistent_term_point_badarg(target);
                                RunningResidentMaterialization::Installed
                            }
                            Err(failure) => {
                                let (cohort, rejection) = failure.into_parts();
                                let sources =
                                    ResidentPersistentTermPointSources::Pair { operation, cohort };
                                if rejection.is_allocation()
                                    && task
                                        .interp
                                        .restore_persistent_term_point_sources(&request, sources)
                                        .is_ok()
                                {
                                    RunningResidentMaterialization::Retry(request)
                                } else {
                                    abort(task, request, Failure::Table)
                                }
                            }
                        }
                    }
                    ResidentPersistentTermPointSources::Key {
                        operation: Operation::Erase,
                        key,
                    } => {
                        let target =
                            match task.interp.prepare_persistent_term_point_target(&request) {
                                Ok(target) => target,
                                Err(failure) => return abort(task, request, failure),
                            };
                        match table.erase(key) {
                            Ok(removed) => {
                                let result = if removed {
                                    erase_true
                                        .expect("erase prebuilds its true result before commit")
                                } else {
                                    scalar
                                };
                                task.interp
                                    .publish_persistent_term_point_result(target, result);
                                RunningResidentMaterialization::Installed
                            }
                            Err(failure) => {
                                let (key, rejection) = failure.into_parts();
                                let sources = ResidentPersistentTermPointSources::Key {
                                    operation: Operation::Erase,
                                    key,
                                };
                                if rejection.is_allocation()
                                    && task
                                        .interp
                                        .restore_persistent_term_point_sources(&request, sources)
                                        .is_ok()
                                {
                                    RunningResidentMaterialization::Retry(request)
                                } else {
                                    abort(task, request, Failure::Table)
                                }
                            }
                        }
                    }
                    ResidentPersistentTermPointSources::Key { .. }
                    | ResidentPersistentTermPointSources::Pair { .. } => {
                        abort(task, request, Failure::StaleRequest)
                    }
                }
            }
            Action::StartSnapshot => {
                let Some(table) = self.persistent_term_table else {
                    return abort(task, request, Failure::StaleRequest);
                };
                let cursor = table.begin_snapshot();
                match task
                    .interp
                    .install_persistent_term_snapshot(&request, cursor)
                {
                    Ok(()) => RunningResidentMaterialization::Retry(request),
                    Err((Failure::Allocation, cursor)) => {
                        drop(cursor);
                        RunningResidentMaterialization::Retry(request)
                    }
                    Err((failure, cursor)) => {
                        drop(cursor);
                        abort(task, request, failure)
                    }
                }
            }
            Action::AdvanceSnapshot => {
                match task.interp.advance_persistent_term_snapshot(&request) {
                    Ok(_) => RunningResidentMaterialization::Retry(request),
                    Err(Failure::Allocation) => RunningResidentMaterialization::Retry(request),
                    Err(failure) => abort(task, request, failure),
                }
            }
            Action::StartInfo => {
                let Some(table) = self.persistent_term_table else {
                    return abort(task, request, Failure::StaleRequest);
                };
                let cursor = table.begin_info();
                match task.interp.install_persistent_term_info(&request, cursor) {
                    Ok(()) => RunningResidentMaterialization::Retry(request),
                    Err((failure, cursor)) => {
                        drop(cursor);
                        abort(task, request, failure)
                    }
                }
            }
            Action::AdvanceInfo => match task.interp.advance_persistent_term_info(&request, 64) {
                Ok((_ready, work)) => {
                    task.interp.charge_persistent_term_work(work);
                    RunningResidentMaterialization::Retry(request)
                }
                Err(Failure::Allocation) => RunningResidentMaterialization::Retry(request),
                Err(failure) => abort(task, request, failure),
            },
            Action::Import => {
                let (owned, plan) = match task.interp.take_persistent_term_import(&request) {
                    Ok(recipe) => recipe,
                    Err(Failure::Allocation) => {
                        return RunningResidentMaterialization::Retry(request);
                    }
                    Err(failure) => return abort(task, request, failure),
                };
                let mut owned = Some(owned);
                let mut plan = Some(plan);
                let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
                let root_plan = RootCountPlan::running(
                    self.process(),
                    &task.interp,
                    x_extent,
                    y_extent,
                    task.parked_apply_task(),
                );
                let atom_table = self.context.state.arc_atom_table();
                let attempt = self.with_running_root_inventory(
                    task,
                    x_extent,
                    y_extent,
                    root_plan,
                    |term_lease, inventory| {
                        let mut retained_zero_roots = None;
                        let installer = heap_scope.prepare_guarded_owned_term_term_build(
                            term_lease,
                            &mut owned,
                            &mut plan,
                            |atom: erly_symbols::Atom| atom_table.intern(atom.as_str()),
                            |admission| {
                                let inventory = inventory.admit(admission)?;
                                let (roots, zero_roots) =
                                    inventory.into_process_region_install_parts();
                                retained_zero_roots = Some(zero_roots);
                                Ok::<_, crate::root_inventory::RootInventoryAdmissionError>(roots)
                            },
                        );
                        let installer = match installer {
                            Ok(installer) => installer,
                            Err(
                                PreparationFailure::Inventory(_)
                                | PreparationFailure::RootScratchAllocationFailure | PreparationFailure::EncodeFenced,
                            ) => {
                                return Err(Failure::RootInventory);
                            }
                            Err(PreparationFailure::Build(rejection)) => {
                                let allocation = matches!(
                                    rejection,
                                    dreamvm_term::OwnedTermTermBuildPreparationRejection::OwnedTerm(
                                        dreamvm_term::OwnedTermImportBatchPreparationRejection::Storage,
                                    ) | dreamvm_term::OwnedTermTermBuildPreparationRejection::Plan(
                                        dreamvm_term::TermBuildPlanPreparationRejection::Allocation,
                                    )
                                );
                                return Err(if allocation {
                                    Failure::Allocation
                                } else {
                                    Failure::Build
                                });
                            }
                            Err(PreparationFailure::TermDomain(_)) => {
                                return Err(Failure::HeapInstall);
                            }
                        };
                        let retained_zero_roots = retained_zero_roots
                            .expect("a persistent-term import admitted every running root");
                        let commit = installer.install_recoverable().map_err(|failure| {
                            let retryable = !failure.failure.retirement_incident
                                && matches!(
                                    failure.failure.rejection,
                                    dreamvm_term::RegionSetFragmentInstallRejection::AllocationFailure
                                );
                            owned = Some(failure.owned);
                            plan = Some(failure.plan);
                            if retryable {
                                Failure::Allocation
                            } else {
                                Failure::HeapInstall
                            }
                        })?;
                        let (built, _objects, _words, retirement_incident) = commit.into_parts();
                        drop(retained_zero_roots);
                        if retirement_incident {
                            return Err(Failure::HeapInstall);
                        }
                        Ok(built)
                    },
                );
                match attempt {
                    Ok(Ok(built)) => {
                        let mut result = heap_scope.nil();
                        let mut built = built;
                        let literal_area_admissions = built.take_literal_area_admission_custody();
                        built.publish_into(&mut result);
                        let terminal = task.interp.finish_persistent_term_result(&request, result);
                        let outcome = match terminal {
                            Ok(()) => RunningResidentMaterialization::Installed,
                            Err(failure) => abort(task, request, failure),
                        };
                        drop(literal_area_admissions);
                        outcome
                    }
                    Ok(Err(Failure::RootInventory | Failure::Allocation)) | Err(_) => {
                        let owned = owned.take().expect("a retry retains its owned roles");
                        let plan = plan.take().expect("a retry retains its build plan");
                        match task
                            .interp
                            .restore_persistent_term_import(&request, owned, plan)
                        {
                            Ok(()) => RunningResidentMaterialization::Retry(request),
                            Err((owned, plan)) => {
                                drop((owned, plan));
                                abort(task, request, Failure::RootInventory)
                            }
                        }
                    }
                    Ok(Err(failure)) => abort(task, request, failure),
                }
            }
            Action::Ready | Action::Badarg => RunningResidentMaterialization::Installed,
        }
    }

    /// Settle one selected ETS lookup or membership without exposing roots.
    pub(crate) fn install_running_ets_settlement(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        request: dreamvm_interp::ResidentEtsRequest,
    ) -> RunningResidentMaterialization<
        dreamvm_interp::ResidentEtsRequest,
        dreamvm_interp::ResidentEtsFailure,
    > {
        use dreamvm_gc::ProcessRegionOwnedTermTermBuildPreparationFailure as PreparationFailure;
        use dreamvm_interp::{ResidentEtsAction as Action, ResidentEtsFailure as Failure};

        let action = match task.interp.start_or_resume_ets_settlement(&request) {
            Ok(action) => action,
            Err(Failure::Allocation | Failure::RootInventory) => {
                return RunningResidentMaterialization::Retry(request);
            }
            Err(failure) => return RunningResidentMaterialization::Fatal(failure),
        };
        let abort = |task: &mut crate::Task, request, failure| match task
            .interp
            .abort_ets_settlement(request)
        {
            Ok(()) => RunningResidentMaterialization::Fatal(failure),
            Err(abort_failure) => RunningResidentMaterialization::Fatal(abort_failure),
        };
        match action {
            Action::AdvanceFixation => match task.interp.advance_ets_fixation(&request) {
                Ok(()) => RunningResidentMaterialization::Installed,
                Err(Failure::Allocation | Failure::RootInventory) => {
                    RunningResidentMaterialization::Retry(request)
                }
                Err(failure) => abort(task, request, failure),
            },
            action @ (Action::BuildInfo | Action::BuildCompiledMatchSpecCons) => {
                use dreamvm_gc::ProcessRegionTermBuildPreparationFailure as BuildFailure;
                let cons = matches!(action, Action::BuildCompiledMatchSpecCons);
                if !cons {
                    match task.interp.advance_ets_clear_preparation(&request) {
                        Ok(true) => {}
                        Ok(false) => return RunningResidentMaterialization::Installed,
                        Err(Failure::Allocation | Failure::RootInventory) => {
                            return RunningResidentMaterialization::Retry(request);
                        }
                        Err(failure) => return abort(task, request, failure),
                    }
                }
                let plan = match if cons {
                    task.interp.ets_compiled_run_cons_plan(&request)
                } else {
                    task.interp.ets_info_build_plan(&request)
                } {
                    Ok(plan) => plan,
                    Err(Failure::Allocation | Failure::RootInventory) => {
                        return RunningResidentMaterialization::Retry(request);
                    }
                    Err(failure) => return abort(task, request, failure),
                };
                let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
                let root_plan = RootCountPlan::running(
                    self.process(),
                    &task.interp,
                    x_extent,
                    y_extent,
                    task.parked_apply_task(),
                );
                let root_map = if cons {
                    let local = match task.interp.ets_compiled_run_cons_root_ordinals(&request) {
                        Ok(local) => local,
                        Err(failure) => return abort(task, request, failure),
                    };
                    match root_plan.resident_ets_term_build_root_map(local) {
                        Ok(root_map) => root_map,
                        Err(
                            crate::root_inventory::ResidentEtsTermBuildRootMapRejection::Allocation,
                        ) => return RunningResidentMaterialization::Retry(request),
                        Err(_) => return abort(task, request, Failure::RootInventory),
                    }
                } else {
                    match root_plan.terminal_term_build_root_map() {
                        Ok(root_map) => root_map,
                        Err(_) => return RunningResidentMaterialization::Retry(request),
                    }
                };
                let atom_table = self.context.state.arc_atom_table();
                let attempt = self.with_running_root_inventory(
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
                                let (roots, zero_roots) =
                                    inventory.into_process_region_install_parts();
                                retained_zero_roots = Some(zero_roots);
                                Ok::<_, crate::root_inventory::RootInventoryAdmissionError>(roots)
                            },
                        );
                        let prepared = match prepared {
                            Ok(prepared) => prepared,
                            Err(BuildFailure::Inventory(_)) => {
                                return Err(Failure::RootInventory);
                            }
                            Err(
                                BuildFailure::RootScratchAllocationFailure
                                | BuildFailure::EncodeFenced,
                            )
                            | Err(BuildFailure::Plan(
                                dreamvm_term::TermBuildPlanPreparationRejection::Allocation,
                            )) => return Err(Failure::Allocation),
                            Err(
                                BuildFailure::TermDomain(_)
                                | BuildFailure::Pins(_)
                                | BuildFailure::Plan(_),
                            ) => return Err(Failure::HeapInstall),
                        };
                        let retained_zero_roots = retained_zero_roots
                            .expect("an ETS info/2 build admitted every running root");
                        let commit = prepared.build().map_err(|rejection| match rejection {
                            dreamvm_term::RegionSetTermBuildRejection::Allocation => {
                                Failure::Allocation
                            }
                            _ => Failure::HeapInstall,
                        })?;
                        let (built, _objects, _words, retirement_incident) = commit.into_parts();
                        drop(retained_zero_roots);
                        if retirement_incident {
                            return Err(Failure::HeapInstall);
                        }
                        Ok(built)
                    },
                );
                match attempt {
                    Ok(Ok(built)) => {
                        let mut result = heap_scope.nil();
                        built.publish_into(&mut result);
                        match if cons {
                            task.interp.finish_ets_compiled_run_cons(&request, result)
                        } else {
                            let heir_alive = match task.interp.ets_setopts_heir_target(&request) {
                                Ok(heir) => {
                                    heir.is_none_or(|pid| self.context.is_alive_observed(pid))
                                }
                                Err(failure) => return abort(task, request, failure),
                            };
                            let micros = dreamvm_bif_erlang::os_system_time_us().max(0) as u64;
                            let seconds = micros / 1_000_000;
                            let fixation_time = dreamvm_ets::ResidentEtsFixationTime {
                                monotonic: dreamvm_timer::now_ns(),
                                timestamp: [
                                    seconds / 1_000_000,
                                    seconds % 1_000_000,
                                    micros % 1_000_000,
                                ],
                            };
                            task.interp
                                .finish_ets_info(&request, result, heir_alive, fixation_time)
                        } {
                            Ok(()) => RunningResidentMaterialization::Installed,
                            Err(failure) => abort(task, request, failure),
                        }
                    }
                    Ok(Err(Failure::Allocation | Failure::RootInventory)) | Err(_) => {
                        RunningResidentMaterialization::Retry(request)
                    }
                    Ok(Err(failure)) => abort(task, request, failure),
                }
            }
            action @ (Action::BeginInfoBinary | Action::BeginInfoFixation) => {
                let tail = heap_scope.nil();
                match if matches!(action, Action::BeginInfoFixation) {
                    task.interp.begin_ets_info_fixation(&request, tail)
                } else {
                    task.interp.begin_ets_info_binary(&request, tail)
                } {
                    Ok(()) => RunningResidentMaterialization::Installed,
                    Err(Failure::Allocation | Failure::RootInventory) => {
                        RunningResidentMaterialization::Retry(request)
                    }
                    Err(failure) => abort(task, request, failure),
                }
            }
            action @ (Action::AdvanceInfoBinary | Action::AdvanceInfoFixation) => {
                match if matches!(action, Action::AdvanceInfoFixation) {
                    task.interp.advance_ets_info_fixation(&request)
                } else {
                    task.interp.advance_ets_info_binary(&request)
                } {
                    Ok(work_charged) => {
                        task.interp
                            .charge_reductions(u32::try_from(work_charged).unwrap_or(u32::MAX));
                        RunningResidentMaterialization::Installed
                    }
                    Err(Failure::Allocation | Failure::RootInventory) => {
                        RunningResidentMaterialization::Retry(request)
                    }
                    Err(failure) => abort(task, request, failure),
                }
            }
            action @ (Action::BuildInfoBinaryItem | Action::BuildInfoFixationItem) => {
                use dreamvm_gc::ProcessRegionTermBuildPreparationFailure as BuildFailure;
                let fixation = matches!(action, Action::BuildInfoFixationItem);
                let (tail, plan) = match if fixation {
                    task.interp.take_ets_info_fixation_build(&request)
                } else {
                    task.interp.take_ets_info_binary_build(&request)
                } {
                    Ok(build) => build,
                    Err(Failure::Allocation | Failure::RootInventory) => {
                        return RunningResidentMaterialization::Retry(request);
                    }
                    Err(failure) => return abort(task, request, failure),
                };
                let pin = match heap_scope.with_term_ref(tail, |tail| {
                    dreamvm_gc::ProcessTermScope::pin_term_ref(&tail)
                }) {
                    Ok(Ok(pin)) => pin,
                    Ok(Err(_)) | Err(_) => return abort(task, request, Failure::Projection),
                };
                let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
                let root_plan = RootCountPlan::running(
                    self.process(),
                    &task.interp,
                    x_extent,
                    y_extent,
                    task.parked_apply_task(),
                );
                let atom_table = self.context.state.arc_atom_table();
                let attempt = self.with_running_root_inventory(
                    task,
                    x_extent,
                    y_extent,
                    root_plan,
                    |term_lease, inventory| {
                        let mut retained_zero_roots = None;
                        let prepared = heap_scope.prepare_term_build_with_pins(
                            term_lease,
                            plan,
                            vec![pin],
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
                            Err(BuildFailure::Inventory(_)) => {
                                return Err(Failure::RootInventory);
                            }
                            Err(
                                BuildFailure::RootScratchAllocationFailure
                                | BuildFailure::EncodeFenced,
                            )
                            | Err(BuildFailure::Plan(
                                dreamvm_term::TermBuildPlanPreparationRejection::Allocation,
                            )) => return Err(Failure::Allocation),
                            Err(
                                BuildFailure::TermDomain(_)
                                | BuildFailure::Pins(_)
                                | BuildFailure::Plan(_),
                            ) => return Err(Failure::HeapInstall),
                        };
                        let retained_zero_roots = retained_zero_roots
                            .expect("an ETS binary-info cell build admitted every running root");
                        let commit = prepared.build().map_err(|rejection| match rejection {
                            dreamvm_term::RegionSetTermBuildRejection::Allocation => {
                                Failure::Allocation
                            }
                            _ => Failure::HeapInstall,
                        })?;
                        let (built, _objects, _words, retirement_incident) = commit.into_parts();
                        drop(retained_zero_roots);
                        if retirement_incident {
                            return Err(Failure::HeapInstall);
                        }
                        Ok(built)
                    },
                );
                match attempt {
                    Ok(Ok(built)) => {
                        let mut result = heap_scope.nil();
                        built.publish_into(&mut result);
                        match if fixation {
                            task.interp.finish_ets_info_fixation_item(&request, result)
                        } else {
                            task.interp.finish_ets_info_binary_item(&request, result)
                        } {
                            Ok(()) => {
                                task.interp.charge_reductions(1);
                                RunningResidentMaterialization::Installed
                            }
                            Err(failure) => abort(task, request, failure),
                        }
                    }
                    Ok(Err(Failure::Allocation | Failure::RootInventory)) | Err(_) => {
                        RunningResidentMaterialization::Retry(request)
                    }
                    Ok(Err(failure)) => abort(task, request, failure),
                }
            }
            Action::FinishInfoBinary => match task.interp.finish_ets_info_binary(&request) {
                Ok(()) => RunningResidentMaterialization::Installed,
                Err(failure) => abort(task, request, failure),
            },
            Action::FinishInfoFixation => match task.interp.finish_ets_info_fixation(&request) {
                Ok(()) => RunningResidentMaterialization::Installed,
                Err(failure) => abort(task, request, failure),
            },
            Action::BeginAll => {
                let is_request = match task.interp.ets_all_is_request(&request) {
                    Ok(value) => value,
                    Err(failure) => return abort(task, request, failure),
                };
                let prepared_request = if is_request {
                    let identity = match task.interp.ets_all_request_identity(&request) {
                        Ok(identity) => identity,
                        Err(failure) => return abort(task, request, failure),
                    };
                    let (reference, schedulers) = if let Some(identity) = identity {
                        identity
                    } else {
                        let Some(vm) = self.vm_registries else {
                            return abort(task, request, Failure::Projection);
                        };
                        let schedulers = vm
                            .total_schedulers
                            .load(std::sync::atomic::Ordering::Relaxed);
                        if schedulers == 0 {
                            return abort(task, request, Failure::Projection);
                        }
                        let reference = self.context.state.mint_ref();
                        if let Err(failure) = task.interp.retain_ets_all_request_identity(
                            &request,
                            reference.clone(),
                            schedulers,
                        ) {
                            return abort(task, request, failure);
                        }
                        (reference, schedulers)
                    };
                    let plan = match PreparedTermBuildPlan::build(0, move |builder, _| {
                        let reference = builder.reference(reference)?;
                        builder.select_result(reference)
                    }) {
                        Ok(plan) => plan,
                        Err(dreamvm_term::RegionSetTermBuildRejection::Allocation) => {
                            return RunningResidentMaterialization::Retry(request);
                        }
                        Err(_) => return abort(task, request, Failure::Projection),
                    };
                    let built =
                        match self.build_running_ets_all_term(task, heap_scope, plan, Vec::new()) {
                            Ok(built) => built,
                            Err(Failure::Allocation | Failure::RootInventory) => {
                                return RunningResidentMaterialization::Retry(request);
                            }
                            Err(failure) => return abort(task, request, failure),
                        };
                    let mut reference = heap_scope.nil();
                    built.publish_into(&mut reference);
                    Some((reference, schedulers))
                } else {
                    None
                };
                let tail = heap_scope.nil();
                let result = match prepared_request {
                    Some((reference, schedulers)) => task
                        .interp
                        .begin_ets_all_request(&request, tail, reference, schedulers),
                    None => task.interp.begin_ets_all(&request, tail),
                };
                match result {
                    Ok(()) => RunningResidentMaterialization::Installed,
                    Err(Failure::Allocation | Failure::RootInventory) => {
                        RunningResidentMaterialization::Retry(request)
                    }
                    Err(failure) => abort(task, request, failure),
                }
            }
            Action::PublishAllReply => {
                let (reference, list) = match task.interp.ets_all_reply_roots(&request) {
                    Ok(roots) => roots,
                    Err(failure) => return abort(task, request, failure),
                };
                let mut pins = Vec::new();
                let count = 1 + usize::from(list.is_some());
                if pins.try_reserve_exact(count).is_err() {
                    return RunningResidentMaterialization::Retry(request);
                }
                for word in core::iter::once(reference).chain(list) {
                    let pin = match heap_scope.with_term_ref(word, |value| {
                        dreamvm_gc::ProcessTermScope::pin_term_ref(&value)
                    }) {
                        Ok(Ok(pin)) => pin,
                        _ => return abort(task, request, Failure::Projection),
                    };
                    pins.push(pin);
                }
                let plan = match PreparedTermBuildPlan::build(count, |builder, roots| {
                    let reference = builder.existing(
                        roots
                            .get(0)
                            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                    )?;
                    let list = if count == 2 {
                        builder.existing(
                            roots
                                .get(1)
                                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                        )?
                    } else {
                        builder.nil()?
                    };
                    let reply = builder.tuple(&[reference, list])?;
                    builder.select_result(reply)
                }) {
                    Ok(plan) => plan,
                    Err(RegionSetTermBuildRejection::Allocation) => {
                        return RunningResidentMaterialization::Retry(request);
                    }
                    Err(_) => return abort(task, request, Failure::Projection),
                };
                let mut output = Vec::new();
                if output.try_reserve_exact(1).is_err() || output.capacity() != 1 {
                    return RunningResidentMaterialization::Retry(request);
                }
                output.push(heap_scope.non_value());
                let mut output = output.into_boxed_slice();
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
                    Err(_) => return RunningResidentMaterialization::Retry(request),
                };
                let built = match self.build_running_ets_all_term(task, heap_scope, plan, pins) {
                    Ok(built) => built,
                    Err(failure) => {
                        self.process_mut()
                            .inbox
                            .cancel_message_insertion(reservation)
                            .expect("exclusive all-request publication remains unpublished");
                        return match failure {
                            Failure::Allocation | Failure::RootInventory => {
                                RunningResidentMaterialization::Retry(request)
                            }
                            failure => abort(task, request, failure),
                        };
                    }
                };
                built.publish_into(&mut output[0]);
                self.process_mut()
                    .inbox
                    .publish_reserved_messages(reservation, output);
                task.interp
                    .finish_ets_all_reply(&request)
                    .expect("exact all-request progress advances only after committed publication");
                task.interp.charge_reductions(1);
                RunningResidentMaterialization::Installed
            }
            Action::BuildAllItem => {
                let (tail, plan) = match task.interp.take_ets_all_build(&request) {
                    Ok(build) => build,
                    Err(Failure::Allocation | Failure::RootInventory) => {
                        return RunningResidentMaterialization::Retry(request);
                    }
                    Err(failure) => return abort(task, request, failure),
                };
                let pin = match heap_scope.with_term_ref(tail, |tail| {
                    dreamvm_gc::ProcessTermScope::pin_term_ref(&tail)
                }) {
                    Ok(Ok(pin)) => pin,
                    Ok(Err(_)) | Err(_) => return abort(task, request, Failure::Projection),
                };
                let mut pins = Vec::new();
                if pins.try_reserve_exact(1).is_err() {
                    return RunningResidentMaterialization::Retry(request);
                }
                pins.push(pin);
                let attempt = self.build_running_ets_all_term(task, heap_scope, plan, pins);
                match attempt {
                    Ok(built) => {
                        let mut result = heap_scope.nil();
                        built.publish_into(&mut result);
                        match task.interp.finish_ets_all_item(&request, result) {
                            Ok(()) => {
                                task.interp.charge_reductions(1);
                                RunningResidentMaterialization::Installed
                            }
                            Err(failure) => abort(task, request, failure),
                        }
                    }
                    Err(Failure::Allocation | Failure::RootInventory) => {
                        RunningResidentMaterialization::Retry(request)
                    }
                    Err(failure) => abort(task, request, failure),
                }
            }
            Action::FinishAll => match task.interp.finish_ets_all(&request) {
                Ok(()) => RunningResidentMaterialization::Installed,
                Err(failure) => abort(task, request, failure),
            },
            Action::ProjectPageResume => {
                let source = match task.interp.ets_page_resume_source(&request) {
                    Ok(source) => source,
                    Err(failure) => return abort(task, request, failure),
                };
                let mut anchor = heap_scope.nil();
                task.interp.charge_reductions(1);
                match heap_scope.project_tuple_element_into(source, 1, &mut anchor) {
                    Ok(true) => match task
                        .interp
                        .finish_ets_page_resume_projection(&request, anchor)
                    {
                        Ok(()) => RunningResidentMaterialization::Installed,
                        Err(failure) => abort(task, request, failure),
                    },
                    Ok(false) | Err(_) => abort(task, request, Failure::Projection),
                }
            }
            Action::ProjectHeirData => {
                use dreamvm_interp::ResidentEtsHeirDataProjection as Projection;
                let projection = match task.interp.ets_heir_data_projection(&request) {
                    Ok(projection) => projection,
                    Err(failure) => return abort(task, request, failure),
                };
                task.interp.charge_reductions(1);
                let tuple = match projection {
                    Projection::OptionsTuple(option) => {
                        return match task.interp.finish_ets_setopts_option_projection(
                            &request,
                            Some(option),
                            heap_scope.nil(),
                        ) {
                            Ok(()) => RunningResidentMaterialization::Installed,
                            Err(failure) => abort(task, request, failure),
                        };
                    }
                    Projection::OptionsList(mut cursor) => {
                        let mut option = heap_scope.nil();
                        return match heap_scope.project_list_cell_into(&mut cursor, &mut option) {
                            Ok(dreamvm_term::RegionSetResidentListCell::Cons) => {
                                match task.interp.finish_ets_setopts_option_projection(
                                    &request,
                                    Some(option),
                                    cursor,
                                ) {
                                    Ok(()) => RunningResidentMaterialization::Installed,
                                    Err(failure) => abort(task, request, failure),
                                }
                            }
                            Ok(dreamvm_term::RegionSetResidentListCell::Nil) => {
                                match task.interp.finish_ets_setopts_option_projection(
                                    &request,
                                    None,
                                    heap_scope.nil(),
                                ) {
                                    Ok(()) => RunningResidentMaterialization::Installed,
                                    Err(failure) => abort(task, request, failure),
                                }
                            }
                            Ok(dreamvm_term::RegionSetResidentListCell::Improper) => {
                                match task.interp.reject_ets_setopts_options(&request) {
                                    Ok(()) => RunningResidentMaterialization::Installed,
                                    Err(failure) => abort(task, request, failure),
                                }
                            }
                            Err(_) => abort(task, request, Failure::Projection),
                        };
                    }
                    Projection::GiftTuple(tuple) => tuple,
                    Projection::NewList {
                        mut cursor,
                        remaining,
                    } => {
                        let mut option = heap_scope.nil();
                        match heap_scope.project_list_cell_into(&mut cursor, &mut option) {
                            Ok(dreamvm_term::RegionSetResidentListCell::Cons) => {}
                            Ok(dreamvm_term::RegionSetResidentListCell::Nil)
                            | Ok(dreamvm_term::RegionSetResidentListCell::Improper)
                            | Err(_) => return abort(task, request, Failure::Projection),
                        }
                        if remaining != 0 {
                            return match task
                                .interp
                                .advance_ets_heir_data_projection(&request, cursor)
                            {
                                Ok(()) => RunningResidentMaterialization::Installed,
                                Err(failure) => abort(task, request, failure),
                            };
                        }
                        option
                    }
                };
                let mut data = heap_scope.nil();
                match heap_scope.project_tuple_element_into(tuple, 2, &mut data) {
                    Ok(true) => {}
                    Ok(false) | Err(_) => return abort(task, request, Failure::Projection),
                }
                match task.interp.finish_ets_heir_data_projection(&request, data) {
                    Ok(()) => RunningResidentMaterialization::Installed,
                    Err(failure) => abort(task, request, failure),
                }
            }
            action @ (Action::DetachHeirData
            | Action::DetachMatchPattern
            | Action::DetachCompiledMatchSpecSource
            | Action::DetachInsertKey
            | Action::DetachInsertObject
            | Action::DetachDeleteObject) => {
                use crate::root_inventory::{
                    RunningResidentEtsDetachFailure as DetachFailure,
                    RunningResidentEtsDetachOutcome as DetachOutcome,
                };
                use dreamvm_interp::ResidentEtsDetachSource as Source;
                let source = match action {
                    Action::DetachHeirData => Source::HeirData,
                    Action::DetachMatchPattern => Source::MatchPattern,
                    Action::DetachCompiledMatchSpecSource => {
                        match task.interp.ets_compiled_run_detach_source(&request) {
                            Ok(source) => source,
                            Err(failure) => return abort(task, request, failure),
                        }
                    }
                    Action::DetachInsertKey => Source::InsertKey,
                    Action::DetachInsertObject => Source::InsertObject,
                    Action::DetachDeleteObject => Source::DeleteObject,
                    _ => unreachable!("ETS source detach action"),
                };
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
                        inventory.advance_resident_ets_source_detach(
                            heap_scope, term_lease, &request, source,
                        )
                    },
                );
                match progress {
                    Ok(Ok(DetachOutcome::Retry)) => RunningResidentMaterialization::Retry(request),
                    Ok(Ok(DetachOutcome::SourcesReady)) => {
                        RunningResidentMaterialization::Installed
                    }
                    Ok(Err(DetachFailure::Request(failure))) => abort(task, request, failure),
                    Ok(Err(DetachFailure::Source {
                        failure,
                        retry_safe,
                    })) => {
                        if retry_safe {
                            RunningResidentMaterialization::Retry(request)
                        } else {
                            let _ = failure;
                            abort(task, request, Failure::HeapInstall)
                        }
                    }
                    Err(_) => RunningResidentMaterialization::Retry(request),
                }
            }
            Action::PrepareCreate => match task.interp.prepare_ets_create(&request) {
                Ok(()) => RunningResidentMaterialization::Installed,
                Err(Failure::Allocation | Failure::RootInventory) => {
                    RunningResidentMaterialization::Retry(request)
                }
                Err(failure) => abort(task, request, failure),
            },
            Action::BuildCreateResult => {
                use dreamvm_gc::ProcessRegionTermBuildPreparationFailure as BuildFailure;

                let plan = match task.interp.take_ets_create_build(&request) {
                    Ok(plan) => plan,
                    Err(Failure::Allocation | Failure::RootInventory) => {
                        return RunningResidentMaterialization::Retry(request);
                    }
                    Err(failure) => return abort(task, request, failure),
                };
                let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
                let root_plan = RootCountPlan::running(
                    self.process(),
                    &task.interp,
                    x_extent,
                    y_extent,
                    task.parked_apply_task(),
                );
                let atom_table = self.context.state.arc_atom_table();
                let attempt = self.with_running_root_inventory(
                    task,
                    x_extent,
                    y_extent,
                    root_plan,
                    |term_lease, inventory| {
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
                            Err(BuildFailure::Inventory(_)) => {
                                return Err(Failure::RootInventory);
                            }
                            Err(
                                BuildFailure::RootScratchAllocationFailure
                                | BuildFailure::EncodeFenced,
                            )
                            | Err(BuildFailure::Plan(
                                dreamvm_term::TermBuildPlanPreparationRejection::Allocation,
                            )) => return Err(Failure::Allocation),
                            Err(
                                BuildFailure::TermDomain(_)
                                | BuildFailure::Pins(_)
                                | BuildFailure::Plan(_),
                            ) => return Err(Failure::HeapInstall),
                        };
                        let retained_zero_roots = retained_zero_roots
                            .expect("an ETS handle build admitted every running root");
                        let commit = prepared.build().map_err(|rejection| match rejection {
                            dreamvm_term::RegionSetTermBuildRejection::Allocation => {
                                Failure::Allocation
                            }
                            _ => Failure::HeapInstall,
                        })?;
                        let (built, _objects, _words, retirement_incident) = commit.into_parts();
                        drop(retained_zero_roots);
                        if retirement_incident {
                            return Err(Failure::HeapInstall);
                        }
                        Ok(built)
                    },
                );
                match attempt {
                    Ok(Ok(built)) => {
                        let mut result = heap_scope.nil();
                        built.publish_into(&mut result);
                        match task.interp.finish_ets_create_build(&request, result) {
                            Ok(()) => RunningResidentMaterialization::Installed,
                            Err(failure) => abort(task, request, failure),
                        }
                    }
                    Ok(Err(Failure::Allocation | Failure::RootInventory)) | Err(_) => {
                        RunningResidentMaterialization::Retry(request)
                    }
                    Ok(Err(failure)) => abort(task, request, failure),
                }
            }
            Action::CommitCreate => match task.interp.commit_ets_create(&request) {
                Ok(()) => RunningResidentMaterialization::Installed,
                Err(Failure::Allocation | Failure::RootInventory) => {
                    RunningResidentMaterialization::Retry(request)
                }
                Err(failure) => abort(task, request, failure),
            },
            Action::AdvanceCounter => {
                let budget = task.interp.fcalls.max(1) as usize;
                match task
                    .interp
                    .advance_ets_counter(&request, heap_scope, budget)
                {
                    Ok(()) => RunningResidentMaterialization::Installed,
                    Err(Failure::Allocation | Failure::RootInventory) => {
                        RunningResidentMaterialization::Retry(request)
                    }
                    Err(Failure::Badarg) => match task.interp.finish_ets_badarg(&request) {
                        Ok(()) => RunningResidentMaterialization::Installed,
                        Err(failure) => abort(task, request, failure),
                    },
                    Err(failure) => abort(task, request, failure),
                }
            }
            Action::BuildCounterResult => {
                use dreamvm_gc::ProcessRegionTermBuildPreparationFailure as BuildFailure;
                let (pins, plan) = match task.interp.take_ets_counter_build(&request, heap_scope) {
                    Ok(build) => build,
                    Err(Failure::Allocation | Failure::RootInventory) => {
                        return RunningResidentMaterialization::Retry(request);
                    }
                    Err(failure) => return abort(task, request, failure),
                };
                let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
                let root_plan = RootCountPlan::running(
                    self.process(),
                    &task.interp,
                    x_extent,
                    y_extent,
                    task.parked_apply_task(),
                );
                let atom_table = self.context.state.arc_atom_table();
                let attempt = self.with_running_root_inventory(
                    task,
                    x_extent,
                    y_extent,
                    root_plan,
                    |term_lease, inventory| {
                        let mut retained_zero_roots = None;
                        let prepared = heap_scope
                            .prepare_term_build_with_pins(
                                term_lease,
                                plan,
                                pins,
                                |atom: erly_symbols::Atom| atom_table.intern(atom.as_str()),
                                |admission| {
                                    let admitted = inventory.admit(admission)?;
                                    let (roots, zero_roots) =
                                        admitted.into_process_region_install_parts();
                                    retained_zero_roots = Some(zero_roots);
                                    Ok::<_, crate::root_inventory::RootInventoryAdmissionError>(
                                        roots,
                                    )
                                },
                            )
                            .map_err(|failure| match failure {
                                BuildFailure::Inventory(_) => Failure::RootInventory,
                                BuildFailure::RootScratchAllocationFailure
                                | BuildFailure::Plan(
                                    dreamvm_term::TermBuildPlanPreparationRejection::Allocation,
                                ) => Failure::Allocation,
                                _ => Failure::HeapInstall,
                            })?;
                        let commit = prepared.build().map_err(|failure| match failure {
                            dreamvm_term::RegionSetTermBuildRejection::Allocation => {
                                Failure::Allocation
                            }
                            _ => Failure::HeapInstall,
                        })?;
                        let (built, _, _, retirement_incident) = commit.into_parts();
                        drop(retained_zero_roots);
                        if retirement_incident {
                            return Err(Failure::HeapInstall);
                        }
                        Ok(built)
                    },
                );
                match attempt {
                    Ok(Ok(built)) => {
                        let mut result = heap_scope.nil();
                        built.publish_into(&mut result);
                        match task
                            .interp
                            .finish_ets_counter_build(&request, heap_scope, result)
                        {
                            Ok(()) => RunningResidentMaterialization::Installed,
                            Err(failure) => abort(task, request, failure),
                        }
                    }
                    Ok(Err(Failure::Allocation | Failure::RootInventory)) | Err(_) => {
                        match task.interp.retry_ets_counter_build(&request) {
                            Ok(()) => RunningResidentMaterialization::Retry(request),
                            Err(failure) => abort(task, request, failure),
                        }
                    }
                    Ok(Err(failure)) => abort(task, request, failure),
                }
            }
            Action::CommitCounter => match task.interp.commit_ets_counter(&request) {
                Ok(
                    dreamvm_interp::ResidentEtsCounterCommitProgress::Published
                    | dreamvm_interp::ResidentEtsCounterCommitProgress::Restarted,
                ) => {
                    // Like stale Delete/Take, a consumed mutation releases the
                    // action; the original holder selects its restored query.
                    RunningResidentMaterialization::Installed
                }
                Ok(dreamvm_interp::ResidentEtsCounterCommitProgress::AwaitingRetirement) => {
                    RunningResidentMaterialization::Retry(request)
                }
                Err(Failure::Allocation | Failure::RootInventory) => {
                    RunningResidentMaterialization::Retry(request)
                }
                Err(Failure::Badarg) => match task.interp.finish_ets_badarg(&request) {
                    Ok(()) => RunningResidentMaterialization::Installed,
                    Err(failure) => abort(task, request, failure),
                },
                Err(failure) => abort(task, request, failure),
            },
            Action::CommitClearObjects => match task.interp.commit_ets_clear_objects(&request) {
                Ok(()) => RunningResidentMaterialization::Installed,
                Err(Failure::Allocation | Failure::RootInventory | Failure::Retry) => {
                    RunningResidentMaterialization::Retry(request)
                }
                Err(failure) => abort(task, request, failure),
            },
            Action::CommitDeleteTable => {
                let atom_table = self.context.state.atom_table();
                let true_atom = match atom_table.intern("true") {
                    Ok(atom) => atom,
                    Err(_) => return RunningResidentMaterialization::Retry(request),
                };
                let result = match heap_scope.atom(&true_atom) {
                    Ok(result) => result,
                    Err(_) => return RunningResidentMaterialization::Retry(request),
                };
                match task.interp.commit_ets_delete_table(&request) {
                    Ok(()) => match task.interp.finish_ets_result(&request, result) {
                        Ok(()) => RunningResidentMaterialization::Installed,
                        Err(failure) => abort(task, request, failure),
                    },
                    Err(Failure::Allocation | Failure::RootInventory | Failure::Retry) => {
                        RunningResidentMaterialization::Retry(request)
                    }
                    Err(failure) => abort(task, request, failure),
                }
            }
            Action::BeginFold => match task.interp.begin_ets_fold(&request) {
                Ok(()) => RunningResidentMaterialization::Installed,
                Err(Failure::Allocation | Failure::RootInventory) => {
                    RunningResidentMaterialization::Retry(request)
                }
                Err(failure) => abort(task, request, failure),
            },
            Action::AdvanceCompiledMatchSpecRun => {
                let mut tail = match task.interp.ets_compiled_run_cursor(&request) {
                    Ok(cursor) => cursor,
                    Err(failure) => return abort(task, request, failure),
                };
                let mut head = heap_scope.nil();
                let cell = match heap_scope.project_list_cell_into(&mut tail, &mut head) {
                    Ok(cell) => cell,
                    Err(_) => return abort(task, request, Failure::Projection),
                };
                match task
                    .interp
                    .finish_ets_compiled_run_cell(&request, cell, tail, head)
                {
                    Ok(()) => RunningResidentMaterialization::Installed,
                    Err(failure) => abort(task, request, failure),
                }
            }
            Action::BuildCompiledMatchSpec => {
                let vm = self.context.state.identity_domain().clone();
                let identity = self.context.state.mint_magic_ref();
                match task
                    .interp
                    .prepare_ets_compiled_match_spec_result(&request, vm, identity)
                {
                    Ok(()) => RunningResidentMaterialization::Installed,
                    Err(Failure::Allocation | Failure::RootInventory) => {
                        RunningResidentMaterialization::Retry(request)
                    }
                    Err(failure) => abort(task, request, failure),
                }
            }
            Action::AdvanceMatchPatternCompile => {
                match task.interp.take_ets_match_source_build(&request) {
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
                            Ok((source, false)) => {
                                match task.interp.finish_ets_match_source_build(&request, source) {
                                    Ok(()) => RunningResidentMaterialization::Installed,
                                    Err(failure) => abort(task, request, failure),
                                }
                            }
                            Err(dreamvm_gc::OffVmRecoverableOwnedTermBuildFailure::Retry {
                                owned,
                                plan,
                            }) if owned.is_empty() => {
                                match task.interp.restore_ets_match_source_build(&request, plan) {
                                    Ok(()) => RunningResidentMaterialization::Retry(request),
                                    Err(failure) => abort(task, request, failure),
                                }
                            }
                            _ => abort(task, request, Failure::Projection),
                        };
                    }
                    Ok(None) => {}
                    Err(failure) => return abort(task, request, failure),
                }
                match task.interp.advance_ets_match_pattern_compile(&request) {
                    Ok(()) => RunningResidentMaterialization::Installed,
                    Err(Failure::Allocation | Failure::RootInventory) => {
                        RunningResidentMaterialization::Retry(request)
                    }
                    Err(failure) => abort(task, request, failure),
                }
            }
            Action::AdvanceSelectDelete => match task.interp.advance_ets_select_delete(&request) {
                Ok(()) => RunningResidentMaterialization::Installed,
                Err(Failure::Allocation | Failure::RootInventory | Failure::Retry) => {
                    RunningResidentMaterialization::Retry(request)
                }
                Err(failure) => abort(task, request, failure),
            },
            Action::AdvanceMatchCandidate => {
                match task.interp.advance_ets_match_candidate(&request) {
                    Ok(()) => RunningResidentMaterialization::Installed,
                    Err(Failure::Allocation | Failure::RootInventory) => {
                        RunningResidentMaterialization::Retry(request)
                    }
                    Err(failure) => abort(task, request, failure),
                }
            }
            Action::ExtractMatchBinding => {
                let source = match task.interp.ets_match_binding_source(&request) {
                    Ok(source) => source,
                    Err(failure) => return abort(task, request, failure),
                };
                let owned = if let Some(source) = source {
                    let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
                    let published =
                        self.with_running_root_scope(task, x_extent, y_extent, |lease, _scope| {
                            #[cfg(test)]
                            ets_binding_scope_tests::observe_publication();
                            source.publish_owned(lease)
                        });
                    match published {
                        Ok(Ok(owned)) => Some(owned),
                        Ok(Err(dreamvm_term::OwnedTermNodePublicationRejection::Storage)) => {
                            return RunningResidentMaterialization::Retry(request);
                        }
                        Ok(Err(dreamvm_term::OwnedTermNodePublicationRejection::Projection)) => {
                            return abort(task, request, Failure::Projection);
                        }
                        Err(_) => return RunningResidentMaterialization::Retry(request),
                    }
                } else {
                    None
                };
                match task.interp.finish_ets_match_binding(&request, owned) {
                    Ok(()) => RunningResidentMaterialization::Installed,
                    Err(Failure::Allocation | Failure::RootInventory) => {
                        RunningResidentMaterialization::Retry(request)
                    }
                    Err(failure) => abort(task, request, failure),
                }
            }
            Action::AdvanceMatchResultPlan => {
                match task.interp.advance_ets_match_result_plan(&request) {
                    Ok(()) => RunningResidentMaterialization::Installed,
                    Err(Failure::Allocation | Failure::RootInventory) => {
                        RunningResidentMaterialization::Retry(request)
                    }
                    Err(failure) => abort(task, request, failure),
                }
            }
            Action::AdvanceRawKeys => match task.interp.advance_ets_raw_keys(&request) {
                Ok(()) => RunningResidentMaterialization::Installed,
                Err(Failure::Allocation | Failure::RootInventory) => {
                    RunningResidentMaterialization::Retry(request)
                }
                Err(failure) => abort(task, request, failure),
            },
            Action::AdvanceFold => match task.interp.advance_ets_fold(&request) {
                Ok(_) => RunningResidentMaterialization::Installed,
                Err(Failure::Allocation | Failure::RootInventory) => {
                    RunningResidentMaterialization::Retry(request)
                }
                Err(failure) => abort(task, request, failure),
            },
            Action::ValidateDeleteObject => {
                let (object, index) = match task.interp.ets_delete_object_projection(&request) {
                    Ok(projection) => projection,
                    Err(failure) => return abort(task, request, failure),
                };
                task.interp.charge_reductions(1);
                let mut key = heap_scope.nil();
                let valid = match heap_scope.project_tuple_element_into(object, index, &mut key) {
                    Ok(valid) => valid,
                    Err(
                        dreamvm_term::RegionSetTermProjectionRejection::TupleIndexOutOfBounds {
                            ..
                        },
                    ) => false,
                    Err(_) => return abort(task, request, Failure::Projection),
                };
                match task
                    .interp
                    .finish_ets_delete_object_projection(&request, valid)
                {
                    Ok(()) => RunningResidentMaterialization::Installed,
                    Err(failure) => abort(task, request, failure),
                }
            }
            Action::ProjectInsertKey => {
                match task.interp.reserve_ets_insert_member(&request) {
                    Ok(()) => {}
                    Err(Failure::Allocation) => {
                        return RunningResidentMaterialization::Retry(request);
                    }
                    Err(failure) => return abort(task, request, failure),
                }
                let (source, index, list_tail) =
                    match task.interp.ets_insert_key_projection(&request) {
                        Ok(projection) => projection,
                        Err(failure) => return abort(task, request, failure),
                    };
                let mut object = source;
                let mut key = heap_scope.nil();
                let tuple = if list_tail {
                    Ok(false)
                } else {
                    heap_scope.project_tuple_element_into(source, index, &mut key)
                };
                let (projection, tail) = match tuple {
                    Ok(true) => (Some((object, key)), None),
                    Ok(false) => {
                        let mut cursor = source;
                        match heap_scope.project_list_cell_into(&mut cursor, &mut object) {
                            Ok(dreamvm_term::RegionSetResidentListCell::Cons) => {
                                match heap_scope.project_tuple_element_into(object, index, &mut key)
                                {
                                    Ok(true) => (Some((object, key)), Some(cursor)),
                                    Ok(false) => (None, Some(cursor)),
                                    Err(_) => return abort(task, request, Failure::Projection),
                                }
                            }
                            Ok(dreamvm_term::RegionSetResidentListCell::Nil) => (None, None),
                            Ok(dreamvm_term::RegionSetResidentListCell::Improper) => {
                                (None, Some(cursor))
                            }
                            Err(_) => return abort(task, request, Failure::Projection),
                        }
                    }
                    Err(_) => return abort(task, request, Failure::Projection),
                };
                match task
                    .interp
                    .finish_ets_insert_key_projection(&request, projection, tail)
                {
                    Ok(()) => RunningResidentMaterialization::Installed,
                    Err(failure) => abort(task, request, failure),
                }
            }
            Action::QualifyGiveAway => {
                let recipient = match task.interp.ets_give_away_recipient(&request) {
                    Ok(recipient) => recipient.clone(),
                    Err(failure) => return abort(task, request, failure),
                };
                let live = self.context.is_alive_observed(&recipient);
                match task.interp.qualify_ets_give_away_recipient(&request, live) {
                    Ok(()) => RunningResidentMaterialization::Installed,
                    Err(failure) => abort(task, request, failure),
                }
            }
            Action::CommitGiveAway => {
                let atom_table = self.context.state.atom_table();
                let true_atom = match atom_table.intern("true") {
                    Ok(atom) => atom,
                    Err(_) => return RunningResidentMaterialization::Retry(request),
                };
                let result = match heap_scope.atom(&true_atom) {
                    Ok(result) => result,
                    Err(_) => return RunningResidentMaterialization::Retry(request),
                };
                let recipient = match task.interp.ets_give_away_recipient(&request) {
                    Ok(recipient) => recipient.clone(),
                    Err(failure) => return abort(task, request, failure),
                };
                let publisher = self.ets_transfer_sender(&recipient).map(|sender| {
                    Arc::new(crate::run_loop::helpers::SelectedEtsTransferPublisher { sender })
                        as Arc<dyn dreamvm_ets::ResidentEtsOwnerTransferPublisher>
                });
                match task
                    .interp
                    .commit_ets_give_away(&request, result, publisher, |recipient| {
                        self.context.is_alive_observed(recipient)
                    }) {
                    Ok(()) => RunningResidentMaterialization::Installed,
                    Err(failure) => abort(task, request, failure),
                }
            }
            Action::CommitInsert => {
                let atom_table = self.context.state.atom_table();
                let true_atom = match atom_table.intern("true") {
                    Ok(atom) => atom,
                    Err(_) => return RunningResidentMaterialization::Retry(request),
                };
                let result = match heap_scope.atom(&true_atom) {
                    Ok(result) => result,
                    Err(_) => return RunningResidentMaterialization::Retry(request),
                };
                match task.interp.commit_ets_insert(&request) {
                    Ok(true) => match task.interp.finish_ets_result(&request, result) {
                        Ok(()) => RunningResidentMaterialization::Installed,
                        Err(failure) => abort(task, request, failure),
                    },
                    Ok(false) => RunningResidentMaterialization::Installed,
                    // A stale table publication restarts the original admitted
                    // insert at its interpreter-owned hash or ordered query.
                    // The completed commit attempt must release this scheduler
                    // action rather than retain it across that source transition.
                    Err(Failure::Retry) => RunningResidentMaterialization::Installed,
                    Err(Failure::Allocation | Failure::RootInventory) => {
                        RunningResidentMaterialization::Retry(request)
                    }
                    Err(failure) => abort(task, request, failure),
                }
            }
            Action::CommitDelete => {
                let atom_table = self.context.state.atom_table();
                let true_atom = match atom_table.intern("true") {
                    Ok(atom) => atom,
                    Err(_) => return RunningResidentMaterialization::Retry(request),
                };
                let result = match heap_scope.atom(&true_atom) {
                    Ok(result) => result,
                    Err(_) => return RunningResidentMaterialization::Retry(request),
                };
                match task.interp.commit_ets_delete(&request) {
                    Ok(true) => match task.interp.finish_ets_result(&request, result) {
                        Ok(()) => RunningResidentMaterialization::Installed,
                        Err(failure) => abort(task, request, failure),
                    },
                    Ok(false) => abort(task, request, Failure::Table),
                    // Stale publication consumes the mutation and restores
                    // the original interpreter query. Release this completed
                    // action so its next settlement can select that query.
                    Err(Failure::Retry) => RunningResidentMaterialization::Installed,
                    Err(Failure::Allocation | Failure::RootInventory) => {
                        RunningResidentMaterialization::Retry(request)
                    }
                    Err(failure) => abort(task, request, failure),
                }
            }
            Action::CommitTake => match task.interp.commit_ets_take(&request) {
                Ok(()) => RunningResidentMaterialization::Installed,
                // A stale consumed take restores its query and clears the old
                // result. Select the next action before attempting publication.
                Err(Failure::Retry) => RunningResidentMaterialization::Installed,
                Err(Failure::Allocation | Failure::RootInventory) => {
                    RunningResidentMaterialization::Retry(request)
                }
                Err(failure) => abort(task, request, failure),
            },
            Action::AdvanceInsertBatch => RunningResidentMaterialization::Installed,
            Action::AdvanceLookup => {
                #[cfg(all(test, feature = "beam"))]
                let before = task.interp.fcalls;
                let result = task.interp.advance_ets_lookup(&request);
                #[cfg(all(test, feature = "beam"))]
                ets_slot_rank_tests::observe(&task.interp.pid, before, task.interp.fcalls, &result);
                match result {
                    Ok(_) => RunningResidentMaterialization::Installed,
                    Err(Failure::Allocation | Failure::RootInventory) => {
                        RunningResidentMaterialization::Retry(request)
                    }
                    Err(failure) => abort(task, request, failure),
                }
            }
            Action::LookupMissing => {
                let result = heap_scope.nil();
                match task.interp.finish_ets_result(&request, result) {
                    Ok(()) => RunningResidentMaterialization::Installed,
                    Err(failure) => abort(task, request, failure),
                }
            }
            Action::LookupElementDefault(result) => {
                match task.interp.finish_ets_result(&request, result) {
                    Ok(()) => RunningResidentMaterialization::Installed,
                    Err(failure) => abort(task, request, failure),
                }
            }
            Action::Boolean(value) => {
                let atom_table = self.context.state.atom_table();
                let name = if value { "true" } else { "false" };
                let result_atom = match atom_table.intern(name) {
                    Ok(atom) => atom,
                    Err(_) => return abort(task, request, Failure::HeapInstall),
                };
                let result = match heap_scope.atom(&result_atom) {
                    Ok(result) => result,
                    Err(_) => return abort(task, request, Failure::HeapInstall),
                };
                match task.interp.finish_ets_result(&request, result) {
                    Ok(()) => RunningResidentMaterialization::Installed,
                    Err(failure) => abort(task, request, failure),
                }
            }
            action @ (Action::ImportCandidate | Action::ImportResult) => {
                let candidate = matches!(action, Action::ImportCandidate);
                let (owned, plan) = match task.interp.take_ets_import(&request, candidate) {
                    Ok(recipe) => recipe,
                    Err(Failure::Allocation | Failure::RootInventory) => {
                        return RunningResidentMaterialization::Retry(request);
                    }
                    Err(failure) => return abort(task, request, failure),
                };
                let mut owned = Some(owned);
                let mut plan = Some(plan);
                let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
                let root_plan = RootCountPlan::running(
                    self.process(),
                    &task.interp,
                    x_extent,
                    y_extent,
                    task.parked_apply_task(),
                );
                let atom_table = self.context.state.arc_atom_table();
                let attempt = self.with_running_root_inventory(
                    task,
                    x_extent,
                    y_extent,
                    root_plan,
                    |term_lease, inventory| {
                        let mut retained_zero_roots = None;
                        let installer = heap_scope.prepare_guarded_owned_term_term_build(
                            term_lease,
                            &mut owned,
                            &mut plan,
                            |atom: erly_symbols::Atom| atom_table.intern(atom.as_str()),
                            |admission| {
                                let inventory = inventory.admit(admission)?;
                                let (roots, zero_roots) =
                                    inventory.into_process_region_install_parts();
                                retained_zero_roots = Some(zero_roots);
                                Ok::<_, crate::root_inventory::RootInventoryAdmissionError>(roots)
                            },
                        );
                        let installer = match installer {
                            Ok(installer) => installer,
                            Err(
                                PreparationFailure::Inventory(_)
                                | PreparationFailure::RootScratchAllocationFailure | PreparationFailure::EncodeFenced,
                            ) => return Err(Failure::RootInventory),
                            Err(PreparationFailure::Build(rejection)) => {
                                let allocation = matches!(
                                    rejection,
                                    dreamvm_term::OwnedTermTermBuildPreparationRejection::OwnedTerm(
                                        dreamvm_term::OwnedTermImportBatchPreparationRejection::Storage,
                                    ) | dreamvm_term::OwnedTermTermBuildPreparationRejection::Plan(
                                        dreamvm_term::TermBuildPlanPreparationRejection::Allocation,
                                    )
                                );
                                return Err(if allocation {
                                    Failure::Allocation
                                } else {
                                    Failure::Projection
                                });
                            }
                            Err(PreparationFailure::TermDomain(_)) => return Err(Failure::HeapInstall),
                        };
                        let retained_zero_roots = retained_zero_roots
                            .expect("an ETS import admitted every running root");
                        let commit = installer.install_recoverable().map_err(|failure| {
                            let retryable = !failure.failure.retirement_incident
                                && matches!(
                                    failure.failure.rejection,
                                    dreamvm_term::RegionSetFragmentInstallRejection::AllocationFailure
                                );
                            owned = Some(failure.owned);
                            plan = Some(failure.plan);
                            if retryable {
                                Failure::Allocation
                            } else {
                                Failure::HeapInstall
                            }
                        })?;
                        let (built, _objects, _words, retirement_incident) = commit.into_parts();
                        drop(retained_zero_roots);
                        if retirement_incident {
                            return Err(Failure::HeapInstall);
                        }
                        Ok(built)
                    },
                );
                match attempt {
                    Ok(Ok(built)) => {
                        let mut result = heap_scope.nil();
                        let mut built = built;
                        let literal_area_admissions = built.take_literal_area_admission_custody();
                        built.publish_into(&mut result);
                        let finished = if candidate {
                            task.interp.finish_ets_candidate_import(&request, result)
                        } else {
                            task.interp.finish_ets_import_result(&request, result)
                        };
                        let outcome = match finished {
                            Ok(()) => RunningResidentMaterialization::Installed,
                            Err(failure) => abort(task, request, failure),
                        };
                        drop(literal_area_admissions);
                        outcome
                    }
                    Ok(Err(Failure::RootInventory | Failure::Allocation)) | Err(_) => {
                        let owned = owned.take().expect("an ETS retry retains its owned roles");
                        let plan = plan.take().expect("an ETS retry retains its build plan");
                        match task
                            .interp
                            .restore_ets_import(&request, candidate, owned, plan)
                        {
                            Ok(()) => RunningResidentMaterialization::Retry(request),
                            Err((owned, plan)) => {
                                drop((owned, plan));
                                abort(task, request, Failure::RootInventory)
                            }
                        }
                    }
                    Ok(Err(failure)) => abort(task, request, failure),
                }
            }
            Action::Ready | Action::Badarg | Action::SystemLimit => {
                RunningResidentMaterialization::Installed
            }
        }
    }

    // Same canonical prepared-plan installer as AllBuild; no alternate term authority.
    fn build_running_ets_all_term(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        plan: PreparedTermBuildPlan,
        pins: Vec<RegionSetPinnedTerm>,
    ) -> Result<dreamvm_gc::ProcessBuiltTerm, dreamvm_interp::ResidentEtsFailure> {
        use dreamvm_gc::ProcessRegionTermBuildPreparationFailure as BuildFailure;
        use dreamvm_interp::ResidentEtsFailure as Failure;
        let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
        let root_plan = RootCountPlan::running(
            self.process(),
            &task.interp,
            x_extent,
            y_extent,
            task.parked_apply_task(),
        );
        let atom_table = self.context.state.arc_atom_table();
        let attempt = self.with_running_root_inventory(
            task,
            x_extent,
            y_extent,
            root_plan,
            |term_lease, inventory| {
                let mut retained_zero_roots = None;
                let prepared = heap_scope.prepare_term_build_with_pins(
                    term_lease,
                    plan,
                    pins,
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
                    Err(BuildFailure::Inventory(_)) => {
                        return Err(Failure::RootInventory);
                    }
                    Err(
                        BuildFailure::RootScratchAllocationFailure | BuildFailure::EncodeFenced,
                    )
                    | Err(BuildFailure::Plan(
                        dreamvm_term::TermBuildPlanPreparationRejection::Allocation,
                    )) => return Err(Failure::Allocation),
                    Err(
                        BuildFailure::TermDomain(_) | BuildFailure::Pins(_) | BuildFailure::Plan(_),
                    ) => return Err(Failure::HeapInstall),
                };
                let retained_zero_roots = retained_zero_roots
                    .expect("an ETS all/0 cell build admitted every running root");
                let commit = prepared.build().map_err(|rejection| match rejection {
                    dreamvm_term::RegionSetTermBuildRejection::Allocation => Failure::Allocation,
                    _ => Failure::HeapInstall,
                })?;
                let (built, _objects, _words, retirement_incident) = commit.into_parts();
                drop(retained_zero_roots);
                if retirement_incident {
                    return Err(Failure::HeapInstall);
                }
                Ok(built)
            },
        );
        match attempt {
            Ok(result) => result,
            Err(_) => Err(Failure::RootInventory),
        }
    }

    pub(crate) fn build_running_resident_stateless_term(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        plan: PreparedTermBuildPlan,
        pins: Vec<RegionSetPinnedTerm>,
    ) -> Result<RunningResidentStatelessBuild, dreamvm_interp::ResidentStatelessBifFailure> {
        let built = self.install_running_stateless_term(task, heap_scope, plan, pins)?;
        // Only this original current-owner boundary can refresh the active
        // allocation cache. A stopped peer's build shares this thread but
        // must not replace the sender's occupancy. RegionSet growth here
        // preserves the process heap limit, stack and outstanding GC request.
        let (_, occupied) = heap_scope.young_allocation_pressure_base();
        dreamvm_term::refresh_young_alloc_occupancy(occupied);
        Ok(built)
    }

    fn install_running_stateless_term(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        plan: PreparedTermBuildPlan,
        pins: Vec<RegionSetPinnedTerm>,
    ) -> Result<RunningResidentStatelessBuild, dreamvm_interp::ResidentStatelessBifFailure> {
        use dreamvm_interp::ResidentStatelessBifFailure;

        let atom_table = self.context.state.atom_table();
        let lease = self.context.state.term_domain_lease();
        let pending = match heap_scope
            .try_term_tail_build(lease, plan, pins, |atom: erly_symbols::Atom| {
                atom_table.intern(atom.as_str())
            })
            .map_err(|failure| {
                if let Some(incident) = retire_selected_send_values(failure) {
                    crate::host_attachment::retire_panic_contained(incident);
                    report_running_resident_stateless_build_retirement(true, "term tail refusal");
                }
                ResidentStatelessBifFailure::TerminalInstall
            })? {
            dreamvm_gc::ProcessRegionTermTailBuildAttempt::Appended(built) => {
                return Ok(RunningResidentStatelessBuild {
                    built,
                    retirement_incident: false,
                });
            }
            dreamvm_gc::ProcessRegionTermTailBuildAttempt::NeedsInventory(pending) => pending,
        };
        self.install_running_prepared_stateless_term(task, heap_scope, pending)
    }

    /// Consume the exact inline tail miss under the original complete-root fallback.
    pub(crate) fn build_running_prepared_stateless_term(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        pending: dreamvm_gc::PreparedProcessRegionTermTailBuild,
    ) -> Result<RunningResidentStatelessBuild, dreamvm_interp::ResidentStatelessBifFailure> {
        let built = self.install_running_prepared_stateless_term(task, heap_scope, pending)?;
        let (_, occupied) = heap_scope.young_allocation_pressure_base();
        dreamvm_term::refresh_young_alloc_occupancy(occupied);
        Ok(built)
    }

    fn install_running_prepared_stateless_term(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        pending: dreamvm_gc::PreparedProcessRegionTermTailBuild,
    ) -> Result<RunningResidentStatelessBuild, dreamvm_interp::ResidentStatelessBifFailure> {
        use dreamvm_gc::ProcessRegionTermBuildPreparationFailure as PreparationFailure;
        use dreamvm_interp::ResidentStatelessBifFailure;
        let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
        let root_plan = RootCountPlan::running(
            self.process(),
            &task.interp,
            x_extent,
            y_extent,
            task.parked_apply_task(),
        );
        let mut pending = Some(pending);
        let outcome = self
            .with_running_root_inventory(
                task,
                x_extent,
                y_extent,
                root_plan,
                |term_lease, inventory| {
                    let mut retained_zero_roots = None;
                    let prepared = heap_scope.prepare_term_tail_build_with_inventory(
                        term_lease,
                        pending
                            .take()
                            .expect("one tail miss retains its original prepared receipt"),
                        |admission| {
                            let inventory = inventory.admit(admission)?;
                            let (roots, zero_roots) = inventory.into_process_region_install_parts();
                            retained_zero_roots = Some(zero_roots);
                            Ok::<_, crate::root_inventory::RootInventoryAdmissionError>(roots)
                        },
                    );
                    let prepared = match prepared {
                        Ok(prepared) => prepared,
                        Err(failure) => {
                            let inventory_refused = matches!(
                                &failure.1,
                                dreamvm_gc::ProcessRegionTermTailInventoryFailure::Preparation(
                                    PreparationFailure::Inventory(_)
                                )
                            );
                            if let Some(incident) = retire_selected_send_values(failure) {
                                crate::host_attachment::retire_panic_contained(incident);
                                report_running_resident_stateless_build_retirement(
                                    true,
                                    "term tail inventory refusal",
                                );
                            }
                            return Err(if inventory_refused {
                                ResidentStatelessBifFailure::RootInventory
                            } else {
                                ResidentStatelessBifFailure::TerminalInstall
                            });
                        }
                    };
                    let retained_zero_roots = retained_zero_roots
                        .expect("a stateless BIF term build admitted its complete inventory");
                    let commit = prepared
                        .build()
                        .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                    let (built, _objects, _words, retirement_incident) = commit.into_parts();
                    drop(retained_zero_roots);
                    Ok::<_, ResidentStatelessBifFailure>(RunningResidentStatelessBuild {
                        built,
                        retirement_incident,
                    })
                },
            )
            .map_err(|_| ResidentStatelessBifFailure::RootInventory);
        // The outer inventory may refuse before invoking its callback.
        if let Some(pending) = pending
            && let Some(incident) = retire_selected_send_values(pending)
        {
            crate::host_attachment::retire_panic_contained(incident);
            report_running_resident_stateless_build_retirement(
                true,
                "term tail outer inventory refusal",
            );
        }
        outcome?
    }

    /// Build one callback-complete zero-pin terminal without losing its plan
    /// when the complete execution-root inventory requests a retry.
    pub(crate) fn build_running_resident_once_rootless_term(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        plan: PreparedTermBuildPlan,
    ) -> RunningResidentOnceBuild {
        use dreamvm_gc::ProcessRegionRootlessTermBuildPreparationFailure as PreparationFailure;
        use dreamvm_interp::ResidentStatelessBifFailure;

        let atom_table = self.context.state.arc_atom_table();
        let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
        let root_plan = RootCountPlan::running(
            self.process(),
            &task.interp,
            x_extent,
            y_extent,
            task.parked_apply_task(),
        );
        let mut retained_plan = Some(plan);
        let attempt = self.with_running_root_inventory(
            task,
            x_extent,
            y_extent,
            root_plan,
            |term_lease, inventory| {
                let plan = retained_plan
                    .take()
                    .expect("one once-only build attempt owns its portable plan");
                let mut retained_zero_roots = None;
                let prepared = heap_scope.prepare_rootless_term_build_recovering_inventory(
                    term_lease,
                    plan,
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
                    Err(PreparationFailure::Inventory { plan, .. }) => {
                        return RunningResidentOnceBuild::Retry(plan);
                    }
                    Err(
                        PreparationFailure::TermDomain(_)
                        | PreparationFailure::Plan(_)
                        | PreparationFailure::Roots(_),
                    ) => {
                        return RunningResidentOnceBuild::Fatal(
                            ResidentStatelessBifFailure::TerminalInstall,
                        );
                    }
                };
                let retained_zero_roots =
                    retained_zero_roots.expect("a once-only build admitted its complete inventory");
                let commit = match prepared.build() {
                    Ok(commit) => commit,
                    Err(_) => {
                        return RunningResidentOnceBuild::Fatal(
                            ResidentStatelessBifFailure::TerminalInstall,
                        );
                    }
                };
                let (built, _objects, _words, retirement_incident) = commit.into_parts();
                drop(retained_zero_roots);
                RunningResidentOnceBuild::Built {
                    built,
                    retirement_incident,
                }
            },
        );
        match attempt {
            Ok(outcome) => outcome,
            Err(_) => RunningResidentOnceBuild::Retry(
                retained_plan.expect("inventory refusal preserves the once-only plan"),
            ),
        }
    }

    /// Materialize, invoke, and settle one selected stateless BIF while its
    /// process remains withdrawn from the scheduler store.
    pub(crate) fn install_running_resident_stateless_bif(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        environment: &crate::Environment,
        table: &dreamvm_bif_erlang::BifTable,
        request: dreamvm_interp::ResidentStatelessBifRequest,
    ) -> RunningResidentMaterialization<
        dreamvm_interp::ResidentStatelessBifRequest,
        dreamvm_interp::ResidentStatelessBifFailure,
    > {
        self.install_running_resident_stateless_bif_with_invocation(
            task,
            heap_scope,
            environment,
            table,
            request,
            None,
        )
    }

    /// Settle either an original fresh callback outcome or the ordinary request.
    /// Canonical build refusal retains the existing request retry policy.
    #[allow(
        clippy::too_many_arguments,
        reason = "the optional already-invoked outcome joins the existing exact materialization transaction"
    )]
    pub(crate) fn install_running_resident_stateless_bif_with_invocation(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        environment: &crate::Environment,
        table: &dreamvm_bif_erlang::BifTable,
        request: dreamvm_interp::ResidentStatelessBifRequest,
        mut inline_invocation: Option<dreamvm_interp::ResidentStatelessBifInvocation>,
    ) -> RunningResidentMaterialization<
        dreamvm_interp::ResidentStatelessBifRequest,
        dreamvm_interp::ResidentStatelessBifFailure,
    > {
        use dreamvm_error::{RESIDENT_EXCEPTION_TERM_CAPACITY, ResidentExceptionInstallMetadata};
        use dreamvm_gc::ProcessRegionModuleLiteralBatchInstallPreparationFailure as LiteralPreparationFailure;
        use dreamvm_interp::{
            ResidentStatelessBifFailure, ResidentStatelessBifInvocation,
            ResidentStatelessBifOnceTerminal, ResidentStatelessBifStagedTerminal,
        };

        if matches!(
            request.target(),
            dreamvm_interp::ResidentBifTarget::InlineProcessBif(_)
        ) {
            let target = match task.interp.prepare_resident_stateless_bif(&request) {
                Ok(target) => target,
                Err(failure) => return RunningResidentMaterialization::Fatal(failure),
            };
            while match task.interp.remote_flag_source_pending(target) {
                Ok(pending) => pending,
                Err(failure) => return RunningResidentMaterialization::Fatal(failure),
            } {
                let installed = match task.interp.remote_flag_detach_installed(target) {
                    Ok(installed) => installed,
                    Err(failure) => return RunningResidentMaterialization::Fatal(failure),
                };
                use crate::root_inventory::{
                    ResidentCallSourceDetachPurpose,
                    RunningResidentCallSourceDetachFailure as Failure,
                    RunningResidentCallSourceDetachOutcome as Outcome,
                };
                let (x, y) = task.interp.suspended_execution_root_extents();
                let plan = RootCountPlan::running(
                    self.process(),
                    &task.interp,
                    x,
                    y,
                    task.parked_apply_task(),
                );
                let progress =
                    self.with_running_root_inventory(task, x, y, plan, |lease, inventory| {
                        inventory.advance_resident_call_source_detach(
                            heap_scope,
                            lease,
                            target,
                            ResidentCallSourceDetachPurpose::RemoteFlag,
                        )
                    });
                match progress {
                    Ok(Ok(Outcome::SourcesReady)) => {
                        break;
                    }
                    Ok(Ok(Outcome::Retry)) if !installed => continue,
                    Ok(Ok(Outcome::Retry)) => {
                        return RunningResidentMaterialization::Retry(request);
                    }
                    Ok(Err(Failure::Request(failure))) => {
                        return RunningResidentMaterialization::Fatal(failure);
                    }
                    Ok(Err(Failure::Source { retry_safe, .. })) => {
                        if retry_safe {
                            return RunningResidentMaterialization::Retry(request);
                        } else {
                            return RunningResidentMaterialization::Fatal(
                                ResidentStatelessBifFailure::Dispatch,
                            );
                        }
                    }
                    Err(_) => return RunningResidentMaterialization::Retry(request),
                }
            }
        }

        if request.target() == dreamvm_interp::ResidentBifTarget::CodeAtomicLoad {
            let target = match task.interp.prepare_resident_stateless_bif(&request) {
                Ok(target) => target,
                Err(failure) => return RunningResidentMaterialization::Fatal(failure),
            };
            match task
                .interp
                .advance_code_atomic_load_input(target, heap_scope)
            {
                Ok(false) => return RunningResidentMaterialization::Retry(request),
                Err(ResidentStatelessBifFailure::HolderAllocation) => {
                    return RunningResidentMaterialization::Retry(request);
                }
                Err(failure) => return RunningResidentMaterialization::Fatal(failure),
                Ok(true) => {}
            }
            let ready = match task.interp.code_atomic_load_source_ready(target) {
                Ok(ready) => ready,
                Err(failure) => return RunningResidentMaterialization::Fatal(failure),
            };
            if !ready {
                use crate::root_inventory::{
                    ResidentCallSourceDetachPurpose,
                    RunningResidentCallSourceDetachFailure as Failure,
                    RunningResidentCallSourceDetachOutcome as Outcome,
                };
                let (x, y) = task.interp.suspended_execution_root_extents();
                let plan = RootCountPlan::running(
                    self.process(),
                    &task.interp,
                    x,
                    y,
                    task.parked_apply_task(),
                );
                let progress =
                    self.with_running_root_inventory(task, x, y, plan, |lease, inventory| {
                        inventory.advance_resident_call_source_detach(
                            heap_scope,
                            lease,
                            target,
                            ResidentCallSourceDetachPurpose::CodeAtomicLoad,
                        )
                    });
                return match progress {
                    Ok(Ok(Outcome::Retry | Outcome::SourcesReady)) => {
                        RunningResidentMaterialization::Retry(request)
                    }
                    Ok(Err(Failure::Request(failure))) => {
                        RunningResidentMaterialization::Fatal(failure)
                    }
                    Ok(Err(Failure::Source { retry_safe, .. })) => {
                        if retry_safe {
                            RunningResidentMaterialization::Retry(request)
                        } else {
                            RunningResidentMaterialization::Fatal(
                                ResidentStatelessBifFailure::Dispatch,
                            )
                        }
                    }
                    Err(_) => RunningResidentMaterialization::Retry(request),
                };
            }
            match task.interp.prepare_code_atomic_load_completion(target) {
                Ok(Some(future)) => {
                    return match task
                        .interp
                        .finish_resident_stateless_bif_trap(target, future)
                    {
                        Ok(()) => RunningResidentMaterialization::Installed,
                        Err(failure) => RunningResidentMaterialization::Fatal(failure),
                    };
                }
                Err(ResidentStatelessBifFailure::HolderAllocation) => {
                    return RunningResidentMaterialization::Retry(request);
                }
                Err(failure) => return RunningResidentMaterialization::Fatal(failure),
                Ok(None) => {}
            }
            let (sources, recipe) = match task.interp.take_code_atomic_load_error_build(target) {
                Ok(Some(recipe)) => recipe,
                Ok(None) => {
                    return RunningResidentMaterialization::Fatal(
                        ResidentStatelessBifFailure::StaleRequest,
                    );
                }
                Err(failure) => return RunningResidentMaterialization::Fatal(failure),
            };
            let mut sources = Some(sources);
            let mut recipe = Some(recipe);
            let built = match self.build_running_retained_owned_plan(
                task,
                heap_scope,
                &mut sources,
                &mut recipe,
            ) {
                Ok(built) => built,
                Err(failure) => {
                    if let (Some(sources), Some(recipe)) = (sources, recipe)
                        && let Err(failure) = task
                            .interp
                            .restore_code_atomic_load_error_build(target, (sources, recipe))
                    {
                        return RunningResidentMaterialization::Fatal(failure);
                    }
                    return if matches!(
                        failure,
                        ResidentStatelessBifFailure::HolderAllocation
                            | ResidentStatelessBifFailure::RootInventory
                    ) {
                        RunningResidentMaterialization::Retry(request)
                    } else {
                        RunningResidentMaterialization::Fatal(failure)
                    };
                }
            };
            let nil = heap_scope.nil();
            let mut roles = [nil; 2];
            let settled = heap_scope
                .unpack_built_tuple_into_slice(built.built, &mut roles)
                .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)
                .and_then(|_literal_area_admissions| {
                    let mut installed = [nil; RESIDENT_EXCEPTION_TERM_CAPACITY];
                    installed[..2].copy_from_slice(&roles);
                    let exception =
                        ResidentExceptionInstallMetadata::function_clause_with_prebuilt_frame()
                            .finish_installed(installed, nil);
                    task.interp
                        .finish_resident_stateless_bif_exception(target, exception)
                });
            report_running_resident_stateless_build_retirement(
                built.retirement_incident,
                "atomic-load-exception",
            );
            return match settled {
                Ok(()) => RunningResidentMaterialization::Installed,
                Err(failure) => RunningResidentMaterialization::Fatal(failure),
            };
        }

        if matches!(
            request.target(),
            dreamvm_interp::ResidentBifTarget::InitConfigFd { .. }
        ) {
            let target = match task.interp.prepare_resident_stateless_bif(&request) {
                Ok(target) => target,
                Err(failure) => return RunningResidentMaterialization::Fatal(failure),
            };
            let status = match task.interp.init_config_fd_status(target) {
                Ok(status) => status,
                Err(failure) => return RunningResidentMaterialization::Fatal(failure),
            };
            if matches!(status, dreamvm_interp::InitConfigFdStatus::Snapshot) {
                return match task
                    .interp
                    .capture_init_config_fd_snapshot(target, self.context.state.identity_domain())
                {
                    Ok(()) => RunningResidentMaterialization::Retry(request),
                    Err(ResidentStatelessBifFailure::HolderAllocation) => {
                        match task.interp.init_config_fd_system_limit(target) {
                            Ok(()) => RunningResidentMaterialization::Retry(request),
                            Err(failure) => RunningResidentMaterialization::Fatal(failure),
                        }
                    }
                    Err(failure) => RunningResidentMaterialization::Fatal(failure),
                };
            }
            if matches!(status, dreamvm_interp::InitConfigFdStatus::Map) {
                let map_request = match task.interp.prepare_init_config_fd_map(target) {
                    Ok(request) => request,
                    Err(dreamvm_interp::MapUpdateSettlementFailure::Allocation) => {
                        return match task.interp.init_config_fd_system_limit(target) {
                            Ok(()) => RunningResidentMaterialization::Retry(request),
                            Err(failure) => RunningResidentMaterialization::Fatal(failure),
                        };
                    }
                    Err(_) => {
                        return RunningResidentMaterialization::Fatal(
                            ResidentStatelessBifFailure::Dispatch,
                        );
                    }
                };
                let source = match task.interp.take_init_config_fd_map_source(target) {
                    Ok(source) => source,
                    Err(failure) => return RunningResidentMaterialization::Fatal(failure),
                };
                if let Some((values, recipe)) = source {
                    let mut owned = Some(values);
                    let mut plan = Some(recipe);
                    match self
                        .build_running_retained_owned_plan(task, heap_scope, &mut owned, &mut plan)
                    {
                        Ok(build) => {
                            report_running_resident_stateless_build_retirement(
                                build.retirement_incident,
                                "configuration map source",
                            );
                            if let Err(failure) = task.interp.install_init_config_fd_map_source(
                                target,
                                heap_scope,
                                build.built,
                            ) {
                                return RunningResidentMaterialization::Fatal(failure);
                            }
                        }
                        Err(ResidentStatelessBifFailure::HolderAllocation) => {
                            let restored = task.interp.restore_init_config_fd_map_source(
                                target,
                                owned
                                    .take()
                                    .expect("configuration map refusal retains roles"),
                                plan.take().expect("configuration map refusal retains plan"),
                            );
                            return match restored
                                .and_then(|()| task.interp.init_config_fd_system_limit(target))
                            {
                                Ok(()) => RunningResidentMaterialization::Retry(request),
                                Err(failure) => RunningResidentMaterialization::Fatal(failure),
                            };
                        }
                        Err(failure) => return RunningResidentMaterialization::Fatal(failure),
                    }
                }
                return match self.settle_running_map_update(task, heap_scope, map_request) {
                    RunningMapUpdateSettlement::Continue
                    | RunningMapUpdateSettlement::Completed
                    | RunningMapUpdateSettlement::Retry {
                        allocation_retry: false,
                    } => RunningResidentMaterialization::Retry(request),
                    RunningMapUpdateSettlement::Retry {
                        allocation_retry: true,
                    }
                    | RunningMapUpdateSettlement::Fatal(
                        dreamvm_interp::MapUpdateSettlementFailure::Allocation,
                    ) => match task.interp.init_config_fd_system_limit(target) {
                        Ok(()) => RunningResidentMaterialization::Retry(request),
                        Err(failure) => RunningResidentMaterialization::Fatal(failure),
                    },
                    _ => {
                        RunningResidentMaterialization::Fatal(ResidentStatelessBifFailure::Dispatch)
                    }
                };
            }
            if matches!(status, dreamvm_interp::InitConfigFdStatus::Publish) {
                let source = match task.interp.init_config_fd_return_source(target) {
                    Ok(source) => source,
                    Err(failure) => return RunningResidentMaterialization::Fatal(failure),
                };
                let plan = PreparedTermBuildPlan::build(1, |builder, roots| {
                    let value = builder.existing(
                        roots
                            .first()
                            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                    )?;
                    builder.select_result(value)
                });
                let mut values = Vec::new();
                let plan = match plan {
                    Ok(plan) if values.try_reserve_exact(1).is_ok() => plan,
                    Ok(_)
                    | Err(
                        RegionSetTermBuildRejection::Allocation
                        | RegionSetTermBuildRejection::Capacity,
                    ) => {
                        return match task.interp.init_config_fd_system_limit(target) {
                            Ok(()) => RunningResidentMaterialization::Retry(request),
                            Err(failure) => RunningResidentMaterialization::Fatal(failure),
                        };
                    }
                    Err(_) => {
                        return RunningResidentMaterialization::Fatal(
                            ResidentStatelessBifFailure::TerminalInstall,
                        );
                    }
                };
                values.push(source);
                let mut owned = Some(values);
                let mut plan = Some(plan);
                let built = match self
                    .build_running_retained_owned_plan(task, heap_scope, &mut owned, &mut plan)
                {
                    Ok(built) => built,
                    Err(ResidentStatelessBifFailure::HolderAllocation) => {
                        return match task.interp.init_config_fd_system_limit(target) {
                            Ok(()) => RunningResidentMaterialization::Retry(request),
                            Err(failure) => RunningResidentMaterialization::Fatal(failure),
                        };
                    }
                    Err(failure) => return RunningResidentMaterialization::Fatal(failure),
                };
                report_running_resident_stateless_build_retirement(
                    built.retirement_incident,
                    "configuration terminal",
                );
                return match task.interp.publish_init_config_fd(target, built.built) {
                    Ok((true, retired)) => {
                        report_running_resident_stateless_build_retirement(
                            retired,
                            "configuration cache replacement",
                        );
                        RunningResidentMaterialization::Installed
                    }
                    Ok((false, _)) => RunningResidentMaterialization::Retry(request),
                    Err(ResidentStatelessBifFailure::HolderAllocation) => {
                        match task.interp.init_config_fd_system_limit(target) {
                            Ok(()) => RunningResidentMaterialization::Retry(request),
                            Err(failure) => RunningResidentMaterialization::Fatal(failure),
                        }
                    }
                    Err(failure) => RunningResidentMaterialization::Fatal(failure),
                };
            }
            if matches!(status, dreamvm_interp::InitConfigFdStatus::Source) {
                use dreamvm_interp::InitConfigFdSourceAction as Action;
                let action = match task.interp.advance_init_config_fd_source(target) {
                    Ok(action) => action,
                    Err(ResidentStatelessBifFailure::HolderAllocation) => {
                        return match task.interp.init_config_fd_system_limit(target) {
                            Ok(()) => RunningResidentMaterialization::Retry(request),
                            Err(failure) => RunningResidentMaterialization::Fatal(failure),
                        };
                    }
                    Err(failure) => return RunningResidentMaterialization::Fatal(failure),
                };
                let result = match action {
                    Action::Service { work_charged } => {
                        task.interp.charge_init_config_fd_work(work_charged);
                        Ok(())
                    }
                    Action::Ready => Ok(()),
                    Action::Artifact { plan, work_charged } => {
                        use dreamvm_gc::{
                            OffVmOwnedTermBuildFailure as Build,
                            ProcessRegionTermBuildPreparationFailure as Preparation,
                        };
                        task.interp.charge_init_config_fd_work(work_charged);
                        let atoms = self.context.state.arc_atom_table();
                        match dreamvm_gc::ProcessHeap::build_off_vm_owned_plan(
                            self.context.state.term_domain_lease(),
                            plan,
                            |atom: erly_symbols::Atom| atoms.intern(atom.as_str()),
                        ) {
                            Ok((value, retired)) => {
                                report_running_resident_stateless_build_retirement(
                                    retired,
                                    "configuration launch value",
                                );
                                task.interp.complete_init_config_fd_artifact(target, value)
                            }
                            Err(
                                Build::Owner(
                                    dreamvm_term::RegionSetOwnerBuildRejection::AllocationFailure,
                                )
                                | Build::Preparation(Preparation::Plan(
                                    dreamvm_term::TermBuildPlanPreparationRejection::Allocation,
                                ))
                                | Build::Preparation(Preparation::RootScratchAllocationFailure)
                                | Build::Build(
                                    dreamvm_term::RegionSetTermBuildRejection::Allocation
                                    | dreamvm_term::RegionSetTermBuildRejection::Capacity,
                                ),
                            ) => task
                                .interp
                                .retry_init_config_fd_artifact(target)
                                .and_then(|()| task.interp.init_config_fd_system_limit(target)),
                            Err(_) => Err(ResidentStatelessBifFailure::TerminalInstall),
                        }
                    }
                    Action::LaunchMap {
                        plan,
                        values,
                        work_charged,
                    } => {
                        task.interp.charge_init_config_fd_work(work_charged);
                        let mut owned = Some(values);
                        let mut recipe = Some(plan);
                        match self.build_config_fd_launch_map(task, &mut owned, &mut recipe) {
                            Ok((map, retired)) => {
                                report_running_resident_stateless_build_retirement(
                                    retired,
                                    "configuration launch map",
                                );
                                task.interp.complete_init_config_fd_launch_map(target, map)
                            }
                            Err(ResidentStatelessBifFailure::HolderAllocation) => task
                                .interp
                                .restore_init_config_fd_launch_map(
                                    target,
                                    recipe
                                        .take()
                                        .expect("precommit refusal retains configuration map plan"),
                                    owned.take().expect(
                                        "precommit refusal retains configuration map roles",
                                    ),
                                )
                                .and_then(|()| task.interp.init_config_fd_system_limit(target)),
                            Err(failure) => Err(failure),
                        }
                    }
                };
                return match result {
                    Ok(()) => RunningResidentMaterialization::Retry(request),
                    Err(failure) => RunningResidentMaterialization::Fatal(failure),
                };
            }
            if matches!(status, dreamvm_interp::InitConfigFdStatus::Lookup) {
                let progress = task
                    .interp
                    .advance_init_config_fd_lookup(target, self.context.state.term_domain_lease());
                return match progress {
                    Ok((_ready, work)) => {
                        task.interp.charge_init_config_fd_work(work);
                        RunningResidentMaterialization::Retry(request)
                    }
                    Err((failure, work)) => {
                        task.interp.charge_init_config_fd_work(work);
                        if matches!(failure, ResidentStatelessBifFailure::HolderAllocation) {
                            match task.interp.init_config_fd_system_limit(target) {
                                Ok(()) => RunningResidentMaterialization::Retry(request),
                                Err(failure) => RunningResidentMaterialization::Fatal(failure),
                            }
                        } else {
                            RunningResidentMaterialization::Fatal(failure)
                        }
                    }
                };
            }
            if matches!(
                status,
                dreamvm_interp::InitConfigFdStatus::Detach
                    | dreamvm_interp::InitConfigFdStatus::UpdatedMapDetach
            ) {
                use crate::root_inventory::{
                    RunningResidentCallSourceDetachFailure as Failure,
                    RunningResidentCallSourceDetachOutcome as Outcome,
                };
                let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
                let plan = RootCountPlan::running(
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
                    plan,
                    |lease, inventory| {
                        inventory.advance_resident_call_source_detach(
                            heap_scope,
                            lease,
                            target,
                            crate::root_inventory::ResidentCallSourceDetachPurpose::ConfigFd {
                                updated_map: matches!(
                                    status,
                                    dreamvm_interp::InitConfigFdStatus::UpdatedMapDetach
                                ),
                            },
                        )
                    },
                );
                return match progress {
                    Ok(Ok(Outcome::Retry | Outcome::SourcesReady)) => {
                        RunningResidentMaterialization::Retry(request)
                    }
                    Ok(Err(Failure::Request(failure))) => {
                        RunningResidentMaterialization::Fatal(failure)
                    }
                    Ok(Err(Failure::Source {
                        failure,
                        retry_safe,
                    })) => {
                        let _ = failure;
                        if retry_safe {
                            match task.interp.init_config_fd_system_limit(target) {
                                Ok(()) => RunningResidentMaterialization::Retry(request),
                                Err(failure) => RunningResidentMaterialization::Fatal(failure),
                            }
                        } else {
                            RunningResidentMaterialization::Fatal(
                                ResidentStatelessBifFailure::Dispatch,
                            )
                        }
                    }
                    Err(_) => RunningResidentMaterialization::Retry(request),
                };
            }
        }

        let init_fetch_loaded = match task.interp.resident_init_fetch_loaded(&request) {
            Ok(value) => value,
            Err(failure) => return RunningResidentMaterialization::Fatal(failure),
        };
        let process_dictionary = matches!(
            request.target(),
            dreamvm_interp::ResidentBifTarget::ProcessDictionary { .. }
        );
        let mut once_only_resource_bif = match request.target() {
            dreamvm_interp::ResidentBifTarget::Stateless(bif) => {
                table.selected_once_only_resource_bif(bif)
            }
            _ => false,
        };
        let once_only_map_size_badmap = match request.target() {
            dreamvm_interp::ResidentBifTarget::Stateless(bif) => {
                table.entry_view(bif).is_some_and(|entry| {
                    entry.module == "erlang" && entry.function == "map_size" && entry.arity == 1
                })
            }
            _ => false,
        };
        let raise_3_bif = match request.target() {
            dreamvm_interp::ResidentBifTarget::Stateless(bif) => table
                .entry_view(bif)
                .filter(|entry| {
                    entry.module == "erlang" && entry.function == "raise" && entry.arity == 3
                })
                .map(|_| bif),
            _ => None,
        };
        let mut region_published = false;
        let mut once_terminal_retry = false;
        let mut map_size_badmap_once_terminal = false;
        let transaction = (|| {
            let target = task
                .interp
                .prepare_resident_stateless_bif(&request)
                .map_err(|failure| {
                    if once_only_map_size_badmap {
                        tracing::error!(
                            target: "dreamvm_sched::selected_bif",
                            ?failure,
                            guard = request.has_failure_branch(),
                            stage = "prepare",
                            "selected map_size terminal failed",
                        );
                    }
                    failure
                })?;
            if !task
                .interp
                .prepare_resident_init_notification_answer(&request)?
            {
                use crate::root_inventory::{
                    RunningResidentInitNotificationDetachFailure as Failure,
                    RunningResidentInitNotificationDetachOutcome as Outcome,
                };
                let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
                let plan = RootCountPlan::running(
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
                    plan,
                    |lease, inventory| {
                        inventory
                            .advance_resident_init_notification_detach(heap_scope, lease, &request)
                    },
                );
                match progress {
                    Ok(Ok(Outcome::Retry | Outcome::SourcesReady)) => {
                        return Err(ResidentStatelessBifFailure::RootInventory);
                    }
                    Ok(Err(Failure::Request(failure))) => return Err(failure),
                    Ok(Err(Failure::Source {
                        failure,
                        retry_safe,
                    })) => {
                        let _ = failure;
                        return Err(if retry_safe {
                            ResidentStatelessBifFailure::RootInventory
                        } else {
                            ResidentStatelessBifFailure::TerminalInstall
                        });
                    }
                    Err(_) => return Err(ResidentStatelessBifFailure::RootInventory),
                }
            }
            let literal_slots = request.literal_slots();
            if !literal_slots.is_empty()
                && !task.interp.resident_stateless_bif_literals_ready(target)?
            {
                // Operand binding, like Move, adds no BEAM operation. The
                // original BIF body and any actual GC retain their own charges.
                let term_lease = self.context.state.term_domain_lease();
                let reused = heap_scope
                    .try_reuse_activated_module_literals(
                        term_lease,
                        literal_slots.len(),
                        |index| request.literal_selection(index),
                        |_| {},
                    )
                    .map_err(|failure| match failure.rejection {
                        dreamvm_term::RegionSetFragmentInstallRejection::AllocationFailure
                        | dreamvm_term::RegionSetFragmentInstallRejection::TermDomain(
                            dreamvm_term::TermDomainClockRejection::Closing,
                        ) => {
                            // Shutdown seals new publication before every sibling
                            // reaches its restored terminal boundary. Preserve the
                            // exact request for that boundary instead of treating
                            // this prepublication refusal as malformed literals.
                            ResidentStatelessBifFailure::RootInventory
                        }
                        _ => ResidentStatelessBifFailure::LiteralInstall,
                    })?;
                let built = if let Some(built) = reused {
                    built
                } else {
                    let literals =
                        request
                            .prepare_literal_batch(term_lease)
                            .map_err(|rejection| {
                                match rejection {
                        dreamvm_term::ModuleLiteralValueBatchPreparationRejection::Storage => {
                            ResidentStatelessBifFailure::RootInventory
                        }
                        _ => ResidentStatelessBifFailure::LiteralInstall,
                    }
                            })?;
                    let direct = heap_scope.try_install_direct_module_literal_batch(
                        term_lease,
                        literals,
                        |_| {},
                    );
                    match direct {
                        Ok(Ok(built)) => built,
                        Ok(Err(literals)) => {
                            let (x_extent, y_extent) =
                                task.interp.suspended_execution_root_extents();
                            let root_plan = RootCountPlan::running(
                                self.process(),
                                &task.interp,
                                x_extent,
                                y_extent,
                                task.parked_apply_task(),
                            );
                            self.with_running_root_inventory(
                                task,
                                x_extent,
                                y_extent,
                                root_plan,
                                |term_lease, inventory| {
                                    let mut retained_zero_roots = None;
                                    let prepared = heap_scope
                                        .prepare_same_vm_module_literal_batch_install(
                                            term_lease,
                                            literals,
                                            |admission| {
                                                let inventory = inventory.admit(admission)?;
                                                let (roots, zero_roots) =
                                                    inventory.into_process_region_install_parts();
                                                retained_zero_roots = Some(zero_roots);
                                                Ok::<
                                                _,
                                                crate::root_inventory::RootInventoryAdmissionError,
                                            >(roots)
                                            },
                                        );
                                    let prepared = match prepared {
                                        Ok(prepared) => prepared,
                                        Err(LiteralPreparationFailure::Inventory(_)) => {
                                            return Err(ResidentStatelessBifFailure::RootInventory);
                                        }
                                        Err(
                                            LiteralPreparationFailure::RootScratchAllocationFailure
                                            | LiteralPreparationFailure::TermDomain(
                                                dreamvm_term::TermDomainClockRejection::Closing,
                                            ),
                                        ) => {
                                            return Err(ResidentStatelessBifFailure::RootInventory);
                                        }
                                        Err(
                                            LiteralPreparationFailure::Literal(_)
                                            | LiteralPreparationFailure::TermDomain(_),
                                        ) => {
                                            return Err(
                                                ResidentStatelessBifFailure::LiteralInstall,
                                            );
                                        }
                                    };
                                    let retained_zero_roots = retained_zero_roots.expect(
                                "a stateless BIF literal install admitted its complete inventory",
                            );
                                    let commit = prepared
                                        .install()
                                        .map_err(|_| ResidentStatelessBifFailure::LiteralInstall)?;
                                    let (built, _report, _retirement_incident) =
                                        commit.into_parts();
                                    drop(retained_zero_roots);
                                    Ok::<_, ResidentStatelessBifFailure>(built)
                                },
                            )
                            .map_err(|_| ResidentStatelessBifFailure::RootInventory)??
                        }
                        Err((literals, failure)) => {
                            let retirement_incident = literals.retire_contained();
                            return Err(
                                    if !failure.retirement_incident
                                        && !retirement_incident
                                        && matches!(
                                            failure.rejection,
                                            dreamvm_term::RegionSetFragmentInstallRejection::AllocationFailure
                                                | dreamvm_term::RegionSetFragmentInstallRejection::TermDomain(
                                                    dreamvm_term::TermDomainClockRejection::Closing,
                                                )
                                        )
                                    {
                                        ResidentStatelessBifFailure::RootInventory
                                    } else {
                                        ResidentStatelessBifFailure::LiteralInstall
                                    },
                                );
                        }
                    }
                };
                task.interp.publish_resident_stateless_bif_literals(
                    target,
                    literal_slots,
                    built,
                )?;
                region_published = true;
            }

            if matches!(
                request.target(),
                dreamvm_interp::ResidentBifTarget::InlineProcessBif(_)
            ) {
                // The purpose-specific holder remains in the complete running
                // root inventory. Replay of this same fixed-BIF IP converts it
                // to the ordinary direct ProcessBifTable call exactly once.
                return Ok(());
            }

            if request.target() == dreamvm_interp::ResidentBifTarget::SystemLoggerSwap {
                use dreamvm_bif_erlang::vm_registries::{
                    CommitSystemLoggerError, SystemLoggerDestination,
                };

                let next = task.interp.prepared_system_logger_next(target)?;
                let vm = self
                    .vm_registries
                    .ok_or(ResidentStatelessBifFailure::Dispatch)?;
                let mut retirement_incident_report = false;
                loop {
                    let outcome =
                        vm.system_flags
                            .commit_system_logger_after(next.clone(), |previous| {
                                let plan =
                                    PreparedTermBuildPlan::build(0, move |builder, roots| {
                                        if !roots.is_empty() {
                                            return Err(
                                                RegionSetTermBuildRejection::InvalidBuiltTerm,
                                            );
                                        }
                                        let value = match previous {
                                            SystemLoggerDestination::Registered => {
                                                builder.atom(erly_symbols::Atom::known("logger"))?
                                            }
                                            SystemLoggerDestination::Disabled => builder
                                                .atom(erly_symbols::Atom::known("undefined"))?,
                                            SystemLoggerDestination::Pid(pid) => {
                                                builder.pid(pid)?
                                            }
                                        };
                                        builder.select_result(value)
                                    })
                                    .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                                let RunningResidentStatelessBuild {
                                    built,
                                    retirement_incident,
                                } = self.build_running_resident_stateless_term(
                                    task,
                                    heap_scope,
                                    plan,
                                    Vec::new(),
                                )?;
                                region_published = true;
                                retirement_incident_report |= retirement_incident;
                                Ok(built)
                            });
                    match outcome {
                        Ok(built) => {
                            task.interp
                                .finish_resident_stateless_bif_return_build(target, built)?;
                            break;
                        }
                        Err(CommitSystemLoggerError::Interrupted { .. }) => continue,
                        Err(CommitSystemLoggerError::Render(error)) => return Err(error),
                    }
                }
                report_running_resident_stateless_build_retirement(
                    retirement_incident_report,
                    "system-logger-prior-value",
                );
                return Ok(());
            }

            if process_dictionary {
                self.settle_running_resident_process_dictionary(task, heap_scope, table, target)?;
                return Ok(());
            }

            if let Some(bif) = raise_3_bif {
                use dreamvm_bif_erlang::SelectedRaise3Decision;

                match task
                    .interp
                    .decide_resident_raise_3(target, heap_scope, table, bif)?
                {
                    SelectedRaise3Decision::ReturnBadarg => {
                        // OTP bif.c::raise_3 returns badarg as an ordinary
                        // value when class or stacktrace syntax is invalid.
                        let badarg = self
                            .context
                            .state
                            .atom_table()
                            .intern("badarg")
                            .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                        let word = heap_scope
                            .atom(&badarg)
                            .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                        task.interp
                            .finish_resident_stateless_bif_return_immediate(target, word)?;
                    }
                    SelectedRaise3Decision::Raise {
                        class,
                        frame_count,
                        has_legacy_frames,
                    } => {
                        let backtrace_depth =
                            dreamvm_bif_erlang::vm_registries::spawn_defaults_snapshot()
                                .backtrace_depth;
                        let prepared = task.interp.prepare_resident_raise_3_trace(
                            target,
                            heap_scope,
                            frame_count,
                            has_legacy_frames,
                            backtrace_depth,
                        )?;
                        let built = if let Some(prepared) = prepared {
                            let (plan, pins) = prepared.into_parts();
                            let RunningResidentStatelessBuild {
                                built,
                                retirement_incident,
                            } = self.build_running_resident_stateless_term(
                                task, heap_scope, plan, pins,
                            )?;
                            region_published = true;
                            report_running_resident_stateless_build_retirement(
                                retirement_incident,
                                "ordinary-raise-provided-trace",
                            );
                            Some(built)
                        } else {
                            None
                        };
                        task.interp.finish_resident_raise_3(target, class, built)?;
                    }
                    SelectedRaise3Decision::StorageFault => {
                        return Err(ResidentStatelessBifFailure::Dispatch);
                    }
                }
                return Ok(());
            }

            let saved_once_terminal = task
                .interp
                .take_resident_stateless_bif_once_terminal(target)?;
            let prepared_fixed_atom = if saved_once_terminal.is_none() {
                match request.target() {
                    dreamvm_interp::ResidentBifTarget::Stateless(bif) => table
                        .selected_nonreplayable_fixed_return_atom(bif)
                        .map(|atom| {
                            let index = self
                                .context
                                .state
                                .atom_table()
                                .intern(atom.as_str())
                                .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                            let word = heap_scope
                                .atom(&index)
                                .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                            Ok::<_, ResidentStatelessBifFailure>((atom, word))
                        })
                        .transpose()?,
                    _ => None,
                }
            } else {
                None
            };
            let invocation = match saved_once_terminal {
                Some(ResidentStatelessBifOnceTerminal::RootlessBuild(plan)) => {
                    once_terminal_retry = true;
                    ResidentStatelessBifInvocation::Synchronous {
                        terminal: ResidentStatelessBifStagedTerminal::ReturnBuild {
                            arguments: dreamvm_interp::ResidentBuildArgumentSelection::Explicit(
                                Box::new([]),
                            ),
                            pins: Box::new([]),
                            plan,
                        },
                        retained_pins: Vec::new(),
                    }
                }
                Some(ResidentStatelessBifOnceTerminal::Exception(spec)) => {
                    once_terminal_retry = true;
                    ResidentStatelessBifInvocation::Synchronous {
                        terminal: ResidentStatelessBifStagedTerminal::Exception {
                            spec,
                            value: None,
                        },
                        retained_pins: Vec::new(),
                    }
                }
                Some(ResidentStatelessBifOnceTerminal::MapSizeBadmap) => {
                    task.interp.restore_resident_stateless_bif_once_terminal(
                        target,
                        ResidentStatelessBifOnceTerminal::MapSizeBadmap,
                    )?;
                    once_terminal_retry = true;
                    map_size_badmap_once_terminal = true;
                    let value = task
                        .interp
                        .pin_resident_stateless_bif_argument(target, heap_scope, 0)?;
                    ResidentStatelessBifInvocation::Synchronous {
                        terminal: ResidentStatelessBifStagedTerminal::Exception {
                            spec: dreamvm_bif_traits::ExceptionSpec::Badmap,
                            value: Some(value),
                        },
                        retained_pins: Vec::new(),
                    }
                }
                None => {
                    let invocation = match inline_invocation.take() {
                        Some(invocation) => invocation,
                        None => task
                            .interp
                            .invoke_resident_stateless_bif_with_registry_sender(
                                target,
                                heap_scope,
                                table,
                                prepared_fixed_atom.as_ref().map(|(atom, _)| atom.clone()),
                                Some(&mut RunningSocketRegistrySender {
                                    from: self.process().pid.clone(),
                                    context: &mut self.context,
                                    prepared: None,
                                }),
                            )
                            .map_err(|failure| {
                                if once_only_map_size_badmap {
                                    tracing::error!(
                                        target: "dreamvm_sched::selected_bif",
                                        ?failure,
                                        guard = request.has_failure_branch(),
                                        stage = "invoke",
                                        "selected map_size terminal failed",
                                    );
                                }
                                failure
                            })?,
                    };
                    if once_only_map_size_badmap
                        && let ResidentStatelessBifInvocation::Synchronous {
                            terminal:
                                ResidentStatelessBifStagedTerminal::Exception {
                                    spec: dreamvm_bif_traits::ExceptionSpec::Badmap,
                                    value: Some(value),
                                },
                            retained_pins,
                        } = invocation
                    {
                        task.interp.install_resident_map_size_badmap_once_terminal(
                            target,
                            ResidentStatelessBifStagedTerminal::Exception {
                                spec: dreamvm_bif_traits::ExceptionSpec::Badmap,
                                value: Some(value),
                            },
                            retained_pins,
                        )?;
                        let saved = task
                            .interp
                            .take_resident_stateless_bif_once_terminal(target)?
                            .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
                        let ResidentStatelessBifOnceTerminal::MapSizeBadmap = saved else {
                            return Err(ResidentStatelessBifFailure::StaleRequest);
                        };
                        task.interp.restore_resident_stateless_bif_once_terminal(
                            target,
                            ResidentStatelessBifOnceTerminal::MapSizeBadmap,
                        )?;
                        once_terminal_retry = true;
                        map_size_badmap_once_terminal = true;
                        let value = task
                            .interp
                            .pin_resident_stateless_bif_argument(target, heap_scope, 0)?;
                        ResidentStatelessBifInvocation::Synchronous {
                            terminal: ResidentStatelessBifStagedTerminal::Exception {
                                spec: dreamvm_bif_traits::ExceptionSpec::Badmap,
                                value: Some(value),
                            },
                            retained_pins: Vec::new(),
                        }
                    } else if once_only_resource_bif
                        && let ResidentStatelessBifInvocation::Synchronous {
                            terminal,
                            retained_pins,
                        } = invocation
                    {
                        match terminal {
                            ResidentStatelessBifStagedTerminal::ReturnBuild {
                                arguments,
                                pins,
                                plan,
                            } if !arguments.is_empty()
                                && matches!(request.target(), dreamvm_interp::ResidentBifTarget::Stateless(bif)
                                        if table.selected_socket_registry_bif(bif)) =>
                            {
                                // The integer-range result is pure validation.
                                // Resource mutation success has a rootless DTO.
                                once_only_resource_bif = false;
                                ResidentStatelessBifInvocation::Synchronous {
                                    terminal: ResidentStatelessBifStagedTerminal::ReturnBuild {
                                        arguments,
                                        pins,
                                        plan,
                                    },
                                    retained_pins,
                                }
                            }
                            ResidentStatelessBifStagedTerminal::ReturnAtom(atom) => {
                                ResidentStatelessBifInvocation::Synchronous {
                                    terminal: ResidentStatelessBifStagedTerminal::ReturnAtom(atom),
                                    retained_pins,
                                }
                            }
                            terminal => {
                                task.interp.install_resident_stateless_bif_once_terminal(
                                    target,
                                    terminal,
                                    retained_pins,
                                )?;
                                once_terminal_retry = true;
                                let saved = task
                                    .interp
                                    .take_resident_stateless_bif_once_terminal(target)?
                                    .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
                                #[cfg(feature = "test-observability")]
                                if take_test_selected_once_terminal_settlement_retry() {
                                    task.interp.restore_resident_stateless_bif_once_terminal(
                                        target, saved,
                                    )?;
                                    once_terminal_retry = true;
                                    return Err(ResidentStatelessBifFailure::RootInventory);
                                }
                                match saved {
                                    ResidentStatelessBifOnceTerminal::RootlessBuild(plan) => {
                                        ResidentStatelessBifInvocation::Synchronous {
                                            terminal:
                                                ResidentStatelessBifStagedTerminal::ReturnBuild {
                                                    arguments: dreamvm_interp::ResidentBuildArgumentSelection::Explicit(Box::new([])),
                                                    pins: Box::new([]),
                                                    plan,
                                                },
                                            retained_pins: Vec::new(),
                                        }
                                    }
                                    ResidentStatelessBifOnceTerminal::Exception(spec) => {
                                        ResidentStatelessBifInvocation::Synchronous {
                                            terminal:
                                                ResidentStatelessBifStagedTerminal::Exception {
                                                    spec,
                                                    value: None,
                                                },
                                            retained_pins: Vec::new(),
                                        }
                                    }
                                    ResidentStatelessBifOnceTerminal::MapSizeBadmap => {
                                        return Err(ResidentStatelessBifFailure::Dispatch);
                                    }
                                }
                            }
                        }
                    } else {
                        invocation
                    }
                }
            };
            let invocation = if let ResidentStatelessBifInvocation::Synchronous {
                terminal: ResidentStatelessBifStagedTerminal::ReturnYoungCursor(mut writer),
                retained_pins,
            } = invocation
            {
                let (words, cold) = writer.capacity_hint();
                let outcome = if self
                    .prepare_running_young_cursor(task, heap_scope, words, cold)
                    .is_ok()
                {
                    task.interp.try_build_resident_stateless_young_cursor(
                        target,
                        writer.as_mut(),
                        heap_scope,
                        self.context.state.atom_table(),
                    )
                } else {
                    Err(None)
                };
                let terminal = match outcome {
                    Ok((built, extra)) => {
                        #[cfg(test)]
                        cursor_tests::observe_native_return();
                        task.interp.charge_resident_yielding_reductions(extra);
                        return task
                            .interp
                            .finish_resident_stateless_bif_return_build(target, built);
                    }
                    Err(Some((spec, extra))) => {
                        task.interp.charge_resident_yielding_reductions(extra);
                        ResidentStatelessBifStagedTerminal::Exception { spec, value: None }
                    }
                    Err(None) => {
                        #[cfg(test)]
                        cursor_tests::observe_native_fallback();
                        match writer.into_fallback() {
                            dreamvm_bif_traits::NativeYoungCursorFallback::Yielding(start) => {
                                return task
                                    .interp
                                    .finish_resident_stateless_bif_yielding(target, start);
                            }
                            dreamvm_bif_traits::NativeYoungCursorFallback::Build(plan) => {
                                ResidentStatelessBifStagedTerminal::ReturnBuild {
                                    arguments:
                                        dreamvm_interp::ResidentBuildArgumentSelection::Explicit(
                                            Box::new([]),
                                        ),
                                    pins: Box::new([]),
                                    plan,
                                }
                            }
                            dreamvm_bif_traits::NativeYoungCursorFallback::Exception(spec) => {
                                ResidentStatelessBifStagedTerminal::Exception { spec, value: None }
                            }
                        }
                    }
                };
                ResidentStatelessBifInvocation::Synchronous {
                    terminal,
                    retained_pins,
                }
            } else {
                invocation
            };
            match invocation {
                ResidentStatelessBifInvocation::NotHandled => task
                    .interp
                    .finish_resident_stateless_local_fallback(&request),
                ResidentStatelessBifInvocation::ExitBuild(_) => {
                    Err(ResidentStatelessBifFailure::Dispatch)
                }
                ResidentStatelessBifInvocation::MailboxAwait(start) => {
                    if task.pending_resident_materialization.is_some() {
                        return Err(ResidentStatelessBifFailure::StaleRequest);
                    }
                    task.interp
                        .validate_resident_stateless_bif_mailbox_await(target)?;
                    let pending = self.seed_selected_mailbox_await_start(
                        crate::task::PendingResidentMailboxAwaitCall::Stateless(target),
                        start,
                    );
                    task.pending_resident_materialization.set(Some(
                        crate::task::PendingResidentMaterialization::MailboxAwaitStart(pending),
                    ));
                    Ok(())
                }
                ResidentStatelessBifInvocation::Trap(future) => task
                    .interp
                    .finish_resident_stateless_bif_trap(target, future),
                ResidentStatelessBifInvocation::Yielding(start) => task
                    .interp
                    .finish_resident_stateless_bif_yielding(target, start),
                ResidentStatelessBifInvocation::Synchronous {
                    terminal,
                    mut retained_pins,
                } => match terminal {
                    ResidentStatelessBifStagedTerminal::GuardFailed => task
                        .interp
                        .finish_resident_stateless_bif_guard_failure(target),
                    ResidentStatelessBifStagedTerminal::ReturnArgument(index) => task
                        .interp
                        .finish_resident_stateless_bif_return_argument(target, index),
                    ResidentStatelessBifStagedTerminal::ReturnSmall(value) => {
                        let word = heap_scope.small(value).map_err(|failure| {
                            if once_only_map_size_badmap {
                                tracing::error!(
                                    target: "dreamvm_sched::selected_bif",
                                    ?failure,
                                    guard = request.has_failure_branch(),
                                    stage = "small-word",
                                    "selected map_size terminal failed",
                                );
                            }
                            ResidentStatelessBifFailure::TerminalInstall
                        })?;
                        task.interp
                            .finish_resident_stateless_bif_return_immediate(target, word)
                    }
                    ResidentStatelessBifStagedTerminal::ReturnCurrentPid => {
                        let word = heap_scope
                            .local_pid(&task.interp.pid)
                            .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                        task.interp
                            .finish_resident_stateless_bif_return_immediate(target, word)
                    }
                    ResidentStatelessBifStagedTerminal::ReturnNil => task
                        .interp
                        .finish_resident_stateless_bif_return_immediate(target, heap_scope.nil()),
                    ResidentStatelessBifStagedTerminal::ReturnAtom(atom) => {
                        let (prepared, word) =
                            prepared_fixed_atom.ok_or(ResidentStatelessBifFailure::Dispatch)?;
                        if prepared != atom {
                            return Err(ResidentStatelessBifFailure::Dispatch);
                        }
                        task.interp
                            .finish_resident_stateless_bif_return_immediate(target, word)
                    }
                    ResidentStatelessBifStagedTerminal::ReturnTerm(pin) => {
                        let plan = PreparedTermBuildPlan::build(1, |builder, roots| {
                            let value = builder.existing(
                                roots
                                    .get(0)
                                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                            )?;
                            builder.select_result(value)
                        })
                        .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                        let RunningResidentStatelessBuild {
                            built,
                            retirement_incident,
                        } = self.build_running_resident_stateless_term(
                            task,
                            heap_scope,
                            plan,
                            vec![pin],
                        )?;
                        let terminal = task
                            .interp
                            .finish_resident_stateless_bif_return_build(target, built);
                        report_running_resident_stateless_build_retirement(
                            retirement_incident,
                            "ordinary-return-term",
                        );
                        terminal
                    }
                    ResidentStatelessBifStagedTerminal::ReturnBuild {
                        arguments,
                        pins,
                        plan,
                    } => {
                        if once_only_resource_bif {
                            if !arguments.is_empty()
                                || !pins.is_empty()
                                || !retained_pins.is_empty()
                            {
                                return Err(ResidentStatelessBifFailure::Dispatch);
                            }
                            return match self
                                .build_running_resident_once_rootless_term(task, heap_scope, plan)
                            {
                                RunningResidentOnceBuild::Built {
                                    built,
                                    retirement_incident,
                                } => {
                                    let terminal = task
                                        .interp
                                        .finish_resident_stateless_bif_return_build(target, built);
                                    report_running_resident_stateless_build_retirement(
                                        retirement_incident,
                                        "ordinary-once-return-build",
                                    );
                                    terminal
                                }
                                RunningResidentOnceBuild::Retry(plan) => {
                                    task.interp.restore_resident_stateless_bif_once_terminal(
                                        target,
                                        ResidentStatelessBifOnceTerminal::RootlessBuild(plan),
                                    )?;
                                    once_terminal_retry = true;
                                    Err(ResidentStatelessBifFailure::RootInventory)
                                }
                                RunningResidentOnceBuild::Fatal(failure) => Err(failure),
                            };
                        }
                        let mut selected = Vec::new();
                        selected
                            .try_reserve_exact(arguments.len().saturating_add(pins.len()))
                            .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                        for index in arguments.iter() {
                            selected.push(
                                task.interp.pin_resident_stateless_bif_argument(
                                    target, heap_scope, index,
                                )?,
                            );
                        }
                        for ordinal in pins {
                            selected.push(
                                retained_pins
                                    .get_mut(ordinal)
                                    .and_then(Option::take)
                                    .ok_or(ResidentStatelessBifFailure::TerminalInstall)?,
                            );
                        }
                        let RunningResidentStatelessBuild {
                            built,
                            retirement_incident,
                        } = self.build_running_resident_stateless_term(
                            task, heap_scope, plan, selected,
                        )?;
                        let terminal =
                            if request.target() == dreamvm_interp::ResidentBifTarget::BinaryMatch {
                                task.interp
                                    .finish_resident_binary_match_build(target, built, heap_scope)
                            } else {
                                task.interp
                                    .finish_resident_stateless_bif_return_build(target, built)
                            };
                        report_running_resident_stateless_build_retirement(
                            retirement_incident,
                            "ordinary-return-build",
                        );
                        terminal
                    }
                    ResidentStatelessBifStagedTerminal::ReturnYoungCursor(_) => {
                        unreachable!("cursor capacity settlement precedes terminal installation")
                    }
                    ResidentStatelessBifStagedTerminal::ReturnEtfDecode { has_options, .. } => {
                        task.interp.finish_resident_stateless_bif_yielding(
                            target,
                            dreamvm_bif_erlang::start_selected_binary_to_term(has_options),
                        )
                    }
                    ResidentStatelessBifStagedTerminal::ReturnPreparedBuild(pending) => {
                        let RunningResidentStatelessBuild {
                            built,
                            retirement_incident,
                        } =
                            self.build_running_prepared_stateless_term(task, heap_scope, pending)?;
                        let terminal = task
                            .interp
                            .finish_resident_stateless_bif_return_build(target, built);
                        report_running_resident_stateless_build_retirement(
                            retirement_incident,
                            "inline-return-build",
                        );
                        terminal
                    }
                    ResidentStatelessBifStagedTerminal::UserRaise {
                        class,
                        reason_argument,
                        top_frame_args_argument,
                        error_info_pin,
                        has_arglist,
                    } => {
                        if request.has_failure_branch() {
                            return task
                                .interp
                                .finish_resident_stateless_bif_guard_failure(target);
                        }
                        let has_top_args = top_frame_args_argument.is_some();
                        let has_error_info = error_info_pin.is_some();
                        let metadata = ResidentExceptionInstallMetadata::user_raise(
                            class,
                            has_arglist,
                            has_top_args,
                            has_error_info,
                            request.user_raise_omits_caller(),
                        );
                        if !has_top_args && !has_error_info {
                            return task.interp.finish_resident_stateless_bif_user_raise_value(
                                target,
                                reason_argument,
                                metadata,
                                heap_scope.nil(),
                            );
                        }
                        let mut selected = Vec::new();
                        selected
                            .try_reserve_exact(metadata.term_count())
                            .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                        selected.push(task.interp.pin_resident_stateless_bif_argument(
                            target,
                            heap_scope,
                            reason_argument,
                        )?);
                        if let Some(index) = top_frame_args_argument {
                            selected.push(
                                task.interp.pin_resident_stateless_bif_argument(
                                    target, heap_scope, index,
                                )?,
                            );
                        }
                        if let Some(ordinal) = error_info_pin {
                            selected.push(
                                retained_pins
                                    .get_mut(ordinal)
                                    .and_then(Option::take)
                                    .ok_or(ResidentStatelessBifFailure::TerminalInstall)?,
                            );
                        }
                        let root_count = selected.len();
                        let plan =
                            PreparedTermBuildPlan::build(root_count, move |builder, roots| {
                                let reason = selected_existing_build_root(builder, roots, 0)?;
                                let args = has_top_args
                                    .then(|| selected_existing_build_root(builder, roots, 1))
                                    .transpose()?;
                                let info_index = 1 + usize::from(has_top_args);
                                let info = has_error_info
                                    .then(|| {
                                        selected_existing_build_root(builder, roots, info_index)
                                    })
                                    .transpose()?;
                                let roles = match (args, info) {
                                    (None, None) => builder.tuple(&[reason])?,
                                    (Some(args), None) => builder.tuple(&[reason, args])?,
                                    (None, Some(info)) => builder.tuple(&[reason, info])?,
                                    (Some(args), Some(info)) => {
                                        builder.tuple(&[reason, args, info])?
                                    }
                                };
                                builder.select_result(roles)
                            })
                            .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                        let RunningResidentStatelessBuild {
                            built,
                            retirement_incident,
                        } = self.build_running_resident_stateless_term(
                            task, heap_scope, plan, selected,
                        )?;
                        region_published = true;
                        let owner_nil = heap_scope.nil();
                        let mut installed = [owner_nil; RESIDENT_EXCEPTION_TERM_CAPACITY];
                        let _literal_area_admissions = heap_scope
                            .unpack_built_tuple_into_slice(
                                built,
                                &mut installed[..metadata.term_count()],
                            )
                            .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                        let exception = metadata.finish_installed(installed, owner_nil);
                        let terminal = task
                            .interp
                            .finish_resident_stateless_bif_exception(target, exception);
                        report_running_resident_stateless_build_retirement(
                            retirement_incident,
                            "user-raise",
                        );
                        terminal
                    }
                    ResidentStatelessBifStagedTerminal::Exception { spec, value } => {
                        if once_only_resource_bif {
                            if value.is_some() || !retained_pins.is_empty() {
                                return Err(ResidentStatelessBifFailure::Dispatch);
                            }
                            task.interp.restore_resident_stateless_bif_once_terminal(
                                target,
                                ResidentStatelessBifOnceTerminal::Exception(spec),
                            )?;
                            once_terminal_retry = true;
                        }
                        if request.has_failure_branch() {
                            return task
                                .interp
                                .finish_resident_stateless_bif_guard_failure(target);
                        }
                        let (entry_module, entry_function, entry_arity) = match request.target() {
                            dreamvm_interp::ResidentBifTarget::Stateless(bif) => {
                                let entry = table
                                    .entry_view(bif)
                                    .ok_or(ResidentStatelessBifFailure::Dispatch)?;
                                (entry.module, entry.function, entry.arity)
                            }
                            dreamvm_interp::ResidentBifTarget::InitConfigFd { set } => (
                                "init",
                                if set { "set_configfd" } else { "get_configfd" },
                                if set { 2 } else { 1 },
                            ),
                            dreamvm_interp::ResidentBifTarget::InlineProcessBif(_)
                            | dreamvm_interp::ResidentBifTarget::ProcessDictionary { .. }
                            | dreamvm_interp::ResidentBifTarget::InitGetArgument
                            | dreamvm_interp::ResidentBifTarget::CodeAtomicLoad
                            | dreamvm_interp::ResidentBifTarget::SystemInfoSequentialTracer
                            | dreamvm_interp::ResidentBifTarget::SystemLoggerSwap
                            | dreamvm_interp::ResidentBifTarget::NetKernelStartStopResult
                            | dreamvm_interp::ResidentBifTarget::CompatibilityBuild
                            | dreamvm_interp::ResidentBifTarget::RuntimeDebuggerNotify
                            | dreamvm_interp::ResidentBifTarget::MakeFun3
                            | dreamvm_interp::ResidentBifTarget::DataConstruction
                            | dreamvm_interp::ResidentBifTarget::BinaryMatch
                            | dreamvm_interp::ResidentBifTarget::ReleaseInstallMismatch
                            | dreamvm_interp::ResidentBifTarget::ErlDebuggerBreakpointVerdict
                            | dreamvm_interp::ResidentBifTarget::ErlDebuggerRerouteArgs
                            | dreamvm_interp::ResidentBifTarget::RegexGlobalTrap => {
                                return Err(ResidentStatelessBifFailure::Dispatch);
                            }
                        };
                        let error_info_module = dreamvm_interp::bif_format_module(entry_module)
                            .unwrap_or("erl_erts_errors");
                        let is_exit = matches!(spec, dreamvm_bif_traits::ExceptionSpec::ExitBadarg);
                        let is_nif_error =
                            matches!(spec, dreamvm_bif_traits::ExceptionSpec::NifError);
                        let is_cookie_distribution_error = matches!(
                            spec,
                            dreamvm_bif_traits::ExceptionSpec::CookieDistributionNotStarted
                        );
                        if is_nif_error
                            && (entry_module != "erlang"
                                || entry_function != "nif_error"
                                || !matches!(entry_arity, 1 | 2))
                        {
                            return Err(ResidentStatelessBifFailure::Dispatch);
                        }
                        if is_cookie_distribution_error
                            && (entry_module != "erlang"
                                || entry_function != "set_cookie"
                                || !matches!(entry_arity, 1 | 2))
                        {
                            return Err(ResidentStatelessBifFailure::Dispatch);
                        }
                        if is_cookie_distribution_error && value.is_some() {
                            return Err(ResidentStatelessBifFailure::Dispatch);
                        }
                        let is_crypto_nif = matches!(
                            spec,
                            dreamvm_bif_traits::ExceptionSpec::CryptoNifError { .. }
                        );
                        let is_socket_invalid = matches!(
                            spec,
                            dreamvm_bif_traits::ExceptionSpec::SocketInvalidState
                                | dreamvm_bif_traits::ExceptionSpec::SocketInvalidHow
                                | dreamvm_bif_traits::ExceptionSpec::SocketInvalidData
                        );
                        let reason = match spec {
                            dreamvm_bif_traits::ExceptionSpec::Badarg => ("badarg", 3, false),
                            dreamvm_bif_traits::ExceptionSpec::BadOption => ("badarg", 3, true),
                            dreamvm_bif_traits::ExceptionSpec::BadType => ("badarg", 3, true),
                            dreamvm_bif_traits::ExceptionSpec::TimerTime => ("badarg", 3, true),
                            dreamvm_bif_traits::ExceptionSpec::RegisterCause(_) => {
                                ("badarg", 3, true)
                            }
                            dreamvm_bif_traits::ExceptionSpec::Session => ("badarg", 3, true),
                            dreamvm_bif_traits::ExceptionSpec::Badarith => ("badarith", 4, false),
                            dreamvm_bif_traits::ExceptionSpec::FunctionClause => {
                                ("function_clause", 6, false)
                            }
                            dreamvm_bif_traits::ExceptionSpec::SystemLimit => {
                                ("system_limit", 15, false)
                            }
                            dreamvm_bif_traits::ExceptionSpec::NoRuntime => {
                                ("no_runtime", 0, false)
                            }
                            dreamvm_bif_traits::ExceptionSpec::ErrorName(name) => (name, 0, false),
                            dreamvm_bif_traits::ExceptionSpec::CookieDistributionNotStarted => {
                                ("distribution_not_started", 0, false)
                            }
                            dreamvm_bif_traits::ExceptionSpec::NifError => ("undefined", 0, false),
                            dreamvm_bif_traits::ExceptionSpec::SocketInvalidState => {
                                ("invalid", 0, false)
                            }
                            dreamvm_bif_traits::ExceptionSpec::SocketInvalidHow
                            | dreamvm_bif_traits::ExceptionSpec::SocketInvalidData => {
                                ("invalid", 0, false)
                            }
                            dreamvm_bif_traits::ExceptionSpec::CryptoNifError { kind, .. } => {
                                (kind, 0, false)
                            }
                            dreamvm_bif_traits::ExceptionSpec::ExitBadarg => ("badarg", 0, false),
                            dreamvm_bif_traits::ExceptionSpec::RustPanic => {
                                ("rust_panic", 0, false)
                            }
                            dreamvm_bif_traits::ExceptionSpec::Badmap => ("badmap", 18, false),
                            dreamvm_bif_traits::ExceptionSpec::Badrecord => {
                                ("badrecord", 20, false)
                            }
                            dreamvm_bif_traits::ExceptionSpec::Badfield => ("badfield", 21, false),
                            dreamvm_bif_traits::ExceptionSpec::PgNotLocal => ("nolocal", 3, false),
                        };
                        let mut selected = Vec::new();
                        let selected_args = if is_cookie_distribution_error {
                            0
                        } else {
                            entry_arity as usize
                        };
                        selected
                            .try_reserve_exact(selected_args + usize::from(value.is_some()))
                            .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                        for index in 0..selected_args {
                            selected.push(
                                task.interp.pin_resident_stateless_bif_argument(
                                    target, heap_scope, index,
                                )?,
                            );
                        }
                        let case_role = value.map(|pin| {
                            let role = selected.len();
                            selected.push(pin);
                            role
                        });
                        let frame_module = if is_cookie_distribution_error {
                            "auth"
                        } else {
                            entry_module
                        };
                        let module = erly_symbols::Atom::from_utf8(frame_module.as_bytes())
                            .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                        let function = erly_symbols::Atom::from_utf8(entry_function.as_bytes())
                            .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                        let arity = entry_arity as usize;
                        let plan =
                            PreparedTermBuildPlan::build(selected.len(), move |builder, roots| {
                                let args = if is_cookie_distribution_error {
                                    None
                                } else {
                                    let mut args = builder.nil()?;
                                    for ordinal in (0..arity).rev() {
                                        let argument =
                                            selected_existing_build_root(builder, roots, ordinal)?;
                                        args = builder.cons(argument, args)?;
                                    }
                                    Some(args)
                                };
                                let tag = builder.atom(erly_symbols::Atom::known(reason.0))?;
                                let built_reason = if is_nif_error {
                                    selected_existing_build_root(builder, roots, 0)?
                                } else if let dreamvm_bif_traits::ExceptionSpec::CryptoNifError {
                                    file,
                                    line,
                                    argument,
                                    message,
                                    ..
                                } = spec {
                                    let c_file_name = selected_static_charlist(builder, file)?;
                                    let c_file_line = builder.small(line)?;
                                    let c_argument = builder.small(argument)?;
                                    let details = builder.ordered_atom_map(&[
                                        (erly_symbols::Atom::known("c_file_line_num"), c_file_line),
                                        (erly_symbols::Atom::known("c_file_name"), c_file_name),
                                        (erly_symbols::Atom::known("c_function_arg_num"), c_argument),
                                    ])?;
                                    let message = selected_static_charlist(builder, message)?;
                                    builder.tuple(&[tag, details, message])?
                                } else if matches!(spec,
                                    dreamvm_bif_traits::ExceptionSpec::SocketInvalidHow
                                        | dreamvm_bif_traits::ExceptionSpec::SocketInvalidData
                                ) {
                                    let role = case_role
                                        .expect("invalid socket value terminal pins its lexical value");
                                    let field = if spec == dreamvm_bif_traits::ExceptionSpec::SocketInvalidHow { "how" } else { "data" };
                                    let field = builder.atom(erly_symbols::Atom::known(field))?;
                                    let value = selected_existing_build_root(builder, roots, role)?;
                                    let detail = builder.tuple(&[field, value])?;
                                    builder.tuple(&[tag, detail])?
                                } else if is_socket_invalid {
                                    let state = builder.atom(erly_symbols::Atom::known("state"))?;
                                    builder.tuple(&[tag, state])?
                                } else if spec == dreamvm_bif_traits::ExceptionSpec::Badfield {
                                    let (mod_atom_name, name_atom_name) =
                                        dreamvm_bif_traits::take_pending_badfield_record()
                                            .unwrap_or_else(|| (module.clone(), function.clone()));
                                    let role = case_role.expect("badfield pins offending field");
                                    let mod_atom = builder.atom(mod_atom_name)?;
                                    let name_atom = builder.atom(name_atom_name)?;
                                    let target = builder.tuple(&[mod_atom, name_atom])?;
                                    let value = selected_existing_build_root(builder, roots, role)?;
                                    let detail = builder.tuple(&[target, value])?;
                                    builder.tuple(&[tag, detail])?
                                } else {
                                    match case_role {
                                        Some(role) => {
                                            let value = selected_existing_build_root(builder, roots, role)?;
                                            builder.tuple(&[tag, value])?
                                        }
                                        None => tag,
                                    }
                                };
                                let module = builder.atom(module.clone())?;
                                let function = builder.atom(function.clone())?;
                                let roles = if is_cookie_distribution_error {
                                    let file_key = builder.atom(erly_symbols::Atom::known("file"))?;
                                    let file = selected_static_charlist(builder, "auth.erl")?;
                                    let file_row = builder.tuple(&[file_key, file])?;
                                    let line_key = builder.atom(erly_symbols::Atom::known("line"))?;
                                    let line = builder.small(if arity == 1 { 174 } else { 187 })?;
                                    let line_row = builder.tuple(&[line_key, line])?;
                                    let nil = builder.nil()?;
                                    let with_line = builder.cons(line_row, nil)?;
                                    let location = builder.cons(file_row, with_line)?;
                                    let arity = builder.small(arity as i64)?;
                                    let frame = builder.tuple(&[module, function, arity, location])?;
                                    builder.tuple(&[built_reason, frame])?
                                } else if is_exit || is_crypto_nif || is_socket_invalid {
                                    builder.tuple(&[
                                        built_reason,
                                        module,
                                        function,
                                        args.expect("non-cookie exception has argument roles"),
                                    ])?
                                } else {
                                    let error_module =
                                        builder.atom(erly_symbols::Atom::known(error_info_module))?;
                                    let error_info = if reason.2 {
                                        let cause = builder.atom(erly_symbols::Atom::known(
                                            if let dreamvm_bif_traits::ExceptionSpec::RegisterCause(cause) = spec {
                                                cause.atom_name()
                                            } else if matches!(spec, dreamvm_bif_traits::ExceptionSpec::Session) {
                                                "session"
                                            } else if matches!(spec, dreamvm_bif_traits::ExceptionSpec::BadType) {
                                                "badtype"
                                            } else if matches!(spec, dreamvm_bif_traits::ExceptionSpec::TimerTime) {
                                                "time"
                                            } else {
                                                "badopt"
                                            },
                                        ))?;
                                        builder.ordered_atom_map(&[
                                            (erly_symbols::Atom::known("cause"), cause),
                                            (erly_symbols::Atom::known("module"), error_module),
                                        ])?
                                    } else {
                                        let key =
                                            builder.atom(erly_symbols::Atom::known("module"))?;
                                        builder.singleton_map(key, error_module)?
                                    };
                                    builder.tuple(&[
                                        built_reason,
                                        module,
                                        function,
                                        args.expect("non-cookie exception has argument roles"),
                                        error_info,
                                    ])?
                                };
                                builder.select_result(roles)
                            })
                            .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                        let RunningResidentStatelessBuild {
                            built,
                            retirement_incident,
                        } = self.build_running_resident_stateless_term(
                            task, heap_scope, plan, selected,
                        )?;
                        let owner_nil = heap_scope.nil();
                        let mut installed = [owner_nil; RESIDENT_EXCEPTION_TERM_CAPACITY];
                        let mut roles = [owner_nil; 5];
                        let role_count = if is_cookie_distribution_error {
                            2
                        } else if is_exit || is_crypto_nif || is_socket_invalid {
                            4
                        } else {
                            5
                        };
                        let _literal_area_admissions = match heap_scope
                            .unpack_built_tuple_into_slice(built, &mut roles[..role_count])
                        {
                            Ok(admissions) => admissions,
                            Err(_) => {
                                report_running_resident_stateless_build_retirement(
                                    retirement_incident,
                                    "ordinary-exception",
                                );
                                return Err(ResidentStatelessBifFailure::TerminalInstall);
                            }
                        };
                        installed[..role_count].copy_from_slice(&roles[..role_count]);
                        #[cfg(feature = "test-observability")]
                        if map_size_badmap_once_terminal {
                            TEST_SELECTED_MAP_SIZE_BADMAP_ATTEMPTS.with(|attempts| {
                                attempts.set(attempts.get().saturating_add(1));
                            });
                            if take_test_selected_map_size_badmap_prepublication_refusal() {
                                report_running_resident_stateless_build_retirement(
                                    retirement_incident,
                                    "map-size-badmap-refusal",
                                );
                                return Err(ResidentStatelessBifFailure::RootInventory);
                            }
                        }
                        let metadata = if is_exit {
                            ResidentExceptionInstallMetadata::bif_exit_with_synthetic_frame()
                        } else if is_cookie_distribution_error {
                            ResidentExceptionInstallMetadata::cookie_distribution_not_started()
                        } else if is_crypto_nif {
                            ResidentExceptionInstallMetadata::crypto_private_nif_error(
                                request.site()
                                    == dreamvm_interp::ResidentStatelessBifSite::NifStartBifIntercept,
                            )
                        } else if is_nif_error {
                            ResidentExceptionInstallMetadata::nif_error_with_synthetic_frame(
                                entry_arity == 2,
                            )
                        } else {
                            ResidentExceptionInstallMetadata::bif_error_with_synthetic_frame(
                                reason.1,
                            )
                        };
                        let exception = metadata.finish_installed(installed, owner_nil);
                        let terminal = if once_only_resource_bif || map_size_badmap_once_terminal {
                            task.interp.finish_resident_stateless_bif_once_exception(
                                target, spec, exception,
                            )
                        } else {
                            task.interp
                                .finish_resident_stateless_bif_exception(target, exception)
                        };
                        report_running_resident_stateless_build_retirement(
                            retirement_incident,
                            "ordinary-exception",
                        );
                        terminal
                    }
                },
            }?;
            Ok(())
        })();

        match transaction {
            Ok(()) => {
                let pending = match task.interp.completed_init_stop_pending(&request) {
                    Ok(pending) => pending,
                    Err(failure) => return RunningResidentMaterialization::Fatal(failure),
                };
                if pending {
                    let services = self.context.state.process_services();
                    let init_owner = self.process().pid.clone();
                    let mut withdrawal_failure = None;
                    let admitted =
                        services.publish_from_registered_init(&init_owner, || {
                            match task.interp.take_completed_init_stop_action(&request) {
                                Ok(Some(publication)) => environment
                                    .request_global_stop_action(init_owner.clone(), publication),
                                Ok(None) => {
                                    withdrawal_failure =
                                        Some(ResidentStatelessBifFailure::StaleRequest);
                                    false
                                }
                                Err(failure) => {
                                    withdrawal_failure = Some(failure);
                                    false
                                }
                            }
                        });
                    if let Some(failure) = withdrawal_failure {
                        return RunningResidentMaterialization::Fatal(failure);
                    }
                    if admitted.is_none() {
                        return RunningResidentMaterialization::Fatal(
                            ResidentStatelessBifFailure::Dispatch,
                        );
                    }
                }
                RunningResidentMaterialization::Installed
            }
            Err(failure)
                if (once_terminal_retry
                    && matches!(&failure, ResidentStatelessBifFailure::RootInventory))
                    || (!region_published
                        && (matches!(&failure, ResidentStatelessBifFailure::RootInventory)
                            || init_fetch_loaded
                                && matches!(
                                    &failure,
                                    ResidentStatelessBifFailure::HolderAllocation
                                )
                            || process_dictionary
                                && matches!(
                                &failure,
                                ResidentStatelessBifFailure::HolderAllocation
                                    | ResidentStatelessBifFailure::ProcessDictionaryBuildAllocation
                            ))) =>
            {
                RunningResidentMaterialization::Retry(request)
            }
            Err(failure) => {
                if once_only_map_size_badmap {
                    tracing::error!(
                        target: "dreamvm_sched::selected_bif",
                        ?failure,
                        guard = request.has_failure_branch(),
                        stage = "transaction-before-abort",
                        "selected map_size terminal failed",
                    );
                }
                match task.interp.abort_resident_stateless_bif(request) {
                    Ok(()) => RunningResidentMaterialization::Fatal(failure),
                    Err(abort_failure) => {
                        if once_only_map_size_badmap {
                            tracing::error!(
                                target: "dreamvm_sched::selected_bif",
                                ?abort_failure,
                                stage = "abort",
                                "selected map_size terminal cleanup failed",
                            );
                        }
                        RunningResidentMaterialization::Fatal(abort_failure)
                    }
                }
            }
        }
    }
}

#[cfg(all(test, feature = "beam"))]
pub(crate) mod cursor_tests {
    use super::*;

    #[derive(Default)]
    struct CursorObservations {
        native_returns: usize,
        native_fallbacks: usize,
        etf_returns: usize,
        pressure_collections: usize,
    }

    thread_local! {
        static OBSERVED: std::cell::RefCell<CursorObservations> = Default::default();
    }

    pub(super) fn observe_pressure_collection() {
        OBSERVED.with_borrow_mut(|observed| observed.pressure_collections += 1);
    }

    pub(super) fn observe_native_return() {
        OBSERVED.with_borrow_mut(|observed| observed.native_returns += 1);
    }

    pub(super) fn observe_native_fallback() {
        OBSERVED.with_borrow_mut(|observed| observed.native_fallbacks += 1);
    }

    pub(crate) fn observe_etf_return() {
        OBSERVED.with_borrow_mut(|observed| observed.etf_returns += 1);
    }

    fn run_cursor_loop(module: &str, function: &str, input: erly_etf::Term) -> CursorObservations {
        use erly_etf::Term;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _entered = runtime.enter();
        // Link the same complete native provider inventory as the product.
        drop(dreamvm_test_harness::Harness::new());
        let mut bifs = dreamvm_bif_erlang::BifTable::new();
        bifs.extend_process_bif_resolver();
        assert!(
            bifs.lookup(module, function, 1).is_some(),
            "original native provider"
        );
        let mut scheduler = crate::Scheduler::new(AtomTable::default(), bifs).unwrap();
        let mut fixture = None;
        for name in ["otp/erlang", "dream_reduction_model_probe"] {
            let parsed =
                dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(name)).unwrap();
            let lowered =
                dreamvm_ir::lower(&parsed, scheduler.env.bifs.bif_table.as_ref()).unwrap();
            let activated = scheduler
                .activate_portable_module(Arc::new(lowered))
                .unwrap();
            if name == "dream_reduction_model_probe" {
                fixture = Some(activated);
            }
        }
        let entry = scheduler
            .prepare_selected_direct_entry(
                scheduler.atom_table().intern("apply_mfa_loop").unwrap(),
                &[
                    Term::Integer(16),
                    Term::Atom(erly_symbols::Atom::known(module)),
                    Term::Atom(erly_symbols::Atom::known(function)),
                    Term::List {
                        elements: vec![input],
                        tail: Box::new(Term::Nil),
                    },
                ],
            )
            .unwrap();
        let caller = scheduler.spawn_activated_module(
            fixture.unwrap(),
            entry,
            dreamvm_process::SpawnOpts::default(),
        );
        let address = scheduler
            .kernel
            .residents
            .observe(&caller)
            .unwrap()
            .unwrap();
        let limit = std::sync::atomic::AtomicU64::new(0);
        scheduler.kernel.drive_selected_beam(
            None, usize::MAX, Some((&caller, address)), false, &Cell::new(true), &limit, None,
            |scope| {
                let (task, mut heap, mut resident, _) = scope.into_parts();
                task.interp.seed_activated_dispatch_module(&task.module);
                for _ in 0..2 {
                    let (x, y) = task.interp.suspended_execution_root_extents();
                    let plan = RootCountPlan::running(resident.process(), &task.interp, x, y, task.parked_apply_task());
                    let authority = task.interp.current_dispatch_literal_semantic_authority().unwrap();
                    resident.with_running_root_inventory(task, x, y, plan, |lease, inventory| {
                        let mut zero = None;
                        let commit = authority.consume(|capability| heap.collect_with_region_root_inventory_and_max_heap_semantics_lexical(
                            lease, &capability, dreamvm_term::RegionSetCollectionKind::Minor,
                            dreamvm_gc::INITIAL_HEAP_SIZE, dreamvm_gc::ProcessRegionCollectionCapacity::default(),
                            |admission| {
                                let inventory = inventory.admit(admission)?;
                                let (roots, retained, post) = inventory.into_process_region_collection_parts();
                                zero = Some(retained);
                                Ok::<_, crate::root_inventory::RootInventoryAdmissionError>((roots, post, None))
                            },
                        )).unwrap();
                        drop(zero);
                        assert!(!commit.retirement_incident);
                    }).unwrap();
                }
                assert!(heap.observation().old_len > 0, "retained input promotes before decoding");
            }, |_, _, _| {},
        ).unwrap().expect("original running owner");
        OBSERVED.with_borrow_mut(|observed| *observed = CursorObservations::default());
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            assert!(Instant::now() < deadline, "cursor loop deadline");
            match scheduler.run_one() {
                crate::RunResult::Exited(pid, crate::SchedulerExitReason::Normal, value)
                    if pid == caller =>
                {
                    assert_eq!(
                        dreamvm_etf::owned_to_etf(value).unwrap(),
                        Term::Atom(erly_symbols::Atom::known("ok"))
                    );
                    break;
                }
                crate::RunResult::Exception(pid, failure) => {
                    panic!("cursor loop {pid:?}: {failure:?}")
                }
                crate::RunResult::Drained => scheduler.park_for_io_public(1),
                _ => {}
            }
        }
        OBSERVED.with_borrow_mut(core::mem::take)
    }

    #[test]
    fn resident_bif_jiffy_direct_loop_collects_under_young_pressure() {
        use erly_etf::Term;
        let otp = dreamvm_test_toolchain::OtpInstallation::discover().unwrap();
        otp.require_pinned_version().unwrap();
        let directory = std::env::temp_dir().join(format!(
            "dreamvm-jiffy-cursor-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
        ));
        std::fs::create_dir_all(&directory).unwrap();
        let source = directory.join("jiffy_cursor_loop.erl");
        std::fs::write(
            &source,
            r#"
            -module(jiffy_cursor_loop).
            -export([run/2]).
            run(1, Json) -> jiffy:decode(Json);
            run(N, Json) ->
                jiffy:decode(Json),
                run(N - 1, Json).
        "#,
        )
        .unwrap();
        assert!(
            std::process::Command::new(otp.executable("erlc").unwrap())
                .arg("-o")
                .arg(&directory)
                .arg(&source)
                .status()
                .unwrap()
                .success()
        );
        let beam = std::fs::read(directory.join("jiffy_cursor_loop.beam")).unwrap();
        std::fs::remove_dir_all(directory).unwrap();
        std::thread::Builder::new()
            .stack_size(crate::BEAM_INTERP_STACK_SIZE)
            .spawn(move || {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .unwrap();
                let _entered = runtime.enter();
                drop(dreamvm_test_harness::Harness::new());
                let mut bifs = dreamvm_bif_erlang::BifTable::new();
                bifs.extend_process_bif_resolver();
                let mut scheduler = crate::Scheduler::new(AtomTable::default(), bifs).unwrap();
                let erlang =
                    dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("otp/erlang"))
                        .unwrap();
                let erlang =
                    dreamvm_ir::lower(&erlang, scheduler.env.bifs.bif_table.as_ref()).unwrap();
                scheduler
                    .activate_portable_module(Arc::new(erlang))
                    .unwrap();
                let parsed = dreamvm_loader::parse_beam(&beam).unwrap();
                let lowered =
                    dreamvm_ir::lower(&parsed, scheduler.env.bifs.bif_table.as_ref()).unwrap();
                let module = scheduler
                    .activate_portable_module(Arc::new(lowered))
                    .unwrap();
                let expected = Term::List {
                    elements: vec![Term::SmallInteger(1); 10_200],
                    tail: Box::new(Term::Nil),
                };
                let json = format!("[{}]", vec!["1"; 10_200].join(",")).into_bytes();
                let entry = scheduler
                    .prepare_selected_direct_entry(
                        scheduler.atom_table().intern("run").unwrap(),
                        &[Term::Integer(16), Term::Binary(json)],
                    )
                    .unwrap();
                let caller = scheduler.spawn_activated_module(
                    module,
                    entry,
                    dreamvm_process::SpawnOpts::default(),
                );
                let scheduler_metrics = scheduler.env.vm_registries.runtime_metrics.clone();
                let address = scheduler
                    .kernel
                    .residents
                    .observe(&caller)
                    .unwrap()
                    .unwrap();
                let limit = std::sync::atomic::AtomicU64::new(0);
                OBSERVED.with_borrow_mut(|observed| *observed = CursorObservations::default());
                scheduler
                    .kernel
                    .drive_selected_beam(
                        None,
                        usize::MAX,
                        Some((&caller, address)),
                        false,
                        &Cell::new(true),
                        &limit,
                        None,
                        |scope| {
                            let (task, mut heap, mut resident, _) = scope.into_parts();
                            assert!(resident.process().flags.max_heap_size.is_none());
                            assert_eq!(
                                resident.process().flags.effective_trace_flags()
                                    & dreamvm_trace::flags::TRACE_GC,
                                0
                            );
                            assert!(heap.observation().young_len < 233);
                            assert!(heap.observation().young_len > 0);
                            // Reproduce a latched soft cap with spare physical
                            // capacity. The real running inventory must collect
                            // it even without a capacity miss. Schedule-out can
                            // otherwise clear pressure before this guard runs.
                            let (_, occupied) = heap.young_allocation_pressure_base();
                            dreamvm_gc::arm_alloc_pressure_cap(1, occupied);
                            assert!(dreamvm_gc::young_alloc_pressure());
                            resident
                                .prepare_running_young_cursor(task, &mut heap, 0, 0)
                                .expect(
                                    "pressure is serviceable by the complete running inventory",
                                );
                            assert!(!dreamvm_gc::young_alloc_pressure());
                            // Give the direct CallExt/CallOnly loop ample logical
                            // allowance instead of exhausting its reduction budget.
                            task.reduction_accounting
                                .begin_turn(&mut task.interp, &scheduler_metrics);
                            task.interp.fcalls = 1_000_000;
                        },
                        |_, _, _| {},
                    )
                    .unwrap()
                    .unwrap();
                let deadline = Instant::now() + Duration::from_secs(60);
                loop {
                    assert!(Instant::now() < deadline, "direct cursor loop deadline");
                    match scheduler.run_one() {
                        crate::RunResult::Exited(
                            pid,
                            crate::SchedulerExitReason::Normal,
                            value,
                        ) if pid == caller => {
                            assert_eq!(dreamvm_etf::owned_to_etf(value).unwrap(), expected);
                            break;
                        }
                        crate::RunResult::Exception(pid, failure) => {
                            panic!("direct cursor loop {pid:?}: {failure:?}")
                        }
                        crate::RunResult::Drained => scheduler.park_for_io_public(1),
                        _ => {}
                    }
                }
                let observed = OBSERVED.with_borrow_mut(core::mem::take);
                assert!(
                    observed.native_returns > 1,
                    "cursor retries cross collections: returns={}, fallbacks={}",
                    observed.native_returns,
                    observed.native_fallbacks
                );
                assert!(
                    observed.pressure_collections > 0,
                    "latched pressure is collected in the cursor lane"
                );
                assert_eq!(observed.native_fallbacks, 0, "no GraphTermBuilder fallback");
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn stateless_bif_jiffy_cursor_retries_after_live_old_promotion() {
        std::thread::Builder::new().stack_size(crate::BEAM_INTERP_STACK_SIZE).spawn(|| {
            let row = r#"{"id":1,"name":"user-1","active":true,"score":-576460752303423488,"tags":["alpha","beta","gamma"],"meta":{"rank":576460752303423487,"note":"n/a"},"empty":"","zero":0}"#;
            let json = format!("[{}]", vec![row; 200].join(",")).into_bytes();
            let observed = run_cursor_loop("jiffy", "decode", erly_etf::Term::Binary(json));
            assert!(observed.native_returns > 0, "complete-root retry builds directly");
            assert!(observed.native_returns < 16, "headroom admits subsequent inline decodes");
            assert_eq!(observed.native_fallbacks, 0, "no GraphTermBuilder fallback");
        }).unwrap().join().unwrap();
    }

    #[test]
    fn stateless_bif_etf_cursor_retries_after_live_old_promotion() {
        std::thread::Builder::new()
            .stack_size(crate::BEAM_INTERP_STACK_SIZE)
            .spawn(|| {
                let value = erly_etf::Term::List {
                    elements: (0..4000).map(erly_etf::Term::Integer).collect(),
                    tail: Box::new(erly_etf::Term::Nil),
                };
                let observed = run_cursor_loop(
                    "erlang",
                    "binary_to_term",
                    erly_etf::Term::Binary(erly_etf::encode_with_prefix(&value)),
                );
                assert!(
                    observed.etf_returns > 0,
                    "complete-root ETF retry builds directly"
                );
                assert!(
                    observed.etf_returns < 16,
                    "headroom admits subsequent inline decodes"
                );
            })
            .unwrap()
            .join()
            .unwrap();
    }
}
